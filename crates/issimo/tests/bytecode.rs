#![cfg(feature = "compiler")]

use std::{
    fs::{read, read_dir},
    panic::{catch_unwind, AssertUnwindSafe},
    path::PathBuf,
    process, ptr,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::Duration,
};

use issimo::{
    bytecode::{self, update_checksum, Bytecode, CompileOptions},
    BytecodeError, Executor, ExternError, Fuel, Lua,
};

fn to_words(data: &[u8]) -> Vec<u32> {
    data.chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .collect()
}

fn as_bytes(words: &[u32]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 4) }
}

fn compile(source: &str) -> Vec<u32> {
    to_words(&bytecode::compile(source.as_bytes(), CompileOptions::default()).unwrap())
}

/// Like `Lua::load_bytecode` and running it, but the bytecode is freed instead of being really static.
fn with_bytecode<R>(words: &[u32], f: impl FnOnce(&mut Lua, &'static [u8]) -> R) -> R {
    let leaked: &'static mut [u32] = words.to_vec().leak();
    let ptr = ptr::from_mut(leaked);
    let mut lua = Lua::core();
    lua.load_print(|_| {});
    let result = f(&mut lua, as_bytes(unsafe { &*ptr }));
    drop(lua);
    drop(unsafe { Box::from_raw(ptr) });
    result
}

fn run(words: &[u32]) -> Result<(), ExternError> {
    with_bytecode(words, |lua, data| {
        let closure = lua.load_bytecode(data)?;
        let executor =
            lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
        lua.execute(&executor)
    })
}

fn scripts() -> Vec<(PathBuf, Vec<u8>)> {
    let mut scripts: Vec<_> = read_dir("./tests/scripts")
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "lua"))
        .map(|path| (path.clone(), read(path).unwrap()))
        .collect();
    scripts.sort();
    assert!(scripts.len() > 20);
    scripts
}

#[test]
fn run_scripts() {
    for (path, source) in scripts() {
        for strip in [false, true] {
            let options = CompileOptions {
                strip,
                ..Default::default()
            };
            let data = bytecode::compile(&source, options).unwrap();
            if let Err(err) = run(&to_words(&data)) {
                panic!("{path:?}: {err}");
            }
        }
    }
}

/// Run `cargo run -p issimo-luac -- crates/issimo/src/stdlib/table/sort.lua` (and the same for `move.lua`) if this fails.
#[test]
fn stdlib_is_up_to_date() {
    for name in ["sort", "move"] {
        let source = read(format!("./src/stdlib/table/{name}.lua")).unwrap();
        let options = CompileOptions {
            name: &format!("{name}.lua"),
            ..Default::default()
        };
        let expected = bytecode::compile(&source, options).unwrap();
        let actual = read(format!("./src/stdlib/table/{name}.luac")).unwrap();
        assert!(actual == expected, "{name}.luac is outdated");
    }
}

#[test]
fn invalid_files() {
    let words = compile("local function f(a) return a .. 'abc' end return f('x')");
    let data = as_bytes(&words);
    fn verify(data: &[u8]) -> Result<usize, BytecodeError> {
        Bytecode::verify(data).map(|b| b.size())
    }
    assert_eq!(verify(data).unwrap(), data.len());

    // Anything after the end is ignored
    let mut longer = words.clone();
    longer.extend([!0; 100]);
    assert_eq!(verify(as_bytes(&longer)).unwrap(), data.len());

    for len in 0..data.len() {
        assert!(matches!(
            verify(&data[..len]),
            Err(BytecodeError::Truncated)
        ));
    }
    assert!(matches!(verify(&data[1..]), Err(BytecodeError::Misaligned)));
    // Empty flash memory
    assert!(matches!(
        verify(as_bytes(&[!0; 100])),
        Err(BytecodeError::BadMagic)
    ));

    // Every change is found
    for bit in 0..words.len() * 32 {
        let mut words = words.clone();
        words[bit / 32] ^= 1 << (bit % 32);
        assert!(verify(as_bytes(&words)).is_err(), "bit {bit}");
    }

    let mut words = words.clone();
    words[1] += 1;
    update_checksum(&mut words);
    assert!(matches!(
        verify(as_bytes(&words)),
        Err(BytecodeError::BadVersion(_))
    ));
}

#[test]
fn not_enough_memory() {
    let mut source = String::from("local t = {}\n");
    for i in 0..200 {
        source += &format!("t.field{i} = function(a) return a .. 'constant number {i}' end\n");
    }
    let words = compile(&source);

    let mut loaded = false;
    for kb in 0..400 {
        with_bytecode(&words, |lua, data| {
            lua.gc_collect();
            let limit = lua.memory_usage() + kb * 1024;
            lua.set_memory_limit(Some(limit));
            match lua.load_bytecode(data) {
                Ok(_) => loaded = true,
                Err(err) => {
                    assert_eq!(err.to_string(), "runtime error: not enough memory");
                    assert!(!loaded);
                }
            }
            assert!(lua.memory_usage() < limit + 16 * 1024);
        });
    }
    assert!(loaded);
}

struct Rng(u64);

impl Rng {
    fn next(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % limit
    }
}

/// Anything that is accepted by the verifier must never panic, whatever it does.
#[test]
fn random_bytecode() {
    let iterations = std::env::var("FUZZ_ITERATIONS").map_or(20_000, |n| n.parse().unwrap());
    let seed = std::env::var("FUZZ_SEED").map_or(1, |n| n.parse().unwrap());

    let programs: Vec<Vec<u32>> = scripts()
        .iter()
        .filter(|(_, source)| source.len() < 3000)
        .map(|(_, source)| {
            to_words(&bytecode::compile(source, CompileOptions::default()).unwrap())
        })
        .chain([
            compile("local a, b = ... local function f(...) a = b return select('#', ...), ... end return f(f(a, f(...)))"),
            compile("local t = { 1, 2, ... } for k, v in pairs(t) do t[k] = function() v = v + 1 return v, t, k end end return t[1]()"),
            compile("local f do local x, y, z = 1, 2, 3 f = function(n) x = y z = n return x, z end end f(1) return f(f(2))"),
            compile("local c = coroutine.create(function(...) local a = ... local g = function() a = a + 1 return a end coroutine.yield(g) return g() end) local _, g = coroutine.resume(c, 1) g() coroutine.resume(c) return g()"),
        ])
        .collect();

    // Fuel must also limit the time of every step, so find out if any of them never ends.
    static ITERATION: AtomicUsize = AtomicUsize::new(0);
    thread::spawn(move || loop {
        let iteration = ITERATION.load(Ordering::Relaxed);
        thread::sleep(Duration::from_secs(20));
        if iteration == ITERATION.load(Ordering::Relaxed) && iteration + 1 < iterations {
            eprintln!("no progress with seed {seed}, iteration {iteration}");
            process::abort();
        }
    });

    let mut rng = Rng(seed);
    let mut accepted = 0;
    for i in 0..iterations {
        ITERATION.store(i, Ordering::Relaxed);
        let mut words = programs[rng.next(programs.len())].clone();
        for _ in 0..1 + rng.next(3) {
            let i = 4 + rng.next(words.len() - 4);
            match rng.next(4) {
                // Small values are more likely to be valid
                0 => words[i] = words[i] & !(0xff << 8) | (rng.next(8) as u32) << 8,
                1 => words[i] = words[i] & !(0xff << 16) | (rng.next(8) as u32) << 16,
                2 => words[i] = words[i] & !(0xff << 24) | (rng.next(8) as u32) << 24,
                _ => {
                    let shift = 8 * rng.next(4);
                    words[i] = words[i] & !(0xff << shift) | (rng.next(256) as u32) << shift;
                }
            }
        }
        update_checksum(&mut words);
        if Bytecode::verify(as_bytes(&words)).is_err() {
            continue;
        }
        accepted += 1;
        if std::env::var("FUZZ_DUMP").is_ok_and(|n| n == i.to_string()) {
            std::fs::write("fuzz.luac", as_bytes(&words)).unwrap();
        }

        let result = catch_unwind(AssertUnwindSafe(|| {
            with_bytecode(&words, |lua, data| {
                lua.set_memory_limit(Some(lua.memory_usage() + 200_000));
                let Ok(closure) = lua.load_bytecode(data) else {
                    return;
                };
                let executor = lua.enter(|ctx| {
                    ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), (1, 2)))
                });
                for _ in 0..20 {
                    let mut fuel = Fuel::with(500);
                    if lua
                        .enter(|ctx| ctx.fetch(&executor).step(ctx, &mut fuel))
                        .unwrap()
                    {
                        break;
                    }
                }
                lua.gc_collect();
            })
        }));
        assert!(result.is_ok(), "panic with seed {seed}, iteration {i}");
    }
    // Otherwise this would not test anything
    assert!(accepted > iterations / 20, "{accepted}");
    println!("{accepted} of {iterations} accepted");
}

#[test]
fn already_verified() {
    for (path, source) in scripts() {
        let words = to_words(&bytecode::compile(&source, CompileOptions::default()).unwrap());
        Bytecode::verify(as_bytes(&words)).unwrap();
        with_bytecode(&words, |lua, data| {
            let closure = lua.load_verified_bytecode(data).unwrap();
            let executor =
                lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
            if let Err(err) = lua.execute::<()>(&executor) {
                panic!("{path:?}: {err}");
            }
        });
    }

    // Missing or old bytecode must still be an error.
    let mut words = compile("return 1");
    assert!(Bytecode::assume_verified(&[]).is_err());
    assert!(Bytecode::assume_verified(as_bytes(&[!0; 100])).is_err());
    assert!(Bytecode::assume_verified(as_bytes(&words[..words.len() - 1])).is_err());
    words[1] += 1;
    assert!(matches!(
        Bytecode::assume_verified(as_bytes(&words)),
        Err(BytecodeError::BadVersion(_))
    ));
}
