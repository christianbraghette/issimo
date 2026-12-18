use std::{env, fs, path::PathBuf, process::ExitCode};

const USAGE: &str = "\
Compile a Lua script to bytecode, which can be loaded with `Lua::load_bytecode`.

Usage: piccolo-luac [options] <script.lua>
       piccolo-luac --check <script.luac>

Options:
  -o <file>    Output file, the default is the name of the script with the extension `.luac`
  -s           Strip line numbers
  --check      Only verify an existing bytecode file
  -h, --help   Show this message
";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("piccolo-luac: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut input = None;
    let mut output = None;
    let mut strip = false;
    let mut check = false;

    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                print!("{USAGE}");
                return Ok(());
            }
            Some("-s") => strip = true,
            Some("--check") => check = true,
            Some("-o") => output = Some(PathBuf::from(args.next().ok_or("missing file after -o")?)),
            Some(option) if option.starts_with('-') => {
                return Err(format!("unknown option {option}\n\n{USAGE}"))
            }
            _ if input.is_none() => input = Some(PathBuf::from(arg)),
            _ => return Err("only one script can be compiled at a time".into()),
        }
    }
    let input = input.ok_or_else(|| format!("missing script\n\n{USAGE}"))?;
    let data = fs::read(&input).map_err(|err| format!("{}: {err}", input.display()))?;

    if check {
        piccolo_luac::verify(&data).map_err(|err| format!("{}: {err}", input.display()))?;
        println!("{}: ok", input.display());
        return Ok(());
    }

    let output = output.unwrap_or_else(|| input.with_extension("luac"));
    if output == input {
        return Err("the output would overwrite the script, use -o".into());
    }
    let name = input.file_name().unwrap_or_default().to_string_lossy();
    let bytecode = piccolo_luac::compile(&name, &data, strip)?;
    fs::write(&output, &bytecode).map_err(|err| format!("{}: {err}", output.display()))?;
    println!("{}: {} bytes", output.display(), bytecode.len());
    Ok(())
}
