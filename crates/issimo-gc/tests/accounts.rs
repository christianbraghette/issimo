use issimo_gc::{
    allocator_api::MetricsAlloc, lock::RefLock, metrics::Account, Arena, Collect, Collection, Gc,
    Rootable,
};

type Objects<'gc> = Gc<'gc, RefLock<Vec<Gc<'gc, [usize; 16]>>>>;

struct Root<'gc> {
    parts: [(Objects<'gc>, Account); 2],
}

unsafe impl<'gc> Collect for Root<'gc> {
    fn trace(&self, cc: &Collection) {
        for (part, _) in &self.parts {
            part.trace(cc);
        }
    }

    fn trace_part(&self, index: usize, cc: &Collection) -> bool {
        let Some((part, account)) = self.parts.get(index) else {
            return false;
        };
        cc.count_memory(account);
        part.trace(cc);
        true
    }
}

const SIZE: usize = 16 * std::mem::size_of::<usize>();

#[test]
fn parts_are_counted() {
    let mut arena = Arena::<Rootable![Root<'_>]>::new(|mc| Root {
        parts: [(); 2].map(|_| (Gc::new(mc, RefLock::new(Vec::new())), Account::new())),
    });
    let usage = |arena: &Arena<Rootable![Root<'_>]>| {
        arena.mutate(|_, root| [0, 1].map(|i| root.parts[i].1.memory_usage()))
    };
    let between = |usage: usize, objects: usize| {
        assert!(
            (objects * SIZE..objects * SIZE * 3 / 2 + 200).contains(&usage),
            "{usage} for {objects} objects"
        );
    };

    arena.mutate(|mc, root| {
        for (part, count) in [(0, 100), (1, 1000)] {
            for i in 0..count {
                root.parts[part].0.borrow_mut(mc).push(Gc::new(mc, [i; 16]));
            }
        }
    });
    arena.collect_all();
    let [a, b] = usage(&arena);
    between(a, 100);
    between(b, 1000);

    // Objects in both parts belong to the first one, and allocations are counted until the next cycle.
    arena.mutate(|mc, root| {
        let first = root.parts[1].0.borrow_mut(mc).split_off(500);
        root.parts[0].0.borrow_mut(mc).extend(first.iter().copied());
        root.parts[1].0.borrow_mut(mc).extend(first);
        root.parts[1].1.add_allocated(1_000_000);
    });
    assert_eq!(usage(&arena)[1], b + 1_000_000);
    arena.collect_all();
    let [a, b] = usage(&arena);
    between(a, 600);
    between(b, 500);

    // The same with an incremental cycle, while the other part changes all the time.
    arena.mutate(|mc, root| root.parts[0].0.borrow_mut(mc).truncate(50));
    for _ in 0..2 {
        loop {
            arena.mutate(|mc, root| {
                let objects = &mut *root.parts[1].0.borrow_mut(mc);
                objects.remove(0);
                objects.push(Gc::new(mc, [0; 16]));
            });
            arena.collect_debt();
            if arena.collection_phase() == issimo_gc::arena::CollectionPhase::Sleeping
                && arena.metrics().allocated_since_collection() == 0
            {
                break;
            }
        }
    }
    let [a, b] = usage(&arena);
    between(a, 50);
    between(b, 1000);
}

#[test]
fn external_memory_is_counted() {
    #[derive(Collect)]
    #[collect(no_drop)]
    struct External<'gc>(allocator_api2::vec::Vec<Gc<'gc, u8>, MetricsAlloc<'gc>>);

    struct Root<'gc>(Gc<'gc, External<'gc>>, Account);

    unsafe impl<'gc> Collect for Root<'gc> {
        fn trace(&self, cc: &Collection) {
            self.0.trace(cc);
        }

        fn trace_part(&self, index: usize, cc: &Collection) -> bool {
            if index == 0 {
                cc.count_memory(&self.1);
                self.0.trace(cc);
            }
            index == 0
        }
    }

    let mut arena = Arena::<Rootable![Root<'_>]>::new(|mc| {
        let vec = allocator_api2::vec::Vec::with_capacity_in(1000, MetricsAlloc::new(mc));
        Root(Gc::new(mc, External(vec)), Account::new())
    });
    for _ in 0..3 {
        arena.collect_all();
        let usage = arena.mutate(|_, root| root.1.memory_usage());
        let external = 1000 * std::mem::size_of::<usize>();
        assert!((external..external + 100).contains(&usage), "{usage}");
    }
}
