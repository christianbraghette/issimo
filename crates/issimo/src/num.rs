//! The numeric types used by the VM, and all of the required operations on them.
//!
//! Both integers and floats are 32 bits wide, which is the same configuration as PUC-Rio Lua built
//! with `LUA_32BITS`. This keeps [`Value`](crate::Value) at only two words on 32-bit systems, and
//! microcontrollers like the ESP32 only have hardware support for single precision floats.
//!
//! An `f32` can only represent integers exactly up to 2^24, which is much less than the range of an
//! `i32`. Because of this, comparisons between integers and floats must never be implemented by
//! casting the integer to a float.

use core::{
    fmt::{self, Write},
    str,
};

use crate::value::ByteWriter;

/// The type of Lua integers.
pub type Integer = i32;

/// The unsigned counterpart of [`Integer`].
pub type Unsigned = u32;

/// The type of Lua floats.
pub type Number = f32;

/// 2^31, the first number after the range of `Integer`.
const LIMIT: Number = 2147483648.0;

/// Returns the integer which is exactly equal to the given number, if there is one.
#[inline]
pub fn number_to_integer(n: Number) -> Option<Integer> {
    if n >= -LIMIT && n < LIMIT {
        let i = n as Integer;
        (i as Number == n).then_some(i)
    } else {
        None
    }
}

#[inline]
pub fn integer_eq_number(i: Integer, n: Number) -> bool {
    number_to_integer(n) == Some(i)
}

/// `i < n`
#[inline]
pub fn integer_lt_number(i: Integer, n: Number) -> bool {
    if n >= LIMIT {
        true
    } else if n > -LIMIT {
        i < ceil(n) as Integer
    } else {
        false // less than any integer, or NaN
    }
}

/// `i <= n`
#[inline]
pub fn integer_le_number(i: Integer, n: Number) -> bool {
    if n >= LIMIT {
        true
    } else if n >= -LIMIT {
        i <= floor(n) as Integer
    } else {
        false // less than any integer, or NaN
    }
}

/// `n < i`
#[inline]
pub fn number_lt_integer(n: Number, i: Integer) -> bool {
    !n.is_nan() && !integer_le_number(i, n)
}

/// `n <= i`
#[inline]
pub fn number_le_integer(n: Number, i: Integer) -> bool {
    !n.is_nan() && !integer_lt_number(i, n)
}

/// Integer division rounded towards negative infinity, returns `None` when dividing by zero.
#[inline]
pub fn integer_floor_div(a: Integer, b: Integer) -> Option<Integer> {
    if b == 0 {
        return None;
    }
    let d = a.wrapping_div(b);
    let r = a.wrapping_rem(b);
    Some(if r != 0 && (r ^ b) < 0 { d - 1 } else { d })
}

/// The Lua modulus operator, for which the result has the sign of the divisor. Returns `None` when
/// dividing by zero.
#[inline]
pub fn integer_modulo(a: Integer, b: Integer) -> Option<Integer> {
    if b == 0 {
        return None;
    }
    let r = a.wrapping_rem(b);
    Some(if r != 0 && (r ^ b) < 0 { r + b } else { r })
}

/// The Lua modulus operator, for which the result has the sign of the divisor.
#[inline]
pub fn number_modulo(a: Number, b: Number) -> Number {
    let r = fmod(a, b);
    // Multiplying them would underflow for very small numbers.
    if (r < 0.0 && b > 0.0) || (r > 0.0 && b < 0.0) {
        r + b
    } else {
        r
    }
}

// `core` does not have any of these functions, so they come from `libm`. They are also used if `std`
// is available, in order to have exactly the same results on every platform.
macro_rules! libm_functions {
    ($($name:ident($($arg:ident),*) = $libm:ident;)*) => {
        $(
            #[inline]
            pub fn $name($($arg: Number),*) -> Number {
                libm::$libm($($arg),*)
            }
        )*
    };
}

libm_functions! {
    floor(n) = floorf;
    ceil(n) = ceilf;
    trunc(n) = truncf;
    sqrt(n) = sqrtf;
    pow(a, b) = powf;
    fmod(a, b) = fmodf;
    exp(n) = expf;
    ln(n) = logf;
    log2(n) = log2f;
    log10(n) = log10f;
    sin(n) = sinf;
    cos(n) = cosf;
    tan(n) = tanf;
    asin(n) = asinf;
    acos(n) = acosf;
    atan2(a, b) = atan2f;
}

/// The decimal digits of an integer. This is a lot faster than `fmt::Display`.
pub(crate) struct IntegerDigits {
    buffer: [u8; 11],
    start: u8,
}

impl IntegerDigits {
    pub fn new(i: Integer) -> Self {
        let mut buffer = [0; 11];
        let mut start = buffer.len();
        let mut rest = i.unsigned_abs();
        loop {
            start -= 1;
            buffer[start] = b'0' + (rest % 10) as u8;
            rest /= 10;
            if rest == 0 {
                break;
            }
        }
        if i < 0 {
            start -= 1;
            buffer[start] = b'-';
        }
        Self {
            buffer,
            start: start as u8,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buffer[self.start as usize..]
    }
}

/// Displays a float like PUC-Rio Lua does, which is `%.7g` with a `.0` if it would look like an integer.
pub fn display_number(n: Number) -> impl fmt::Display {
    struct DisplayNumber(Number);

    impl fmt::Display for DisplayNumber {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            let n = self.0;
            if n.is_sign_negative() {
                f.write_str("-")?;
            }
            if n.is_nan() {
                return f.write_str("nan");
            } else if n.is_infinite() {
                return f.write_str("inf");
            }
            let mut buffer = [0; 24];
            let mut writer = ByteWriter(&mut buffer);
            write_general(&mut writer, n.abs(), 7, false)?;
            let unused = writer.0.len();
            let text = &buffer[..buffer.len() - unused];
            f.write_str(str::from_utf8(text).map_err(|_| fmt::Error)?)?;
            if text.iter().all(|c| c.is_ascii_digit()) {
                f.write_str(".0")?;
            }
            Ok(())
        }
    }

    DisplayNumber(n)
}

/// Write a positive and finite number like `%g` in C. The precision is the number of significant digits, it
/// must be from 1 to 99. Trailing zeros are only kept if `alternate` is set.
pub(crate) fn write_general(
    f: &mut impl Write,
    n: Number,
    precision: usize,
    alternate: bool,
) -> fmt::Result {
    // This always has the form `d.ddde-dd`, with the last digit correctly rounded.
    let mut buffer = [0; 112];
    let mut writer = ByteWriter(&mut buffer);
    write!(writer, "{:.*e}", precision - 1, n)?;
    let unused = writer.0.len();
    let end = buffer.len() - unused;
    if precision > 1 {
        // Remove the point
        buffer[..2].reverse();
    }
    let digits_start = (precision > 1) as usize;
    let digits_end = digits_start + precision;
    let exponent: i32 = str::from_utf8(&buffer[digits_end + 1..end])
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or(fmt::Error)?;
    let digits = &buffer[digits_start..digits_end];
    let len = if alternate {
        precision
    } else {
        digits.iter().rposition(|&d| d != b'0').map_or(1, |i| i + 1)
    };
    let digits = str::from_utf8(digits).map_err(|_| fmt::Error)?;

    if !(-4..precision as i32).contains(&exponent) {
        f.write_str(&digits[..1])?;
        if len > 1 || alternate {
            f.write_str(".")?;
            f.write_str(&digits[1..len])?;
        }
        let sign = if exponent < 0 { '-' } else { '+' };
        write!(f, "e{sign}{:02}", exponent.unsigned_abs())
    } else if exponent < 0 {
        f.write_str("0.")?;
        for _ in 1..-exponent {
            f.write_str("0")?;
        }
        f.write_str(&digits[..len])
    } else {
        let point = exponent as usize + 1;
        f.write_str(&digits[..point])?;
        if len > point || alternate {
            f.write_str(".")?;
            f.write_str(&digits[point..len.max(point)])?;
        }
        Ok(())
    }
}

/// The pseudorandom number generator of PUC-Rio Lua 5.4 (xoshiro256**), which gives the same numbers for
/// the same seed. Not cryptographically secure.
#[derive(Debug, Clone)]
pub struct Rng([u64; 4]);

impl Rng {
    /// Create a generator for which the whole sequence is determined by these two values, like
    /// `math.randomseed(a, b)`.
    pub fn from_seed(a: u32, b: u32) -> Self {
        // The second value avoids a state of only zeros.
        let mut rng = Self([a.into(), 0xff, b.into(), 0]);
        // Spread the seed over the whole state.
        for _ in 0..16 {
            rng.next_u64();
        }
        rng
    }

    pub fn next_u64(&mut self) -> u64 {
        let [s0, s1, s2, s3] = self.0;
        let s2 = s2 ^ s0;
        let s3 = s3 ^ s1;
        let result = s1.wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        self.0 = [s0 ^ s3, s1 ^ s2, s2 ^ (s1 << 17), s3.rotate_left(45)];
        result
    }

    /// The lower half of the next value, which is the result of `math.random(0)`.
    pub fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }

    /// Returns a uniformly distributed number in `[0, 1)`, from the higher bits of the next value.
    pub fn next_number(&mut self) -> Number {
        number_of(self.next_u64())
    }

    /// Returns a uniformly distributed integer in `low..=high`.
    ///
    /// # Panics
    ///
    /// Panics if `low > high`.
    pub fn next_in_range(&mut self, low: Integer, high: Integer) -> Integer {
        let value = self.next_u64();
        self.project(value, low, high)
    }

    /// Turn a value into an integer in `low..=high`, taking more values if it is not in this range.
    pub(crate) fn project(&mut self, value: u64, low: Integer, high: Integer) -> Integer {
        assert!(low <= high);
        let range = high.wrapping_sub(low) as Unsigned;
        let mut v = value as Unsigned;
        if range & range.wrapping_add(1) != 0 {
            // Reject values which are out of range after reducing them to the smallest possible number
            // of bits, which takes less than two attempts on average.
            let mask = Unsigned::MAX >> range.leading_zeros();
            loop {
                v &= mask;
                if v <= range {
                    break;
                }
                v = self.next_u32();
            }
        } else {
            v &= range;
        }
        low.wrapping_add(v as Integer)
    }
}

/// The higher bits of a random value as a number in `[0, 1)`.
fn number_of(value: u64) -> Number {
    const DIGITS: u32 = Number::MANTISSA_DIGITS;
    (value >> (64 - DIGITS)) as Number * (0.5 / (1u64 << (DIGITS - 1)) as Number)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_comparisons_are_exact() {
        let integers = [
            Integer::MIN,
            Integer::MIN + 1,
            -16777217,
            -16777216,
            -2,
            -1,
            0,
            1,
            2,
            16777215,
            16777216,
            16777217,
            Integer::MAX - 1,
            Integer::MAX,
        ];
        let numbers = [
            Number::NEG_INFINITY,
            -4e9,
            -LIMIT,
            -16777216.0,
            -1.5,
            -1.0,
            -0.5,
            -0.0,
            0.0,
            0.5,
            1.0,
            1.5,
            16777216.0,
            16777218.0,
            2147483520.0,
            LIMIT,
            Number::INFINITY,
            Number::NAN,
        ];
        for i in integers {
            for n in numbers {
                // Both types can be exactly converted to a `f64`
                let (wi, wn) = (i as f64, n as f64);
                assert_eq!(integer_eq_number(i, n), wi == wn, "{i} == {n}");
                assert_eq!(integer_lt_number(i, n), wi < wn, "{i} < {n}");
                assert_eq!(integer_le_number(i, n), wi <= wn, "{i} <= {n}");
                assert_eq!(number_lt_integer(n, i), wn < wi, "{n} < {i}");
                assert_eq!(number_le_integer(n, i), wn <= wi, "{n} <= {i}");
            }
        }
    }

    #[test]
    fn integer_division() {
        let values = [Integer::MIN, -7, -3, -1, 1, 3, 7, Integer::MAX];
        for a in values {
            for b in values {
                let (wa, wb) = (a as i64, b as i64);
                let r = wa.rem_euclid(wb);
                let modulo = if r != 0 && wb < 0 { r + wb } else { r };
                assert_eq!(integer_modulo(a, b), Some(modulo as Integer));
                assert_eq!(
                    integer_floor_div(a, b),
                    Some(((wa - modulo) / wb) as Integer)
                );
            }
            assert_eq!(integer_modulo(a, 0), None);
            assert_eq!(integer_floor_div(a, 0), None);
        }
    }

    #[test]
    fn number_format() {
        use std::string::ToString;

        // The output of `string.format("%.7g")`, with ".0" where `tostring` adds it.
        for (n, expected) in [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (3.0, "3.0"),
            (0.1, "0.1"),
            (-1.5, "-1.5"),
            (100000.0, "100000.0"),
            (1234567.0, "1234567.0"),
            (1e7, "1e+07"),
            (16777216.0, "1.677722e+07"),
            (1e15, "1e+15"),
            (3.4028235e38, "3.402823e+38"),
            (0.0001, "0.0001"),
            (0.00012345, "0.00012345"),
            (0.00001, "1e-05"),
            (1e-45, "1.401298e-45"),
            (core::f32::consts::PI, "3.141593"),
            (999999.94, "999999.9"),
            (9999999.0, "9999999.0"),
            (Number::INFINITY, "inf"),
            (Number::NEG_INFINITY, "-inf"),
            (Number::NAN.copysign(1.0), "nan"),
        ] {
            assert_eq!(display_number(n).to_string(), expected);
        }
    }

    #[test]
    fn integer_digits() {
        use std::string::ToString;

        for i in [0, 1, -1, 9, 10, 99, -100, Integer::MAX, Integer::MIN] {
            assert_eq!(IntegerDigits::new(i).as_bytes(), i.to_string().as_bytes());
        }
    }

    #[test]
    fn rng_range() {
        let mut rng = Rng::from_seed(1, 2);
        let mut seen = [false; 7];
        for _ in 0..1000 {
            seen[(rng.next_in_range(-3, 3) + 3) as usize] = true;
            assert!((0.0..1.0).contains(&rng.next_number()));
            assert_eq!(rng.next_in_range(5, 5), 5);
            rng.next_in_range(Integer::MIN, Integer::MAX);
        }
        assert_eq!(seen, [true; 7]);
    }
}
