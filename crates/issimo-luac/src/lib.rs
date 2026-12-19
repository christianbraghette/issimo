//! Compiles Lua scripts to bytecode for `issimo`. This runs on a computer, and not on the device.
//!
//! There is a command line tool, `issimo-luac`, but scripts can also be compiled as a part of the firmware.
//! Add this crate to the `[build-dependencies]`, and call [`build`] in `build.rs`:
//!
//! ```no_run
//! fn main() {
//!     issimo_luac::build("src/main.lua");
//! }
//! ```
//!
//! Then load it in the firmware, where `issimo` does not need the `compiler` feature:
//!
//! ```ignore
//! static MAIN: &[u8] = issimo::include_bytecode!(concat!(env!("OUT_DIR"), "/main.luac"));
//!
//! let closure = lua.load_bytecode(MAIN)?;
//! ```

use std::{env, error::Error, fs, path::Path, thread};

// `issimo` needs an implementation of this, which is normally provided by the firmware.
use critical_section as _;
use issimo::bytecode::{self, Bytecode, CompileOptions};

// The main thread does not have enough stack space for this on some systems.
const MAX_NESTING: usize = 1000;
const STACK_SIZE: usize = 256 * 1024 * 1024;

/// Compile a script, with the name that is used for it in error messages.
///
/// Line numbers are not included if `strip` is true, which makes the bytecode smaller.
pub fn compile(name: &str, source: &[u8], strip: bool) -> Result<Vec<u8>, String> {
    let options = CompileOptions {
        name,
        strip,
        max_nesting: MAX_NESTING,
    };
    thread::scope(|scope| {
        thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn_scoped(scope, || {
                let bytecode = bytecode::compile(skip_prefix(source), options)
                    .map_err(|err| format!("{name}: {}", format_error(&err)))?;
                // Find any mistake of the compiler here, and not on the device.
                verify(&bytecode).map_err(|err| format!("{name}: {err}"))?;
                Ok(bytecode)
            })
            .expect("could not create thread")
            .join()
            .expect("compiler panicked")
    })
}

/// Check that this is valid bytecode, which may have any alignment.
pub fn verify(data: &[u8]) -> Result<(), String> {
    with_bytecode(data, |_| ())
}

/// Returns everything that a bytecode file needs from the firmware, see [`issimo::bytecode::Import`].
pub fn imports(data: &[u8]) -> Result<Vec<String>, String> {
    with_bytecode(data, |bytecode| {
        bytecode.imports().map(|i| i.to_string()).collect()
    })
}

fn with_bytecode<T>(data: &[u8], f: impl FnOnce(Bytecode) -> T) -> Result<T, String> {
    let words: Vec<u32> = data
        .chunks(4)
        .map(|chunk| {
            let mut bytes = [0; 4];
            bytes[..chunk.len()].copy_from_slice(chunk);
            u32::from_ne_bytes(bytes)
        })
        .collect();
    // SAFETY: any `u32` is also four valid bytes, and there are at least as many of them as in `data`.
    let aligned = unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), data.len()) };
    match Bytecode::verify(aligned) {
        Ok(bytecode) => Ok(f(bytecode)),
        Err(err) => Err(err.to_string()),
    }
}

/// Compile a script inside of a build script. The output has the extension `.luac`, and is written to
/// `OUT_DIR`. Cargo runs the build script again when the Lua script has changed.
///
/// # Panics
///
/// Panics if there is any error, which makes the build fail with that error.
pub fn build(path: impl AsRef<Path>) {
    let path = path.as_ref();
    println!("cargo::rerun-if-changed={}", path.display());
    let source = fs::read(path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    let file_name = path.file_name().expect("not a file");
    let bytecode =
        compile(&file_name.to_string_lossy(), &source, false).unwrap_or_else(|err| panic!("{err}"));
    let out_dir = env::var_os("OUT_DIR").expect("this can only be used in a build script");
    let output = Path::new(&out_dir).join(file_name).with_extension("luac");
    fs::write(&output, bytecode).unwrap_or_else(|err| panic!("{}: {err}", output.display()));
}

fn format_error(err: &dyn Error) -> String {
    let mut message = err.to_string();
    let mut source = err.source();
    while let Some(err) = source {
        message += &format!(": {err}");
        source = err.source();
    }
    message
}

/// Skip a byte order mark and a line starting with `#`, like the official interpreter. The newline is kept
/// so that line numbers don't change.
fn skip_prefix(source: &[u8]) -> &[u8] {
    let source = source.strip_prefix(b"\xef\xbb\xbf").unwrap_or(source);
    if source.starts_with(b"#") {
        let end = source.iter().position(|&c| c == b'\n');
        &source[end.unwrap_or(source.len())..]
    } else {
        source
    }
}
