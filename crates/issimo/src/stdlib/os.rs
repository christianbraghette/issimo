//! `os.clock`, `os.date`, `os.difftime`, and `os.time`, with clocks that are provided by the firmware.
//!
//! There are no time zones, the local time is always UTC.

use alloc::rc::Rc;
use core::fmt::{self, Write};

use crate::{
    error::ErrorMessage,
    value::{ByteCounter, ByteWriter},
    Callback, CallbackReturn, Context, Error, Integer, Number, Table, TypeError, Value,
};

const SECONDS_PER_DAY: i64 = 24 * 60 * 60;

/// Load the `os` library, which only contains `os.clock`, `os.date`, `os.difftime`, and `os.time`.
///
/// `clock` returns the time in microseconds since some fixed point, usually the start of the firmware. It is
/// the result of `os.clock`, which in PUC-Rio Lua is the CPU time of the program.
///
/// `time` returns the current Unix time in seconds, or `None` if it is not known, for example before it has
/// been received from the network. Then `os.time()` and `os.date()` return `nil`.
pub fn load_os<'gc>(
    ctx: Context<'gc>,
    clock: impl Fn() -> u64 + 'static,
    time: impl Fn() -> Option<i64> + 'static,
) {
    let os = Table::new(&ctx);
    let time: Rc<dyn Fn() -> Option<i64>> = Rc::new(time);

    os.set_field(
        ctx,
        "clock",
        Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            let seconds = clock() as f64 / 1_000_000.0;
            stack.replace(ctx, seconds as Number);
            Ok(CallbackReturn::Return)
        }),
    );

    os.set_field(
        ctx,
        "difftime",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let (t2, t1): (Integer, Option<Integer>) = stack.consume(ctx)?;
            let difference = f64::from(t2) - f64::from(t1.unwrap_or(0));
            stack.replace(ctx, difference as Number);
            Ok(CallbackReturn::Return)
        }),
    );

    let current = time.clone();
    os.set_field(
        ctx,
        "time",
        Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            let seconds = match stack.get(0) {
                Value::Nil => match current() {
                    Some(seconds) => seconds,
                    None => {
                        stack.replace(ctx, Value::Nil);
                        return Ok(CallbackReturn::Return);
                    }
                },
                Value::Table(date) => {
                    let seconds = time_of_table(ctx, date)?;
                    // Like `mktime`, write back the fields after normalizing them.
                    let date_time = DateTime::new(seconds).ok_or(NOT_REPRESENTABLE)?;
                    date_time.set_fields(ctx, date)?;
                    seconds
                }
                value => {
                    return Err(TypeError::new("table", value.type_name())
                        .with_argument(1)
                        .into())
                }
            };
            let seconds = Integer::try_from(seconds).map_err(|_| NOT_REPRESENTABLE)?;
            stack.replace(ctx, seconds);
            Ok(CallbackReturn::Return)
        }),
    );

    os.set_field(
        ctx,
        "date",
        Callback::from_fn(&ctx, move |ctx, exec, mut stack| {
            let format = match stack.get(0) {
                Value::Nil => ctx.intern_static(b"%c"),
                value => value
                    .into_string(ctx)
                    .ok_or_else(|| TypeError::new("string", value.type_name()).with_argument(1))?,
            };
            let seconds =
                match stack.get(1) {
                    Value::Nil => match time() {
                        Some(seconds) => seconds,
                        None => {
                            stack.replace(ctx, Value::Nil);
                            return Ok(CallbackReturn::Return);
                        }
                    },
                    value => i64::from(value.to_integer().ok_or_else(|| {
                        TypeError::new("number", value.type_name()).with_argument(2)
                    })?),
                };
            let date_time = DateTime::new(seconds).ok_or(NOT_REPRESENTABLE)?;

            // The local time is always UTC.
            let format = format.as_bytes();
            let format = format.strip_prefix(b"!").unwrap_or(format);
            if format.starts_with(b"*t") {
                let table = Table::new(&ctx);
                date_time.set_fields(ctx, table)?;
                stack.replace(ctx, table);
                return Ok(CallbackReturn::Return);
            }

            let formatted = Formatted { format, date_time };
            if let Some(conversion) = formatted.invalid_conversion() {
                let message = invalid_conversion(ctx, conversion).to_value(ctx);
                return Err(exec.error_with_position(ctx, message, 1));
            }
            let mut len = ByteCounter(0);
            formatted.write(&mut len).map_err(|_| ctx.memory_error())?;
            let string = ctx
                .try_build_string(len.0, |buffer| {
                    let _ = formatted.write(&mut ByteWriter(buffer));
                })
                .map_err(|_| ctx.memory_error())?;
            stack.replace(ctx, string);
            Ok(CallbackReturn::Return)
        }),
    );

    ctx.set_global("os", os);
}

const NOT_REPRESENTABLE: ErrorMessage =
    ErrorMessage("time result cannot be represented in this installation");

fn invalid_conversion<'gc>(ctx: Context<'gc>, conversion: &[u8]) -> Error<'gc> {
    crate::thread::string_error(
        ctx,
        format_args!(
            "bad argument #1 to 'date' (invalid conversion specifier '%{}')",
            crate::string_utils::display_utf8_lossy(conversion)
        ),
    )
}

/// The Unix time of the fields of a table, which may be outside of their usual range.
fn time_of_table<'gc>(ctx: Context<'gc>, date: Table<'gc>) -> Result<i64, Error<'gc>> {
    fn field<'gc>(
        ctx: Context<'gc>,
        date: Table<'gc>,
        name: &'static str,
        default: Option<Integer>,
    ) -> Result<i64, Error<'gc>> {
        let message = |missing: bool| {
            ErrorMessage(match (name, missing) {
                ("year", true) => "field 'year' missing in date table",
                ("month", true) => "field 'month' missing in date table",
                ("day", true) => "field 'day' missing in date table",
                ("year", false) => "field 'year' is not an integer",
                ("month", false) => "field 'month' is not an integer",
                ("day", false) => "field 'day' is not an integer",
                ("hour", _) => "field 'hour' is not an integer",
                ("min", _) => "field 'min' is not an integer",
                _ => "field 'sec' is not an integer",
            })
        };
        match date.get_value(ctx, name) {
            Value::Nil => default.map(i64::from).ok_or_else(|| message(true).into()),
            value => value
                .to_integer()
                .map(i64::from)
                .ok_or_else(|| message(false).into()),
        }
    }

    let year = field(ctx, date, "year", None)?;
    let month = field(ctx, date, "month", None)?;
    let day = field(ctx, date, "day", None)?;
    let hour = field(ctx, date, "hour", Some(12))?;
    let min = field(ctx, date, "min", Some(0))?;
    let sec = field(ctx, date, "sec", Some(0))?;

    // The month can be outside of 1 to 12, it then changes the year.
    let year = year + (month - 1).div_euclid(12);
    let month = (month - 1).rem_euclid(12) + 1;
    let days = days_from_civil(year, month, 1) + day - 1;
    Ok(days * SECONDS_PER_DAY + hour * 3600 + min * 60 + sec)
}

/// The number of days since 1970-01-01 of a date in the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// A point in time in UTC.
#[derive(Copy, Clone)]
struct DateTime {
    year: i64,
    /// 1 to 12.
    month: i64,
    /// 1 to 31.
    day: i64,
    hour: i64,
    min: i64,
    sec: i64,
    /// 0 is Sunday.
    weekday: i64,
    /// 1 to 366.
    yearday: i64,
}

impl DateTime {
    /// Returns `None` if the year does not fit into an `Integer`.
    fn new(seconds: i64) -> Option<Self> {
        let days = seconds.div_euclid(SECONDS_PER_DAY);
        let time = seconds.rem_euclid(SECONDS_PER_DAY);

        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let day_of_era = z - era * 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let mp = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = year_of_era + era * 400 + i64::from(month <= 2);
        Integer::try_from(year).ok()?;

        Some(Self {
            year,
            month,
            day,
            hour: time / 3600,
            min: time / 60 % 60,
            sec: time % 60,
            // 1970-01-01 was a Thursday.
            weekday: (days + 4).rem_euclid(7),
            yearday: days - days_from_civil(year, 1, 1) + 1,
        })
    }

    fn set_fields<'gc>(&self, ctx: Context<'gc>, table: Table<'gc>) -> Result<(), Error<'gc>> {
        let fields = [
            ("year", self.year),
            ("month", self.month),
            ("day", self.day),
            ("hour", self.hour),
            ("min", self.min),
            ("sec", self.sec),
            ("yday", self.yearday),
            ("wday", self.weekday + 1),
        ];
        for (name, value) in fields {
            // The year has been checked, everything else is small.
            table.set(ctx, name, value as Integer)?;
        }
        table.set(ctx, "isdst", false)?;
        Ok(())
    }

    /// The year of the ISO 8601 week, and the number of the week from 1 to 53.
    fn iso_week(&self) -> (i64, i64) {
        // The week with the first Thursday of the year is week 1, weeks start on Monday.
        let weekday = (self.weekday + 6) % 7;
        let week = (self.yearday - 1 - weekday + 10) / 7;
        let is_leap = |year: i64| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let weeks_in = |year: i64| {
            let jan1 = (days_from_civil(year, 1, 1) + 3).rem_euclid(7);
            if jan1 == 3 || (jan1 == 2 && is_leap(year)) {
                53
            } else {
                52
            }
        };
        if week < 1 {
            (self.year - 1, weeks_in(self.year - 1))
        } else if week > weeks_in(self.year) {
            (self.year + 1, 1)
        } else {
            (self.year, week)
        }
    }
}

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// The result of `os.date` with a format like the one of `strftime`, in the "C" locale.
struct Formatted<'a> {
    format: &'a [u8],
    date_time: DateTime,
}

impl<'a> Formatted<'a> {
    /// The conversions of C99, which can have the modifiers `E` and `O`. They do nothing in the "C" locale.
    fn conversion(rest: &[u8]) -> Option<(u8, usize)> {
        const VALID: &[u8] = b"aAbBcCdDeFgGhHIjmMnprRStTuUVwWxXyYzZ%";
        const E: &[u8] = b"cCxXyY";
        const O: &[u8] = b"deHImMSuUVwWy";
        match *rest {
            [b'E', c, ..] if E.contains(&c) => Some((c, 2)),
            [b'O', c, ..] if O.contains(&c) => Some((c, 2)),
            [c, ..] if VALID.contains(&c) => Some((c, 1)),
            _ => None,
        }
    }

    /// The first conversion that is not valid, if there is one.
    fn invalid_conversion(&self) -> Option<&'a [u8]> {
        let mut rest = self.format;
        while let Some(i) = rest.iter().position(|&b| b == b'%') {
            rest = &rest[i + 1..];
            match Self::conversion(rest) {
                Some((_, len)) => rest = &rest[len..],
                None => return Some(&rest[..rest.len().min(2)]),
            }
        }
        None
    }

    fn write_conversion(&self, f: &mut impl Output, conversion: u8) -> fmt::Result {
        let t = &self.date_time;
        let hour12 = if t.hour % 12 == 0 { 12 } else { t.hour % 12 };
        let weekday = WEEKDAYS[t.weekday as usize];
        let month = MONTHS[t.month as usize - 1];
        match conversion {
            b'a' => f.write_str(&weekday[..3]),
            b'A' => f.write_str(weekday),
            b'b' | b'h' => f.write_str(&month[..3]),
            b'B' => f.write_str(month),
            b'c' => write!(
                f,
                "{} {} {:2} {:02}:{:02}:{:02} {}",
                &weekday[..3],
                &month[..3],
                t.day,
                t.hour,
                t.min,
                t.sec,
                t.year
            ),
            b'C' => write!(f, "{:02}", t.year.div_euclid(100)),
            b'd' => write!(f, "{:02}", t.day),
            b'D' | b'x' => write!(
                f,
                "{:02}/{:02}/{:02}",
                t.month,
                t.day,
                t.year.rem_euclid(100)
            ),
            b'e' => write!(f, "{:2}", t.day),
            b'F' => write!(f, "{}-{:02}-{:02}", t.year, t.month, t.day),
            b'g' => write!(f, "{:02}", t.iso_week().0.rem_euclid(100)),
            b'G' => write!(f, "{}", t.iso_week().0),
            b'H' => write!(f, "{:02}", t.hour),
            b'I' => write!(f, "{:02}", hour12),
            b'j' => write!(f, "{:03}", t.yearday),
            b'm' => write!(f, "{:02}", t.month),
            b'M' => write!(f, "{:02}", t.min),
            b'n' => f.write_str("\n"),
            b'p' => f.write_str(if t.hour < 12 { "AM" } else { "PM" }),
            b'r' => write!(
                f,
                "{:02}:{:02}:{:02} {}",
                hour12,
                t.min,
                t.sec,
                if t.hour < 12 { "AM" } else { "PM" }
            ),
            b'R' => write!(f, "{:02}:{:02}", t.hour, t.min),
            b'S' => write!(f, "{:02}", t.sec),
            b't' => f.write_str("\t"),
            b'T' | b'X' => write!(f, "{:02}:{:02}:{:02}", t.hour, t.min, t.sec),
            b'u' => write!(f, "{}", if t.weekday == 0 { 7 } else { t.weekday }),
            b'U' => write!(f, "{:02}", (t.yearday - 1 + 7 - t.weekday) / 7),
            b'V' => write!(f, "{:02}", t.iso_week().1),
            b'w' => write!(f, "{}", t.weekday),
            b'W' => write!(f, "{:02}", (t.yearday - 1 + 7 - (t.weekday + 6) % 7) / 7),
            b'y' => write!(f, "{:02}", t.year.rem_euclid(100)),
            b'Y' => write!(f, "{}", t.year),
            b'z' => f.write_str("+0000"),
            b'Z' => f.write_str("UTC"),
            b'%' => f.write_str("%"),
            _ => Err(fmt::Error),
        }
    }
}

/// Where the result of `os.date` is written to.
trait Output: Write {
    fn write_bytes(&mut self, bytes: &[u8]);
}

impl Output for ByteCounter {
    fn write_bytes(&mut self, bytes: &[u8]) {
        self.0 += bytes.len();
    }
}

impl<'a> Output for ByteWriter<'a> {
    fn write_bytes(&mut self, bytes: &[u8]) {
        ByteWriter::write_bytes(self, bytes);
    }
}

impl<'a> Formatted<'a> {
    /// The conversions must have been checked with `invalid_conversion`.
    fn write(&self, out: &mut impl Output) -> fmt::Result {
        let mut rest = self.format;
        while !rest.is_empty() {
            let literal = rest.iter().position(|&b| b == b'%').unwrap_or(rest.len());
            // The format may contain arbitrary bytes, which are written unchanged.
            out.write_bytes(&rest[..literal]);
            rest = &rest[literal..];
            if rest.is_empty() {
                break;
            }
            let (conversion, len) = Self::conversion(&rest[1..]).ok_or(fmt::Error)?;
            self.write_conversion(out, conversion)?;
            rest = &rest[1 + len..];
        }
        Ok(())
    }
}
