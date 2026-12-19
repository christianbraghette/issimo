//! Tests for everything that is specific to the compacting heap.

use std::{cell::Cell, rc::Rc};

use issimo_gc::{
    arena::CollectionPhase, metrics::Pacing, Arena, Collect, Gc, GcVec, GcWeak, Lock, RefLock,
    Rootable, Static, Tail,
};

/// A tiny deterministic RNG, to not depend on the feature flags of `rand`.
struct Rng(u64);

impl Rng {
    fn next(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % limit
    }
}

#[derive(Clone)]
struct DropCount(Rc<Cell<usize>>);

impl Drop for DropCount {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

type ListRoot<'gc> = Gc<'gc, RefLock<Vec<Gc<'gc, [usize; 5]>>>>;

#[test]
fn fragmentation_is_removed() {
    let mut arena =
        Arena::<Rootable![ListRoot<'_>]>::new(|mc| Gc::new(mc, RefLock::new(Vec::new())));

    const COUNT: usize = 10_000;
    arena.mutate(|mc, root| {
        let mut root = root.borrow_mut(mc);
        for i in 0..COUNT {
            root.push(Gc::new(mc, [i; 5]));
        }
    });
    let full = arena.reserved_memory();

    // Keep one object out of 20, which would keep every chunk alive without compaction.
    let ids: Vec<_> = arena.mutate(|mc, root| {
        let mut root = root.borrow_mut(mc);
        let mut i = 0;
        root.retain(|_| {
            i += 1;
            i % 20 == 0
        });
        root.iter().map(|g| Gc::id(*g)).collect()
    });
    arena.collect_all();

    // Handles can't be moved, so in this worst case none of their memory can be released. The memory
    // used by the objects themselves should be gone.
    let handles = COUNT * 2 * size_of::<usize>();
    assert!(
        arena.reserved_memory() - handles < (full - handles) / 10,
        "{} -> {}",
        full,
        arena.reserved_memory()
    );
    arena.mutate(|_, root| {
        let root = root.borrow();
        assert_eq!(root.len(), COUNT / 20);
        for (i, (g, id)) in root.iter().zip(&ids).enumerate() {
            assert_eq!(**g, [i * 20 + 19; 5]);
            assert_eq!(Gc::id(*g), *id, "identity must be stable");
        }
    });
}

#[test]
fn chunks_are_released_when_empty() {
    let mut arena =
        Arena::<Rootable![ListRoot<'_>]>::new(|mc| Gc::new(mc, RefLock::new(Vec::new())));
    arena.collect_all();
    let initial = arena.reserved_memory();
    for _ in 0..3 {
        arena.mutate(|mc, root| {
            for i in 0..5000 {
                root.borrow_mut(mc).push(Gc::new(mc, [i; 5]));
            }
        });
        assert!(arena.reserved_memory() > initial * 10);
        arena.mutate(|mc, root| root.borrow_mut(mc).clear());
        arena.collect_all();
        assert!(arena.reserved_memory() <= initial * 2);
    }
}

#[test]
fn alignment_is_kept() {
    #[derive(Collect, Copy, Clone)]
    #[collect(require_static)]
    #[repr(align(16))]
    struct A16(usize);

    #[derive(Collect, Copy, Clone)]
    #[collect(require_static)]
    #[repr(align(64))]
    struct A64(usize);

    #[derive(Collect)]
    #[collect(no_drop)]
    struct Root<'gc> {
        v: RefLock<Vec<(Gc<'gc, u8>, Gc<'gc, A16>, Gc<'gc, A64>, Gc<'gc, u64>)>>,
    }

    let mut arena = Arena::<Rootable![Gc<'_, Root<'_>>]>::new(|mc| {
        Gc::new(
            mc,
            Root {
                v: RefLock::new(Vec::new()),
            },
        )
    });

    let mut rng = Rng(1);
    let mut next = 0;
    let mut expected = Vec::new();
    for _ in 0..50 {
        arena.mutate(|mc, root| {
            let mut v = issimo_gc::barrier::unlock!(Gc::write(mc, *root), Root, v).borrow_mut();
            for _ in 0..40 {
                v.push((
                    Gc::new(mc, next as u8),
                    Gc::new(mc, A16(next)),
                    Gc::new(mc, A64(next)),
                    Gc::new(mc, next as u64),
                ));
                expected.push(next);
                next += 1;
            }
            while v.len() > 60 {
                let i = rng.next(v.len());
                v.swap_remove(i);
                expected.swap_remove(i);
            }
        });
        arena.collect_all();
        arena.mutate(|_, root| {
            for (&(a, b, c, d), &e) in root.v.borrow().iter().zip(&expected) {
                assert_eq!((*a, b.0, c.0, *d), (e as u8, e, e, e as u64));
                assert_eq!(Gc::as_ptr(b).addr() % 16, 0);
                assert_eq!(Gc::as_ptr(c).addr() % 64, 0);
                assert_eq!(Gc::as_ptr(d).addr() % align_of::<u64>(), 0);
            }
        });
    }
}

/// A node that can refer to every kind of heap block.
#[derive(Collect)]
#[collect(no_drop)]
struct Node<'gc> {
    id: usize,
    next: Lock<Option<Gc<'gc, Node<'gc>>>>,
    weak: Lock<Option<GcWeak<'gc, Node<'gc>>>>,
    items: RefLock<GcVec<'gc, Gc<'gc, usize>>>,
    tail: Lock<Option<Gc<'gc, Tail<usize, Gc<'gc, usize>>>>>,
    #[collect(require_static)]
    _drop: DropCount,
}

#[derive(Collect)]
#[collect(no_drop)]
struct Graph<'gc> {
    slots: RefLock<GcVec<'gc, Option<Gc<'gc, Node<'gc>>>>>,
}

#[derive(Clone, Default)]
struct Model {
    id: usize,
    items: Vec<usize>,
    tail: Option<Vec<usize>>,
}

/// Randomly mutate an object graph while collecting incrementally, and compare every slot with a
/// model that does not use the collector.
fn stress(seed: u64, rounds: usize, pacing: Pacing) {
    use issimo_gc::barrier::unlock;

    const SLOTS: usize = 300;

    let drops = DropCount(Rc::new(Cell::new(0)));
    let mut arena = Arena::<Rootable![Gc<'_, Graph<'_>>]>::new(|mc| {
        let mut slots = GcVec::new();
        slots.resize(mc, SLOTS, None);
        Gc::new(
            mc,
            Graph {
                slots: RefLock::new(slots),
            },
        )
    });
    arena.metrics().set_pacing(pacing);

    let mut model: Vec<Option<Model>> = vec![None; SLOTS];
    let mut rng = Rng(seed);
    let mut created = 0;
    let mut seen_phases = [false; 4];

    for round in 0..rounds {
        arena.mutate(|mc, root| {
            let slots = || root.slots.borrow();
            for _ in 0..1 + rng.next(20) {
                let i = rng.next(SLOTS);
                let j = rng.next(SLOTS);
                let node = slots()[i];
                match rng.next(10) {
                    0..=2 => {
                        created += 1;
                        let node = Gc::new(
                            mc,
                            Node {
                                id: created,
                                next: Lock::new(slots()[j]),
                                weak: Lock::new(node.map(Gc::downgrade)),
                                items: RefLock::new(GcVec::new()),
                                tail: Lock::new(None),
                                _drop: drops.clone(),
                            },
                        );
                        unlock!(Gc::write(mc, *root), Graph, slots).borrow_mut()[i] = Some(node);
                        model[i] = Some(Model {
                            id: created,
                            ..Model::default()
                        });
                    }
                    3..=4 => {
                        unlock!(Gc::write(mc, *root), Graph, slots).borrow_mut()[i] = None;
                        model[i] = None;
                    }
                    5..=7 => {
                        if let (Some(node), Some(model)) = (node, &mut model[i]) {
                            let mut items = unlock!(Gc::write(mc, node), Node, items).borrow_mut();
                            // Sometimes grow enough to need a large block.
                            let count = if rng.next(20) == 0 {
                                2000
                            } else {
                                rng.next(20)
                            };
                            for _ in 0..count {
                                let v = rng.next(1 << 20);
                                items.push(mc, Gc::new(mc, v));
                                model.items.push(v);
                            }
                            let len = rng.next(items.len() + 1);
                            match rng.next(6) {
                                0 => {
                                    items.truncate(len);
                                    items.set_capacity(mc, len);
                                    model.items.truncate(len);
                                }
                                1 => {
                                    std::mem::take(&mut *items).free(mc);
                                    model.items.clear();
                                }
                                _ => {}
                            }
                        }
                    }
                    8 => {
                        if let (Some(node), Some(model)) = (node, &mut model[i]) {
                            let values: Vec<_> =
                                (0..rng.next(400)).map(|_| rng.next(1 << 20)).collect();
                            let tail = Gc::new_tail(
                                mc,
                                values.len(),
                                values.iter().map(|&v| Gc::new(mc, v)),
                            );
                            unlock!(Gc::write(mc, node), Node, tail).set(Some(tail));
                            model.tail = Some(values);
                        }
                    }
                    _ => {
                        if let (Some(a), Some(b)) = (node, slots()[j]) {
                            unlock!(Gc::write(mc, a), Node, next).set(Some(b));
                            unlock!(Gc::write(mc, b), Node, weak).set(Some(Gc::downgrade(a)));
                        }
                    }
                }
            }
        });

        if rng.next(200) == 0 {
            arena.collect_all();
        } else {
            arena.collect_debt();
        }
        seen_phases[arena.collection_phase() as usize] = true;

        if round % 16 == 0 {
            arena.mutate(|mc, root| {
                for (node, model) in root.slots.borrow().iter().zip(&model) {
                    assert_eq!(node.is_some(), model.is_some());
                    if let (Some(node), Some(model)) = (node, model) {
                        assert_eq!(node.id, model.id);
                        let items = node.items.borrow();
                        assert!(items.iter().map(|g| **g).eq(model.items.iter().copied()));
                        assert_eq!(node.tail.get().is_some(), model.tail.is_some());
                        if let (Some(t), Some(m)) = (node.tail.get(), &model.tail) {
                            assert_eq!(*t.head(), m.len());
                            assert!(t.tail().iter().map(|g| **g).eq(m.iter().copied()));
                        }
                        // Both of these may be to nodes which are no longer in a slot.
                        if let Some(next) = node.next.get() {
                            assert!(next.id > 0 && next.id <= created);
                        }
                        if let Some(weak) = node.weak.get().and_then(|w| w.upgrade(mc)) {
                            assert!(weak.id > 0 && weak.id <= created);
                        }
                    }
                }
            });
        }
    }

    // Make sure that we were actually interrupted while marking and while sweeping.
    assert!(seen_phases[CollectionPhase::Marking as usize]);
    assert!(seen_phases[CollectionPhase::Sweeping as usize]);

    arena.mutate(|mc, root| {
        unlock!(Gc::write(mc, *root), Graph, slots)
            .borrow_mut()
            .fill(None);
    });
    arena.collect_all();
    arena.collect_all();
    assert_eq!(drops.0.get(), created, "everything must be dropped once");
    drop(arena);
    assert_eq!(drops.0.get(), created);
}

#[test]
fn stress_default_pacing() {
    for seed in 1..=4 {
        stress(seed * 7919, 3000, Pacing::default());
    }
}

#[test]
fn stress_slow_collection() {
    for seed in 1..=4 {
        stress(
            seed * 104729,
            3000,
            Pacing::default()
                .with_timing_factor(8.0)
                .with_pause_factor(0.1)
                .with_min_sleep(64),
        );
    }
}

#[test]
fn drop_in_the_middle_of_a_cycle() {
    let drops = DropCount(Rc::new(Cell::new(0)));
    let mut created = 0;
    for steps in 1..60 {
        let mut arena = Arena::<
            Rootable![Gc<'_, RefLock<Vec<Gc<'_, Static<(DropCount, [u8; 100])>>>>>],
        >::new(|mc| Gc::new(mc, RefLock::new(Vec::new())));
        arena
            .metrics()
            .set_pacing(Pacing::default().with_timing_factor(4.0));
        for i in 0..steps * 5 {
            arena.mutate(|mc, root| {
                let mut root = root.borrow_mut(mc);
                root.push(Gc::new(mc, Static((drops.clone(), [0; 100]))));
                if i % 3 == 0 {
                    root.remove(i / 6);
                }
            });
            created += 1;
            arena.collect_debt();
        }
    }
    assert_eq!(drops.0.get(), created);
}

#[test]
fn gray_queue_overflow() {
    // Much more gray objects at the same time than the limit of the gray queue.
    type Wide<'gc> = Gc<'gc, RefLock<Vec<Gc<'gc, (usize, Gc<'gc, usize>)>>>>;
    let mut arena = Arena::<Rootable![Wide<'_>]>::new(|mc| {
        let v = (0..20_000)
            .map(|i| Gc::new(mc, (i, Gc::new(mc, i))))
            .collect();
        Gc::new(mc, RefLock::new(v))
    });
    for limit in [None, Some(1), None] {
        // With this limit there is never enough memory for a queue, so all of them have to be found in some
        // other way.
        arena.metrics().set_memory_limit(limit);
        arena.collect_all();
        arena.mutate(|_, root| {
            for (i, v) in root.borrow().iter().enumerate() {
                assert_eq!((v.0, *v.1), (i, i));
            }
        });
    }
}

#[test]
fn weak_pointers_only_keep_the_handle() {
    #[derive(Collect)]
    #[collect(no_drop)]
    struct Root<'gc> {
        strong: Vec<Gc<'gc, [u8; 500]>>,
        weak: Vec<GcWeak<'gc, [u8; 500]>>,
    }
    let mut arena = Arena::<Rootable![Root<'_>]>::new(|mc| {
        let strong: Vec<_> = (0..100).map(|i| Gc::new(mc, [i; 500])).collect();
        Root {
            weak: strong.iter().map(|&g| Gc::downgrade(g)).collect(),
            strong,
        }
    });
    arena.collect_all();
    arena.mutate_root(|_, root| root.strong.truncate(1));
    for _ in 0..3 {
        arena.collect_all();
        assert!(arena.metrics().total_gc_allocation() < 1000);
        arena.mutate(|mc, root| {
            assert_eq!(*root.weak[0].upgrade(mc).unwrap(), [0; 500]);
            assert!(root.weak[1..].iter().all(|w| w.upgrade(mc).is_none()));
        });
    }
}

#[test]
fn tail_iterator_panic_is_safe() {
    let mut arena = Arena::<Rootable![Option<Gc<'_, Tail<u8, Gc<'_, usize>>>>]>::new(|_| None);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        arena.mutate(|mc, _| {
            Gc::new_tail(
                mc,
                0u8,
                (0..10).map(|i| {
                    assert!(i < 5, "expected");
                    Gc::new(mc, i)
                }),
            );
        })
    }));
    assert!(result.is_err());
    arena.collect_all();
    assert_eq!(arena.metrics().total_gc_allocation(), 0);
}

#[test]
fn accounting_is_exact() {
    let mut arena = Arena::<Rootable![Gc<'_, RefLock<GcVec<'_, usize>>>]>::new(|mc| {
        Gc::new(mc, RefLock::new(GcVec::new()))
    });
    arena.collect_all();
    let empty = arena.metrics().total_gc_allocation();
    for len in [1, 10, 100, 1000, 10_000] {
        arena.mutate(|mc, root| {
            let mut v = root.borrow_mut(mc);
            for i in 0..len {
                v.push(mc, i);
            }
            assert!(v.iter().copied().eq(0..len));
            v.clear();
            v.set_capacity(mc, 0);
        });
        assert_eq!(arena.metrics().total_gc_allocation(), empty);
    }
}

#[test]
fn memory_limit() {
    use issimo_gc::metrics::MemoryError;

    let mut arena = Arena::<Rootable![Gc<'_, RefLock<GcVec<'_, usize>>>]>::new(|mc| {
        Gc::new(mc, RefLock::new(GcVec::new()))
    });
    arena.collect_all();
    let limit = arena.metrics().memory_usage() + 100_000;
    arena.metrics().set_memory_limit(Some(limit));

    for _ in 0..3 {
        // Both small and large allocations must fail before going over the limit.
        arena.mutate(|mc, root| {
            let mut v = root.borrow_mut(mc);
            let mut len = 1;
            while v.try_resize(mc, len, 7).is_ok() {
                assert!(mc.metrics().memory_usage() <= limit);
                len += len / 2 + 1;
            }
            assert!(v.len() > 1000 && v.iter().all(|&v| v == 7));
        });
        assert!(arena.metrics().take_memory_pressure());
        assert!(!arena.metrics().take_memory_pressure());

        arena.mutate(|mc, root| {
            root.borrow_mut(mc)
                .set_capacity(mc, 100_000 / size_of::<usize>() * 2)
        });
        assert!(
            arena.metrics().memory_usage() > limit,
            "must not be affected"
        );
        arena.mutate(|mc, root| {
            assert!(matches!(mc.probe_memory(1), Err(MemoryError { .. })));
            std::mem::take(&mut *root.borrow_mut(mc)).free(mc)
        });

        let count = arena.mutate(|mc, _| {
            let mut count = 0;
            while mc.ensure_headroom().is_ok() {
                for _ in 0..10 {
                    Gc::new(mc, [0usize; 8]);
                }
                count += 1;
                assert!(mc.metrics().memory_usage() <= limit);
            }
            count
        });
        assert!(count > 10);
        arena.collect_all();
        arena.collect_all();
        arena.mutate(|mc, _| {
            mc.ensure_headroom().unwrap();
            mc.probe_memory(50_000).unwrap();
        });
        arena.metrics().take_memory_pressure();
    }

    let metrics = arena.metrics().clone();
    drop(arena);
    assert_eq!(metrics.memory_usage(), 0, "all memory must be released");
}

/// The gray queue is bounded, beyond that all handles are searched for gray objects. More handles may be
/// added while this is being done.
#[test]
fn gray_queue_overflow_while_allocating() {
    // Large, so that only a few of them are traced at a time
    type Slot<'gc> = Gc<'gc, RefLock<(Gc<'gc, Static<usize>>, [usize; 60])>>;
    type Slots<'gc> = Gc<'gc, RefLock<Vec<Slot<'gc>>>>;
    const COUNT: usize = 1000;

    for seed in 1..=8 {
        let mut rng = Rng(seed);
        let mut arena = Arena::<Rootable![Slots<'_>]>::new(|mc| {
            let slot = |_| Gc::new(mc, RefLock::new((Gc::new(mc, Static(0)), [0; 60])));
            Gc::new(mc, RefLock::new((0..COUNT).map(slot).collect()))
        });
        // There is never enough memory for a queue with this limit.
        arena
            .metrics()
            .set_memory_limit((seed % 2 == 0).then_some(1));
        // Collect slowly, so that there are a lot of changes in the middle of it
        arena.metrics().set_pacing(
            Pacing::default()
                .with_min_sleep(0)
                .with_pause_factor(0.1)
                .with_timing_factor(1.5),
        );

        let mut expected = vec![0; COUNT];
        for step in 1..2000 {
            arena.mutate(|mc, root| {
                for _ in 0..rng.next(8) {
                    let i = rng.next(COUNT);
                    expected[i] = step;
                    if rng.next(2) == 0 {
                        root.borrow()[i].borrow_mut(mc).0 = Gc::new(mc, Static(step));
                    } else {
                        let slot = Gc::new(mc, RefLock::new((Gc::new(mc, Static(step)), [0; 60])));
                        root.borrow_mut(mc)[i] = slot;
                    }
                }
                // Garbage, which requires more handles
                for i in 0..rng.next(3) * rng.next(1500) {
                    Gc::new(mc, Static(i));
                }
            });
            arena.collect_debt();
            arena.mutate(|_, root| {
                for (slot, &expected) in root.borrow().iter().zip(&expected) {
                    assert_eq!(slot.borrow().0 .0, expected);
                }
            });
        }
    }
}
