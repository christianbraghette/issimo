//! `string.find`, `string.match`, `string.gmatch`, and `string.gsub`.

use core::{cell::Cell, mem, pin::Pin};

use allocator_api2::vec;
use issimo_gc::{
    allocator_api::{try_reserve, MetricsAlloc},
    metrics::MemoryError,
    Collect, Gc,
};

use crate::{
    error::ErrorMessage,
    meta_ops::{self, MetaResult},
    thread::string_error,
    BoxSequence, Callback, CallbackReturn, Context, Error, Execution, FromValue, Function, Integer,
    Sequence, SequencePoll, Stack, String, Table, TypeError, Value,
};

use super::pattern::{is_plain, Capture, Matcher, PatternError, Step};

/// The number of steps between checking the fuel.
const STEPS: usize = 128;
/// Every step is about as expensive as an instruction of the VM.
const FUEL_PER_STEPS: i32 = STEPS as i32 / 2;

pub(super) fn load_search<'gc>(ctx: Context<'gc>, string: Table<'gc>) {
    string.set_field(
        ctx,
        "find",
        Callback::from_fn(&ctx, |ctx, exec, stack| {
            start_search(ctx, exec, stack, true)
        }),
    );
    string.set_field(
        ctx,
        "match",
        Callback::from_fn(&ctx, |ctx, exec, stack| {
            start_search(ctx, exec, stack, false)
        }),
    );
    string.set_field(ctx, "gmatch", Callback::from_fn(&ctx, gmatch));
    string.set_field(ctx, "gsub", Callback::from_fn(&ctx, gsub));
}

enum SearchError {
    Pattern(ErrorMessage),
    OutOfMemory,
    InvalidCapture(usize),
    InvalidReplacement(usize),
}

impl From<PatternError> for SearchError {
    fn from(err: PatternError) -> Self {
        match err {
            PatternError::Message(err) => Self::Pattern(err),
            PatternError::InvalidCapture(index) => Self::InvalidCapture(index),
            PatternError::OutOfMemory => Self::OutOfMemory,
        }
    }
}

impl From<MemoryError> for SearchError {
    fn from(_: MemoryError) -> Self {
        Self::OutOfMemory
    }
}

fn position_error<'gc>(
    ctx: Context<'gc>,
    exec: &Execution<'gc, '_>,
    err: Error<'gc>,
) -> Error<'gc> {
    match err {
        Error::Lua(err) => exec.error_with_position(ctx, err.0, 1),
        err => err,
    }
}

/// Try again after collecting garbage if there was not enough memory. Nothing that has been done before may
/// be lost.
fn retry_or_fail<'gc>(
    ctx: Context<'gc>,
    exec: &mut Execution<'gc, '_>,
    err: SearchError,
) -> Result<SequencePoll<'gc>, Error<'gc>> {
    match err {
        SearchError::Pattern(err) => Err(err.into()),
        SearchError::InvalidCapture(i) => Err(position_error(
            ctx,
            exec,
            string_error(ctx, format_args!("invalid capture index %{i}")),
        )),
        SearchError::InvalidReplacement(i) => Err(position_error(
            ctx,
            exec,
            string_error(
                ctx,
                format_args!("invalid capture index %{i} in replacement string"),
            ),
        )),
        SearchError::OutOfMemory => {
            if ctx.should_retry_allocation() {
                exec.fuel().interrupt();
                Ok(SequencePoll::Pending)
            } else {
                Err(ctx.memory_error())
            }
        }
    }
}

/// Convert the index of a character from Lua, negative ones are relative to the end.
fn start_index(index: Integer, len: usize) -> usize {
    if index > 0 {
        index as usize - 1
    } else if index == 0 {
        0
    } else {
        len.saturating_sub(index.unsigned_abs() as usize)
    }
}

fn substring<'gc>(
    ctx: Context<'gc>,
    subject: String<'gc>,
    start: u32,
    end: u32,
) -> Result<Value<'gc>, MemoryError> {
    let text = &subject.as_bytes()[start as usize..end as usize];
    if text.len() == subject.as_bytes().len() {
        return Ok(subject.into());
    }
    Ok(ctx
        .try_build_string(text.len(), |b| b.copy_from_slice(text))?
        .into())
}

/// Searches for the next match in a string.
#[derive(Collect)]
#[collect(no_drop)]
struct Finder<'gc> {
    subject: String<'gc>,
    pattern: String<'gc>,
    matcher: Matcher<'gc>,
    /// The start of the current attempt.
    position: usize,
    /// Matches which end here are ignored.
    last_end: Option<u32>,
    is_started: bool,
    /// In `gmatch`, a `^` at the start of the pattern has no special meaning.
    can_be_anchored: bool,
    /// Start and end
    found: Option<(u32, u32)>,
}

impl<'gc> Finder<'gc> {
    fn new(
        ctx: Context<'gc>,
        subject: String<'gc>,
        pattern: String<'gc>,
        position: usize,
        last_end: Option<u32>,
    ) -> Self {
        Self {
            subject,
            pattern,
            matcher: Matcher::new(&ctx),
            position,
            last_end,
            is_started: false,
            can_be_anchored: true,
            found: None,
        }
    }

    fn is_anchored(&self) -> bool {
        self.can_be_anchored && self.pattern.as_bytes().first() == Some(&b'^')
    }

    /// Check for a match at the current position. Returns `None` if there is no more fuel.
    fn match_here(&mut self, exec: &mut Execution<'gc, '_>) -> Result<Option<bool>, SearchError> {
        let pattern = self.pattern.as_bytes();
        let pattern = &pattern[self.is_anchored() as usize..];
        if !self.is_started {
            self.matcher.start(self.position, 0);
            self.is_started = true;
        }
        loop {
            let mut steps = STEPS;
            let step = self
                .matcher
                .run(self.subject.as_bytes(), pattern, &mut steps)?;
            // Short searches only use a part of it
            exec.fuel()
                .consume(FUEL_PER_STEPS * (STEPS - steps) as i32 / STEPS as i32);
            match step {
                Step::Pending => {
                    if !exec.fuel().should_continue() {
                        return Ok(None);
                    }
                }
                Step::Failed => {
                    self.is_started = false;
                    return Ok(Some(false));
                }
                Step::Matched(end) => {
                    self.is_started = false;
                    let is_match = Some(end) != self.last_end;
                    if is_match {
                        self.found = Some((self.position as u32, end));
                    }
                    return Ok(Some(is_match));
                }
            }
        }
    }

    /// Find the next match at or after the current position. Returns `None` if there is no more fuel.
    fn search(&mut self, exec: &mut Execution<'gc, '_>) -> Result<Option<bool>, SearchError> {
        while self.position <= self.subject.as_bytes().len() {
            match self.match_here(exec)? {
                None => return Ok(None),
                Some(true) => return Ok(Some(true)),
                Some(false) if self.is_anchored() => break,
                Some(false) => self.position += 1,
            }
            exec.fuel().consume(1);
            if !exec.fuel().should_continue() {
                return Ok(None);
            }
        }
        Ok(Some(false))
    }

    /// The value of a capture, index 0 is the whole match if there are no captures.
    fn capture(&self, ctx: Context<'gc>, index: usize) -> Result<Value<'gc>, SearchError> {
        match self.matcher.captures().get(index) {
            Some(&Capture::Range(start, end)) => Ok(substring(ctx, self.subject, start, end)?),
            Some(&Capture::Position(position)) => Ok(Value::Integer(position as Integer + 1)),
            Some(Capture::Open(_)) => Err(SearchError::Pattern(ErrorMessage("unfinished capture"))),
            None if index == 0 => {
                let (start, end) = self.found.unwrap_or_default();
                Ok(substring(ctx, self.subject, start, end)?)
            }
            None => Err(SearchError::InvalidCapture(index + 1)),
        }
    }

    /// Push all captures, and the whole match if there are none unless `only_captures` is set.
    fn push_captures(
        &self,
        ctx: Context<'gc>,
        stack: &mut Stack<'gc, '_>,
        only_captures: bool,
    ) -> Result<(), SearchError> {
        let count = self.matcher.captures().len();
        let count = if only_captures { count } else { count.max(1) };
        stack.try_reserve(count)?;
        for i in 0..count {
            stack.push_back(self.capture(ctx, i)?);
        }
        Ok(())
    }
}

/// Used by everything except for `gsub`.
#[derive(Collect)]
#[collect(no_drop)]
struct Search<'gc> {
    finder: Finder<'gc>,
    /// Return the positions before the captures.
    is_find: bool,
    iterator: Option<Gc<'gc, MatchIterator<'gc>>>,
}

impl<'gc> Sequence<'gc> for Search<'gc> {
    fn message_handler(self: Pin<&mut Self>) -> crate::MessageHandler<'gc> {
        crate::MessageHandler::Propagate
    }

    fn poll(
        mut self: Pin<&mut Self>,
        ctx: Context<'gc>,
        mut exec: Execution<'gc, '_>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        stack.clear();
        if self.finder.found.is_none() {
            match self.finder.search(&mut exec) {
                Ok(None) => return Ok(SequencePoll::Pending),
                Ok(Some(true)) => {}
                Ok(Some(false)) => {
                    if let Some(iterator) = self.iterator {
                        // Never continue after the last match
                        iterator.position.set(None);
                    }
                    stack.push_back(Value::Nil);
                    return Ok(SequencePoll::Return);
                }
                Err(err) => return retry_or_fail(ctx, &mut exec, err),
            }
        }

        let (start, end) = self.finder.found.unwrap_or_default();
        if self.is_find {
            stack.push_back(Value::Integer(start as Integer + 1));
            stack.push_back(Value::Integer(end as Integer));
        }
        if let Err(err) = self.finder.push_captures(ctx, &mut stack, self.is_find) {
            return retry_or_fail(ctx, &mut exec, err);
        }
        if let Some(iterator) = self.iterator {
            iterator.position.set(Some((end, end)));
        }
        Ok(SequencePoll::Return)
    }
}

/// Avoid allocating memory for a sequence if there is already a result.
fn run<'gc>(
    ctx: Context<'gc>,
    exec: Execution<'gc, '_>,
    stack: Stack<'gc, '_>,
    mut search: Search<'gc>,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    Ok(match Pin::new(&mut search).poll(ctx, exec, stack)? {
        SequencePoll::Return => CallbackReturn::Return,
        _ => CallbackReturn::Sequence(BoxSequence::new(&ctx, search)),
    })
}

fn start_search<'gc>(
    ctx: Context<'gc>,
    mut exec: Execution<'gc, '_>,
    mut stack: Stack<'gc, '_>,
    is_find: bool,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    let (subject, pattern, init, plain): (String, String, Option<Integer>, Value) =
        stack.consume(ctx)?;
    let bytes = subject.as_bytes();
    let position = start_index(init.unwrap_or(1), bytes.len());
    if position > bytes.len() {
        stack.replace(ctx, Value::Nil);
        return Ok(CallbackReturn::Return);
    }

    if is_find && (plain.to_bool() || is_plain(pattern.as_bytes())) {
        let pattern = pattern.as_bytes();
        let found = find_plain(&bytes[position..], pattern);
        let searched = found.unwrap_or(bytes.len() - position);
        exec.fuel()
            .consume(i32::try_from(searched / 16).unwrap_or(i32::MAX));
        match found {
            Some(i) => {
                let start = position + i;
                stack.replace(
                    ctx,
                    (start as Integer + 1, (start + pattern.len()) as Integer),
                );
            }
            None => stack.replace(ctx, Value::Nil),
        }
        return Ok(CallbackReturn::Return);
    }

    let search = Search {
        finder: Finder::new(ctx, subject, pattern, position, None),
        is_find,
        iterator: None,
    };
    run(ctx, exec, stack, search)
}

fn find_plain(subject: &[u8], pattern: &[u8]) -> Option<usize> {
    let Some((&first, rest)) = pattern.split_first() else {
        return Some(0);
    };
    let mut start = 0;
    while subject.len() - start >= pattern.len() {
        let end = subject.len() - rest.len();
        start += subject[start..end].iter().position(|&c| c == first)?;
        if subject[start + 1..].starts_with(rest) {
            return Some(start);
        }
        start += 1;
    }
    None
}

#[derive(Collect)]
#[collect(no_drop)]
struct MatchIterator<'gc> {
    subject: String<'gc>,
    pattern: String<'gc>,
    /// The next position and the end of the last match, or `None` after the last match.
    #[collect(require_static)]
    position: Cell<Option<(u32, u32)>>,
}

fn gmatch<'gc>(
    ctx: Context<'gc>,
    _exec: Execution<'gc, '_>,
    mut stack: Stack<'gc, '_>,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    let (subject, pattern, init): (String, String, Option<Integer>) = stack.consume(ctx)?;
    let position = start_index(init.unwrap_or(1), subject.as_bytes().len());
    let iterator = Gc::new(
        &ctx,
        MatchIterator {
            subject,
            pattern,
            position: Cell::new((position <= subject.as_bytes().len()).then_some((
                position as u32,
                // This is not a possible end
                u32::MAX,
            ))),
        },
    );
    let next = Callback::from_fn_with(&ctx, iterator, |&iterator, ctx, exec, mut stack| {
        let Some((position, last_end)) = iterator.position.get() else {
            stack.replace(ctx, Value::Nil);
            return Ok(CallbackReturn::Return);
        };
        let mut finder = Finder::new(
            ctx,
            iterator.subject,
            iterator.pattern,
            position as usize,
            Some(last_end),
        );
        finder.can_be_anchored = false;
        let search = Search {
            finder,
            is_find: false,
            iterator: Some(iterator),
        };
        run(ctx, exec, stack, search)
    });
    stack.replace(ctx, next);
    Ok(CallbackReturn::Return)
}

#[derive(Copy, Clone, Collect)]
#[collect(no_drop)]
enum Replacement<'gc> {
    String(String<'gc>),
    Table(Table<'gc>),
    Function(Function<'gc>),
}

#[derive(Copy, Clone, Eq, PartialEq, Collect)]
#[collect(require_static)]
enum Phase {
    Search,
    /// There is a match that has to be replaced.
    Replace,
    /// The replacement value is on the stack.
    Value,
    Finish,
}

#[derive(Collect)]
#[collect(no_drop)]
struct Substitute<'gc> {
    finder: Finder<'gc>,
    replacement: Replacement<'gc>,
    max_count: usize,
    count: usize,
    phase: Phase,
    is_changed: bool,
    output: vec::Vec<u8, MetricsAlloc<'gc>>,
    /// The part of the subject before this is already in the output.
    copied: usize,
}

fn gsub<'gc>(
    ctx: Context<'gc>,
    _exec: Execution<'gc, '_>,
    mut stack: Stack<'gc, '_>,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    let subject = argument::<String>(ctx, &stack, 0)?;
    let pattern = argument::<String>(ctx, &stack, 1)?;
    let replacement = match stack.get(2) {
        Value::Table(table) => Replacement::Table(table),
        Value::Function(function) => Replacement::Function(function),
        value => match value.into_string(ctx) {
            Some(string) => Replacement::String(string),
            None => {
                let found = if stack.len() > 2 {
                    value.type_name()
                } else {
                    "no value"
                };
                return Err(TypeError::new("string/function/table", found)
                    .with_argument(3)
                    .into());
            }
        },
    };
    let max_count = argument::<Option<Integer>>(ctx, &stack, 3)?;
    stack.clear();
    Ok(CallbackReturn::Sequence(BoxSequence::new(
        &ctx,
        Substitute {
            finder: Finder::new(ctx, subject, pattern, 0, None),
            replacement,
            max_count: match max_count {
                Some(n) => usize::try_from(n).unwrap_or(0),
                None => usize::MAX,
            },
            count: 0,
            phase: Phase::Search,
            is_changed: false,
            output: vec::Vec::new_in(MetricsAlloc::new(&ctx)),
            copied: 0,
        },
    )))
}

fn argument<'gc, T: FromValue<'gc>>(
    ctx: Context<'gc>,
    stack: &Stack<'gc, '_>,
    index: usize,
) -> Result<T, TypeError> {
    T::from_value(ctx, stack.get(index)).map_err(|mut err| {
        if index >= stack.len() {
            err.found = "no value";
        }
        err.with_argument(index as u8 + 1)
    })
}

impl<'gc> Substitute<'gc> {
    /// Add bytes to the output, or nothing if there is not enough memory.
    fn write(&mut self, bytes: &[u8]) -> Result<(), SearchError> {
        try_reserve(&mut self.output, bytes.len())?;
        self.output.extend_from_slice(bytes);
        Ok(())
    }

    /// Copy everything before the current match.
    fn copy_until(&mut self, end: usize) -> Result<(), SearchError> {
        let subject = self.finder.subject;
        self.write(&subject.as_bytes()[self.copied..end])?;
        self.copied = end;
        Ok(())
    }

    /// Replace `%0` to `%9` with captures.
    fn write_template(&mut self, template: &[u8]) -> Result<(), SearchError> {
        const INVALID: SearchError =
            SearchError::Pattern(ErrorMessage("invalid use of '%' in replacement string"));
        let subject = self.finder.subject;
        let (start, end) = self.finder.found.unwrap_or_default();
        let mut rest = template;
        while let Some(i) = rest.iter().position(|&c| c == b'%') {
            self.write(&rest[..i])?;
            match rest.get(i + 1) {
                Some(b'%') => self.write(b"%")?,
                Some(b'0') => self.write(&subject.as_bytes()[start as usize..end as usize])?,
                Some(&c @ b'1'..=b'9') => {
                    let index = (c - b'1') as usize;
                    match self.finder.matcher.captures().get(index) {
                        Some(&Capture::Range(start, end)) => {
                            self.write(&subject.as_bytes()[start as usize..end as usize])?;
                        }
                        Some(&Capture::Position(position)) => {
                            self.write(alloc::format!("{}", position + 1).as_bytes())?;
                        }
                        Some(Capture::Open(_)) => {
                            return Err(SearchError::Pattern(ErrorMessage("unfinished capture")))
                        }
                        None if index == 0 => {
                            self.write(&subject.as_bytes()[start as usize..end as usize])?;
                        }
                        None => return Err(SearchError::InvalidReplacement(index + 1)),
                    }
                }
                _ => return Err(INVALID),
            }
            rest = &rest[i + 2..];
        }
        self.write(rest)
    }

    /// Continue after the current match.
    fn finish_match(&mut self) {
        let (_, end) = self.finder.found.take().unwrap_or_default();
        self.copied = end as usize;
        self.finder.position = end as usize;
        self.finder.last_end = Some(end);
        self.phase = if self.finder.is_anchored() {
            Phase::Finish
        } else {
            Phase::Search
        };
    }

    fn step(
        &mut self,
        ctx: Context<'gc>,
        exec: &mut Execution<'gc, '_>,
        stack: &mut Stack<'gc, '_>,
    ) -> Result<Option<SequencePoll<'gc>>, StepError<'gc>> {
        match self.phase {
            Phase::Search => {
                if self.count >= self.max_count {
                    self.phase = Phase::Finish;
                    return Ok(None);
                }
                match self.finder.search(exec)? {
                    None => return Ok(Some(SequencePoll::Pending)),
                    Some(true) => {
                        self.count += 1;
                        self.phase = Phase::Replace;
                    }
                    Some(false) => self.phase = Phase::Finish,
                }
            }
            Phase::Replace => {
                let (start, _) = self.finder.found.unwrap_or_default();
                self.copy_until(start as usize)?;
                match self.replacement {
                    Replacement::String(template) => {
                        let len = self.output.len();
                        if let Err(err) = self.write_template(template.as_bytes()) {
                            self.output.truncate(len);
                            return Err(err.into());
                        }
                        self.is_changed = true;
                        self.finish_match();
                    }
                    Replacement::Table(table) => {
                        let key = self.finder.capture(ctx, 0)?;
                        stack.clear();
                        self.phase = Phase::Value;
                        match meta_ops::index(ctx, table.into(), key).map_err(Error::from)? {
                            MetaResult::Value(value) => stack.push_back(value),
                            MetaResult::Call(call) => {
                                stack.extend(call.args);
                                return Ok(Some(SequencePoll::Call {
                                    function: call.function,
                                    bottom: 0,
                                }));
                            }
                        }
                    }
                    Replacement::Function(function) => {
                        stack.clear();
                        self.finder.push_captures(ctx, stack, false)?;
                        self.phase = Phase::Value;
                        return Ok(Some(SequencePoll::Call {
                            function,
                            bottom: 0,
                        }));
                    }
                }
            }
            Phase::Value => {
                let value = stack.get(0);
                if value.to_bool() {
                    let Some(string) = value.into_string(ctx) else {
                        return Err(StepError::Error(string_error(
                            ctx,
                            format_args!("invalid replacement value (a {})", value.type_name()),
                        )));
                    };
                    self.write(string.as_bytes())?;
                    self.is_changed = true;
                } else {
                    let (_, end) = self.finder.found.unwrap_or_default();
                    self.copy_until(end as usize)?;
                }
                stack.clear();
                self.finish_match();
            }
            Phase::Finish => {
                let subject = self.finder.subject;
                let result = if self.is_changed {
                    let rest = &subject.as_bytes()[self.copied..];
                    let len = self.output.len();
                    ctx.try_build_string(len + rest.len(), |buffer| {
                        buffer[..len].copy_from_slice(&self.output);
                        buffer[len..].copy_from_slice(rest);
                    })
                    .map_err(SearchError::from)?
                } else {
                    subject
                };
                // The memory is not needed anymore
                drop(mem::replace(
                    &mut self.output,
                    vec::Vec::new_in(MetricsAlloc::new(&ctx)),
                ));
                stack.replace(ctx, (result, self.count as Integer));
                return Ok(Some(SequencePoll::Return));
            }
        }
        Ok(None)
    }
}

enum StepError<'gc> {
    Search(SearchError),
    Error(Error<'gc>),
}

impl<'gc> From<SearchError> for StepError<'gc> {
    fn from(err: SearchError) -> Self {
        Self::Search(err)
    }
}

impl<'gc> From<Error<'gc>> for StepError<'gc> {
    fn from(err: Error<'gc>) -> Self {
        Self::Error(err)
    }
}

impl<'gc> Sequence<'gc> for Substitute<'gc> {
    fn message_handler(self: Pin<&mut Self>) -> crate::MessageHandler<'gc> {
        crate::MessageHandler::Propagate
    }

    fn poll(
        mut self: Pin<&mut Self>,
        ctx: Context<'gc>,
        mut exec: Execution<'gc, '_>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        loop {
            match self.step(ctx, &mut exec, &mut stack) {
                Ok(Some(poll)) => return Ok(poll),
                Ok(None) => {}
                Err(StepError::Search(err)) => return retry_or_fail(ctx, &mut exec, err),
                Err(StepError::Error(err)) => return Err(position_error(ctx, &exec, err)),
            }
            exec.fuel().consume(2);
            if !exec.fuel().should_continue() {
                return Ok(SequencePoll::Pending);
            }
        }
    }
}
