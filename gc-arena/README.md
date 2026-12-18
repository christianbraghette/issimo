# gc-arena

The garbage collector of [issimo](../README.md). It provides safe, incremental, exact, cycle-detecting, and
compacting garbage collection in isolated arenas, and is made for systems with little memory.

This is a modified copy of [gc-arena](https://github.com/kyren/gc-arena) by kyren and contributors, based on
revision `5a7534b`. It has the same name as the original crate, but is not compatible with it and is not published
on crates.io.

## Differences from the original

  * The allocator is a compacting heap (see [`src/heap.rs`](src/heap.rs)). Values can move in between arena
    mutations: `Gc::as_ptr` is only valid during the current mutation, use `Gc::id` as a stable identity.
  * `GcVec` is an array with its buffer in the heap, and `DynSized` and `Tail` are for objects with a size that is
    only known at runtime.
  * `Metrics::set_memory_limit` sets a maximum for the memory usage. There are methods that return a `MemoryError`
    if there is not enough memory, instead of aborting.
  * `Metrics::allocation_debt` is a `usize`, and pacing factors are `f32`.
  * There is no support for `tracing`, and it is always `no_std`.

## How the heap works

A `Gc` pointer points to a small *handle*, which never moves and contains the current address of the object. `Gc`
is `Copy` and has the size of a pointer. Every access goes through the handle, in exchange moving an object only
requires changing a single pointer.

Objects are allocated one after another in chunks (4KB on 32-bit systems). While sweeping, the ones that are still
in use are moved together into the space left by the others, and empty chunks are given back to the global
allocator. This can be paused after every object, so compacting does not need a long pause.

Not compacted are:

  * Objects larger than a quarter of a chunk (1KB on 32-bit systems), which are allocated separately.
  * The handles, which need 8 bytes per object on 32-bit systems. The space of unused ones is reused.
  * External allocations, for example a `Vec` inside of an object. `allocator_api::MetricsAlloc` counts them as a
    part of the memory usage.

Collection is incremental mark-and-sweep, similar to PUC-Rio Lua. Allocating accumulates "debt", which determines
how much work the next collection step does. `Pacing` configures this.

## Why it is safe

The `gc-arena` crate, along with its helper crate `gc-arena-derive`, provides
allocation with safe, incremental, exact, cycle-detecting garbage collection
within a closed "arena". There are two techniques at play that make this system
sound:

* Garbage collected objects are traced using the `Collect` trait, which must
  be implemented correctly to ensure that all reachable objects are found. This
  trait is therefore `unsafe`, but it *can* safely be implemented by procedural
  macro, and the `gc-arena-derive` provides such a safe procedural macro.

* In order for garbage collection to take place, the garbage collector must
  first have a list of "root" objects which are known to be reachable. In our
  case, the user of `gc-arena` chooses a single root object for the arena, but
  this is not sufficient for safe garbage collection. If garbage collection
  were to take place when there are garbage collected pointers anywhere on the
  Rust stack, such pointers would also need to be considered as "root" objects
  to prevent memory unsafety. `gc-arena` solves this by strictly limiting where
  garbage collected pointers can be stored, and when they can be alive. The
  arena can only be accessed through a single `mutate` method which takes a
  callback, and all garbage collected pointers inside this callback are branded
  with an invariant lifetime which is unique to that single callback call. Thus,
  when outside of this `mutate` method, the rust borrow checker ensures that
  it is not possible for garbage collected pointers to be alive anywhere on
  the stack, nor is it possible for them to have been smuggled outside of the
  arena's root object. Since all pointers can be proven to be reachable from the
  single root object, safe garbage collection can take place.
  
In other words, the `gc-arena` crate does *not* retrofit Rust with a globally
accessible garbage collector, rather it *only* allows for limited garbage
collection in isolated garbage collected arenas. All garbage collected pointers
must forever live inside only this arena, and pointers from different arenas are
prevented from being stored in the wrong arena.

[This article by kyren](https://kyju.org/blog/rust-safe-garbage-collection/)
explains this design in depth. It describes the original crate, so the parts about memory allocation do not apply
here.

## Limitations

  * An arena can only be used by a single thread. There can be multiple independent arenas.
  * There is no collection during a mutation, so code that allocates a lot has to return from `mutate` regularly.

## Tests

```sh
cargo test -p gc-arena
```

## Prior art

The user-facing design of the original is based on
[rust-gc](https://manishearth.github.io/blog/2015/09/01/designing-a-gc-in-rust/), and the idea of using
"generativity" comes from [You can't spell trust without
Rust](https://raw.githubusercontent.com/Gankro/thesis/master/thesis.pdf). Marking is based on the incremental
collector in Lua 5.4.

## License

This is licensed under the MIT license, see [LICENSE](LICENSE).
