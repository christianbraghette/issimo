//! Lua patterns, as used by `string.find`, `string.match`, `string.gmatch`, and `string.gsub`.
//!
//! The algorithm is the same backtracking search as in PUC-Rio Lua. Instead of using recursion, the points
//! to go back to are stored in an explicit stack, so it does not need more of the native stack for long
//! patterns. It can also be paused after any number of steps, because some patterns take a very long time.

use allocator_api2::vec;
use issimo_gc::{
    allocator_api::{try_reserve, MetricsAlloc},
    Collect, Mutation,
};

use crate::error::ErrorMessage;

/// As in PUC-Rio Lua.
pub const MAX_CAPTURES: usize = 32;

const ESCAPE: u8 = b'%';
pub const SPECIALS: &[u8] = b"^$*+?.([%-";

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Capture {
    /// Start and end
    Range(u32, u32),
    /// The index of a position capture `()`
    Position(u32),
    Open(u32),
}

/// What to do if the current attempt fails.
#[derive(Copy, Clone, Collect)]
#[collect(require_static)]
enum Choice {
    /// Continue at this position of the subject and the pattern.
    Resume { s: u32, p: u32 },
    /// The greedy repetition of a single character at `p`, which has matched everything from `min` to `s`.
    Greedy { min: u32, s: u32, p: u32 },
    /// The repetition that matches as few characters as possible.
    Lazy { s: u32, p: u32 },
    /// Undo a change of a capture.
    Restore { index: u8, capture: Capture },
    /// Remove the last capture.
    Pop,
}

pub enum Step {
    /// There is more to do.
    Pending,
    Failed,
    /// The end of the match, the captures are available.
    Matched(u32),
}

pub enum PatternError {
    Message(ErrorMessage),
    InvalidCapture(usize),
    OutOfMemory,
}

impl From<ErrorMessage> for PatternError {
    fn from(err: ErrorMessage) -> Self {
        Self::Message(err)
    }
}

fn error<T>(message: &'static str) -> Result<T, PatternError> {
    Err(ErrorMessage(message).into())
}

/// A match of a pattern at one position of the subject. Both are not stored here, and must always be the
/// same.
#[derive(Collect)]
#[collect(no_drop)]
pub struct Matcher<'gc> {
    #[collect(require_static)]
    captures: [Capture; MAX_CAPTURES],
    capture_count: u8,
    choices: vec::Vec<Choice, MetricsAlloc<'gc>>,
    s: u32,
    p: u32,
}

impl<'gc> Matcher<'gc> {
    pub fn new(mc: &Mutation<'gc>) -> Self {
        Self {
            captures: [Capture::Open(0); MAX_CAPTURES],
            capture_count: 0,
            choices: vec::Vec::new_in(MetricsAlloc::new(mc)),
            s: 0,
            p: 0,
        }
    }

    /// Begin a new match.
    pub fn start(&mut self, s: usize, p: usize) {
        self.choices.clear();
        self.capture_count = 0;
        self.s = s as u32;
        self.p = p as u32;
    }

    pub fn captures(&self) -> &[Capture] {
        &self.captures[..self.capture_count as usize]
    }

    fn push(&mut self, choice: Choice) -> Result<(), PatternError> {
        if self.choices.len() == self.choices.capacity() {
            let additional = self.choices.len().max(8);
            try_reserve(&mut self.choices, additional).map_err(|_| PatternError::OutOfMemory)?;
        }
        self.choices.push(choice);
        Ok(())
    }

    /// Continue for at most `fuel` steps.
    pub fn run(
        &mut self,
        subject: &[u8],
        pattern: &[u8],
        fuel: &mut usize,
    ) -> Result<Step, PatternError> {
        loop {
            if *fuel == 0 {
                return Ok(Step::Pending);
            }
            *fuel -= 1;
            if self.p as usize == pattern.len() {
                return Ok(Step::Matched(self.s));
            }
            if !self.step(subject, pattern, fuel)? && !self.backtrack(subject, pattern)? {
                return Ok(Step::Failed);
            }
        }
    }

    /// Match the next item of the pattern, returns false if this is not possible.
    fn step(
        &mut self,
        subject: &[u8],
        pattern: &[u8],
        fuel: &mut usize,
    ) -> Result<bool, PatternError> {
        let s = self.s as usize;
        let p = self.p as usize;
        match pattern[p] {
            b'(' => {
                let is_position = pattern.get(p + 1) == Some(&b')');
                let index = self.capture_count as usize;
                if index >= MAX_CAPTURES {
                    return error("too many captures");
                }
                self.captures[index] = if is_position {
                    Capture::Position(self.s)
                } else {
                    Capture::Open(self.s)
                };
                self.push(Choice::Pop)?;
                self.capture_count += 1;
                self.p += if is_position { 2 } else { 1 };
                return Ok(true);
            }
            b')' => {
                let open = self
                    .captures()
                    .iter()
                    .enumerate()
                    .rev()
                    .find_map(|(i, c)| match *c {
                        Capture::Open(start) => Some((i, start)),
                        _ => None,
                    });
                let Some((index, start)) = open else {
                    return error("invalid pattern capture");
                };
                self.push(Choice::Restore {
                    index: index as u8,
                    capture: Capture::Open(start),
                })?;
                self.captures[index] = Capture::Range(start, self.s);
                self.p += 1;
                return Ok(true);
            }
            b'$' if p + 1 == pattern.len() => {
                self.p += 1;
                return Ok(s == subject.len());
            }
            ESCAPE => match pattern.get(p + 1) {
                Some(b'b') => {
                    let (Some(&open), Some(&close)) = (pattern.get(p + 2), pattern.get(p + 3))
                    else {
                        return error("malformed pattern (missing arguments to '%b')");
                    };
                    if subject.get(s) != Some(&open) {
                        return Ok(false);
                    }
                    let mut depth = 1;
                    for (i, &c) in subject.iter().enumerate().skip(s + 1) {
                        *fuel = fuel.saturating_sub((i % 8 == 0) as usize);
                        if c == close {
                            depth -= 1;
                            if depth == 0 {
                                self.s = i as u32 + 1;
                                self.p += 4;
                                return Ok(true);
                            }
                        } else if c == open {
                            depth += 1;
                        }
                    }
                    return Ok(false);
                }
                Some(b'f') => {
                    let set = p + 2;
                    if pattern.get(set) != Some(&b'[') {
                        return error("missing '[' after '%f' in pattern");
                    }
                    let end = class_end(pattern, set)?;
                    let previous = if s == 0 { 0 } else { subject[s - 1] };
                    let next = subject.get(s).copied().unwrap_or(0);
                    if matches_set(previous, &pattern[set..end])
                        || !matches_set(next, &pattern[set..end])
                    {
                        return Ok(false);
                    }
                    self.p = end as u32;
                    return Ok(true);
                }
                Some(&c @ b'0'..=b'9') => {
                    let capture = (c as usize)
                        .checked_sub(b'1' as usize)
                        .and_then(|i| self.captures().get(i));
                    let range = match capture {
                        Some(&Capture::Range(start, end)) => start as usize..end as usize,
                        Some(&Capture::Position(_)) => s..s,
                        _ => return Err(PatternError::InvalidCapture((c - b'0') as usize)),
                    };
                    let text = &subject[range];
                    *fuel = fuel.saturating_sub(text.len() / 8);
                    if !subject[s..].starts_with(text) {
                        return Ok(false);
                    }
                    self.s += text.len() as u32;
                    self.p += 2;
                    return Ok(true);
                }
                _ => {}
            },
            _ => {}
        }

        // A single character, which may be repeated
        let end = class_end(pattern, p)?;
        let matches = |i: usize| {
            subject
                .get(i)
                .is_some_and(|&c| matches_single(c, &pattern[p..end]))
        };
        let next = end as u32 + 1;
        match pattern.get(end) {
            Some(b'?') => {
                if matches(s) {
                    self.push(Choice::Resume { s: self.s, p: next })?;
                    self.s += 1;
                }
                self.p = next;
                Ok(true)
            }
            Some(&repeat @ (b'*' | b'+')) => {
                let mut i = s;
                while matches(i) {
                    i += 1;
                }
                *fuel = fuel.saturating_sub((i - s) / 8);
                let min = s + (repeat == b'+') as usize;
                if i < min {
                    return Ok(false);
                }
                if i > min {
                    self.push(Choice::Greedy {
                        min: min as u32,
                        s: i as u32,
                        p: next,
                    })?;
                }
                self.s = i as u32;
                self.p = next;
                Ok(true)
            }
            Some(b'-') => {
                self.push(Choice::Lazy {
                    s: self.s,
                    p: self.p,
                })?;
                self.p = next;
                Ok(true)
            }
            _ => {
                if !matches(s) {
                    return Ok(false);
                }
                self.s += 1;
                self.p = end as u32;
                Ok(true)
            }
        }
    }

    /// Go back to the last point with another possibility, returns false if there is none.
    fn backtrack(&mut self, subject: &[u8], pattern: &[u8]) -> Result<bool, PatternError> {
        while let Some(choice) = self.choices.pop() {
            match choice {
                Choice::Resume { s, p } => {
                    self.s = s;
                    self.p = p;
                    return Ok(true);
                }
                Choice::Greedy { min, s, p } => {
                    let s = s - 1;
                    if s > min {
                        // There is always space for this, as it has just been removed.
                        self.choices.push(Choice::Greedy { min, s, p });
                    }
                    self.s = s;
                    self.p = p;
                    return Ok(true);
                }
                Choice::Lazy { s, p } => {
                    let end = class_end(pattern, p as usize)?;
                    if subject
                        .get(s as usize)
                        .is_some_and(|&c| matches_single(c, &pattern[p as usize..end]))
                    {
                        self.choices.push(Choice::Lazy { s: s + 1, p });
                        self.s = s + 1;
                        self.p = end as u32 + 1;
                        return Ok(true);
                    }
                }
                Choice::Restore { index, capture } => self.captures[index as usize] = capture,
                Choice::Pop => self.capture_count -= 1,
            }
        }
        Ok(false)
    }
}

/// The end of the single character class that starts at `p`.
fn class_end(pattern: &[u8], p: usize) -> Result<usize, PatternError> {
    match pattern[p] {
        ESCAPE => {
            if p + 1 >= pattern.len() {
                return error("malformed pattern (ends with '%')");
            }
            Ok(p + 2)
        }
        b'[' => {
            let mut p = p + 1;
            if pattern.get(p) == Some(&b'^') {
                p += 1;
            }
            // The first `]` is a part of the set.
            loop {
                let Some(&c) = pattern.get(p) else {
                    return error("malformed pattern (missing ']')");
                };
                p += if c == ESCAPE { 2 } else { 1 };
                if pattern.get(p) == Some(&b']') {
                    return Ok(p + 1);
                }
            }
        }
        _ => Ok(p + 1),
    }
}

fn matches_single(c: u8, class: &[u8]) -> bool {
    match class[0] {
        b'.' => true,
        ESCAPE => matches_class(c, class[1]),
        b'[' => matches_set(c, class),
        other => other == c,
    }
}

/// The set includes the brackets.
fn matches_set(c: u8, set: &[u8]) -> bool {
    let mut set = &set[1..set.len() - 1];
    let is_negated = set.first() == Some(&b'^');
    if is_negated {
        set = &set[1..];
    }
    let mut i = 0;
    let mut found = false;
    while i < set.len() && !found {
        if set[i] == ESCAPE && i + 1 < set.len() {
            found = matches_class(c, set[i + 1]);
            i += 2;
        } else if i + 2 < set.len() && set[i + 1] == b'-' {
            found = (set[i]..=set[i + 2]).contains(&c);
            i += 3;
        } else {
            found = set[i] == c;
            i += 1;
        }
    }
    found != is_negated
}

fn matches_class(c: u8, class: u8) -> bool {
    let matches = match class.to_ascii_lowercase() {
        b'a' => c.is_ascii_alphabetic(),
        b'c' => c.is_ascii_control(),
        b'd' => c.is_ascii_digit(),
        b'g' => c.is_ascii_graphic(),
        b'l' => c.is_ascii_lowercase(),
        b'p' => c.is_ascii_punctuation(),
        b's' => matches!(c, b' ' | b'\t'..=b'\r'),
        b'u' => c.is_ascii_uppercase(),
        b'w' => c.is_ascii_alphanumeric(),
        b'x' => c.is_ascii_hexdigit(),
        // Deprecated, patterns can contain zeros
        b'z' => c == 0,
        _ => return class == c,
    };
    matches != class.is_ascii_uppercase()
}

/// Whether the pattern only matches itself, so that a simple search is enough.
pub fn is_plain(pattern: &[u8]) -> bool {
    !pattern.iter().any(|c| SPECIALS.contains(c))
}
