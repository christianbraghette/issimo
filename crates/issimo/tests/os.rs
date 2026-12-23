#![cfg(feature = "compiler")]

use std::{cell::RefCell, rc::Rc};

use issimo::{Closure, Executor, ExternError, Lua};

fn lua(time: Option<i64>) -> Lua {
    let mut lua = Lua::core();
    lua.load_os(|| 2_500_000, move || time);
    lua
}

fn run(lua: &mut Lua, source: &str) -> Result<String, ExternError> {
    let executor = lua.try_enter(|ctx| {
        let closure = Closure::load(ctx, Some("main.lua"), source.as_bytes())?;
        Ok(ctx.stash(Executor::start(ctx, closure.into(), ())))
    })?;
    lua.execute::<String>(&executor)
}

#[test]
fn clock_and_time() {
    let mut lua = lua(Some(1_700_000_000));
    assert_eq!(
        run(
            &mut lua,
            "return os.clock() .. ' ' .. os.time() .. ' ' .. os.difftime(10, 4) .. ' ' .. os.difftime(5)"
        )
        .unwrap(),
        "2.5 1700000000 6.0 5.0"
    );
}

#[test]
fn unknown_time_is_nil() {
    let mut lua = lua(None);
    assert_eq!(
        run(
            &mut lua,
            "return tostring(os.time()) .. ' ' .. tostring(os.date())"
        )
        .unwrap(),
        "nil nil"
    );
    // A given time still works.
    assert_eq!(
        run(&mut lua, "return os.date('!%F', 0)").unwrap(),
        "1970-01-01"
    );
}

#[test]
fn time_of_table() {
    let mut lua = lua(None);
    let result = run(
        &mut lua,
        r#"
local results = {}
results[#results + 1] = os.time({year = 2000, month = 2, day = 29})
results[#results + 1] = os.time({year = 2025, month = 1, day = 1, hour = 12, min = 0, sec = 0})
-- Fields outside of their range are normalized, and the table is updated.
local t = {year = 2024, month = 12, day = 32}
results[#results + 1] = os.time(t)
results[#results + 1] = t.year .. "-" .. t.month .. "-" .. t.day .. " " .. t.yday .. " " .. t.wday
results[#results + 1] = os.time({year = 2024, month = 14, day = 1, hour = 0})
results[#results + 1] = os.time({year = 1970, month = 1, day = 1, hour = 0, sec = -1})
return table.concat(results, " ")
"#,
    )
    .unwrap();
    assert_eq!(
        result,
        "951825600 1735732800 1735732800 2025-1-1 1 4 1738368000 -1"
    );
}

#[test]
fn errors_of_time() {
    let mut lua = lua(None);
    let error = |lua: &mut Lua, source: &str| run(lua, source).unwrap_err().to_string();
    assert_eq!(
        error(&mut lua, "return os.time({year = 2000, month = 1})"),
        "lua error: main.lua:1: field 'day' missing in date table"
    );
    assert_eq!(
        error(
            &mut lua,
            "return os.time({year = 2000, month = 1, day = 1.5})"
        ),
        "lua error: main.lua:1: field 'day' is not an integer"
    );
    assert_eq!(
        error(
            &mut lua,
            "return os.time({year = 2040, month = 1, day = 1})"
        ),
        "lua error: main.lua:1: time result cannot be represented in this installation"
    );
    assert_eq!(
        error(&mut lua, "return os.date('%Q', 0)"),
        "lua error: main.lua:1: bad argument #1 to 'date' (invalid conversion specifier '%Q')"
    );
}

#[test]
fn date_formats() {
    let mut lua = lua(Some(1_735_689_599));
    let all = "%a %A %b %B %c|%C %d %D %e %F %g %G %H %I %j %m %M %p %r %R %S %T %u %U %V %w %W %x %X %y %Y";
    let source = format!("return os.date('{all}')");
    assert_eq!(
        run(&mut lua, &source).unwrap(),
        "Tue Tuesday Dec December Tue Dec 31 23:59:59 2024|20 31 12/31/24 31 2024-12-31 25 2025 23 11 \
         366 12 59 PM 11:59:59 PM 23:59 59 23:59:59 2 52 01 2 53 12/31/24 23:59:59 24 2024"
    );

    // Compared with `strftime` of Python, in UTC.
    let cases = [
        (0, "Thu Jan  1 00:00:00 1970|70 1970 00 01 00 001 4 4"),
        (
            951782400,
            "Tue Feb 29 00:00:00 2000|00 2000 09 09 09 060 2 2",
        ),
        (
            1609459200,
            "Fri Jan  1 00:00:00 2021|20 2020 00 53 00 001 5 5",
        ),
        (
            1104537600,
            "Sat Jan  1 00:00:00 2005|04 2004 00 53 00 001 6 6",
        ),
        (
            2147483647,
            "Tue Jan 19 03:14:07 2038|38 2038 03 03 03 019 2 2",
        ),
        (-86400, "Wed Dec 31 00:00:00 1969|70 1970 52 01 52 365 3 3"),
    ];
    for (time, expected) in cases {
        let source = format!("return os.date('!%c|%g %G %U %V %W %j %u %w', {time})");
        assert_eq!(run(&mut lua, &source).unwrap(), expected, "time {time}");
    }

    assert_eq!(
        run(
            &mut lua,
            "local t = os.date('*t', 86400 * 59) return t.year .. t.month .. t.day .. t.hour .. t.yday .. t.wday .. tostring(t.isdst)"
        )
        .unwrap(),
        "1970310601false"
    );
    assert_eq!(
        run(&mut lua, "return os.date('%Ey %OH %% %z %Z \u{e9}', 0)").unwrap(),
        "70 00 % +0000 UTC \u{e9}"
    );
}

#[test]
fn warn() {
    let output = Rc::new(RefCell::new(Vec::new()));
    let mut lua = Lua::core();
    let sink = output.clone();
    lua.load_warn(move |pieces| {
        sink.borrow_mut().push(pieces.concat());
    });
    run(
        &mut lua,
        r#"
warn("one")
warn("two ", 2, " ", 2.5)
warn("@off")
warn("hidden")
warn("@on")
warn("@unknown")
warn("three")
return ""
"#,
    )
    .unwrap();
    assert_eq!(
        *output.borrow(),
        [&b"one"[..], b"two 2 2.5", b"three"].map(|b| b.to_vec())
    );
    assert_eq!(
        run(&mut lua, "warn('a', {})").unwrap_err().to_string(),
        "lua error: main.lua:1: bad argument #2 to 'warn' (string expected, got table)"
    );
    assert_eq!(
        run(&mut lua, "warn()").unwrap_err().to_string(),
        "lua error: main.lua:1: bad argument #1 to 'warn' (string expected, got no value)"
    );
}
