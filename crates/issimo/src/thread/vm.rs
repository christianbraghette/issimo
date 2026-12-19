use crate::{
    meta_ops::{self, ConcatMetaResult, MetaResult},
    num::{
        ceil, floor, integer_floor_div, integer_modulo, number_modulo, number_to_integer, Unsigned,
    },
    opcode::{operation, tag, OpCode, Operands, Operation, RCIndex},
    table::{NextValue, RawTable},
    thread::thread::{AfterCall, MetaReturn},
    types::{RegisterIndex, UpValueDescriptor, VarCount},
    Closure, Context, Function, Integer, Number, Table, Value,
};
use alloc::borrow::ToOwned;

use super::{thread::LuaFrame, VMError};

// Runs the VM for the given number of instructions or until the current LuaFrame may have been
// changed.
//
// Returns the number of instructions that were run.
pub(super) fn run_vm<'gc>(
    ctx: Context<'gc>,
    mut lua_frame: LuaFrame<'gc, '_>,
    max_instructions: u32,
) -> Result<u32, VMError> {
    let mut remaining = max_instructions;
    // Every iteration runs a part of a single frame. Calling and returning to Lua functions continues here,
    // everything else has to be done by the `Executor`.
    'frame: while remaining > 0 {
        let Some((current_function, mut registers)) = lua_frame.enter() else {
            break;
        };
        let current_prototype = current_function.prototype();
        let current_upvalues = current_function.upvalues();
        let opcodes: &[OpCode] = &current_prototype.opcodes;
        let constants: &[Value] = &current_prototype.constants;

        // The frame only has the current value when it is accessed with `frame!`, or after an error.
        let mut pc = *registers.pc;

        // All methods of the frame must be called with this, except for `registers`. They can use and change
        // the program counter, so it is not valid anymore if they call or return from a function.
        macro_rules! frame {
            () => {{
                *registers.pc = pc;
                &mut lua_frame
            }};
        }

        // Use this instead of `?` for everything that is not called with `frame!`. The program counter is
        // required for the position of the error, and to execute an instruction again.
        macro_rules! check {
            ($result:expr) => {
                match $result {
                    Ok(value) => value,
                    Err(err) => {
                        *registers.pc = pc;
                        return Err(err.into());
                    }
                }
            };
        }

        macro_rules! next_frame {
            () => {{
                remaining -= 1;
                continue 'frame;
            }};
        }

        // The register or constant that is used as an operand.
        macro_rules! rc {
            ($index:expr) => {
                match $index {
                    RCIndex::Register(r) => registers.stack_frame[r.0 as usize],
                    RCIndex::Constant(c) => constants[c.0 as usize],
                }
            };
        }

        // Write the result of an operation to a register, or call the metamethod that returns it.
        macro_rules! finish {
            ($dest:expr, $result:expr) => {
                match $result {
                    MetaResult::Value(v) => registers.stack_frame[$dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        frame!().call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register($dest),
                        )?;
                        next_frame!();
                    }
                }
            };
        }

        // Arithmetic operations, with a fast path for operands that don't need any conversion.
        macro_rules! arithmetic {
            (
            $dest:expr, $left:expr, $right:expr, $slow:path,
            $integer_op:expr, $number_op:expr
        ) => {{
                let (left, right) = (rc!($left), rc!($right));
                let integer_op: fn(Integer, Integer) -> Option<Integer> = $integer_op;
                let number_op: fn(Number, Number) -> Number = $number_op;
                let result = match (left, right) {
                    (Value::Integer(a), Value::Integer(b)) => integer_op(a, b).map(Value::Integer),
                    (Value::Number(a), Value::Number(b)) => Some(Value::Number(number_op(a, b))),
                    (Value::Number(a), Value::Integer(b)) => {
                        Some(Value::Number(number_op(a, b as Number)))
                    }
                    (Value::Integer(a), Value::Number(b)) => {
                        Some(Value::Number(number_op(a as Number, b)))
                    }
                    _ => None,
                };
                match result {
                    Some(value) => registers.stack_frame[$dest.0 as usize] = value,
                    None => finish!($dest, check!($slow(ctx, left, right))),
                }
            }};
        }

        // Bitwise operations, with a fast path for integers.
        macro_rules! bitwise {
            ($dest:expr, $left:expr, $right:expr, $slow:path, $op:tt) => {{
                let (left, right) = (rc!($left), rc!($right));
                if let (Value::Integer(a), Value::Integer(b)) = (left, right) {
                    registers.stack_frame[$dest.0 as usize] = Value::Integer(a $op b);
                } else {
                    finish!($dest, check!($slow(ctx, left, right)));
                }
            }};
        }

        // The end of a test. Nearly always there is a jump after it, which is then executed immediately.
        macro_rules! skip_or_jump {
            ($skip:expr) => {
                if $skip {
                    pc += 1;
                } else if let Some(offset) = opcodes[pc].simple_jump() {
                    pc = add_offset(pc + 1, offset);
                }
            };
        }

        macro_rules! compare {
            ($skip_if:expr, $left:expr, $right:expr, $slow:path, $op:tt) => {{
                let (left, right) = (rc!($left), rc!($right));
                let result = match (left, right) {
                    (Value::Integer(a), Value::Integer(b)) => a $op b,
                    (Value::Number(a), Value::Number(b)) => a $op b,
                    _ => match check!($slow(ctx, left, right)) {
                        MetaResult::Value(v) => v.to_bool(),
                        MetaResult::Call(call) => {
                            frame!().call_meta_function(
                                ctx,
                                call.function,
                                &call.args,
                                MetaReturn::SkipIf($skip_if),
                            )?;
                            next_frame!();
                        }
                    },
                };
                skip_or_jump!(result == $skip_if);
            }};
        }

        loop {
            let op = opcodes[pc];
            pc += 1;

            match op.tag() {
                tag!(Move) => {
                    let Operation::Move { dest, source } = operation!(Move, op) else {
                        unreachable!()
                    };
                    registers.stack_frame[dest.0 as usize] =
                        registers.stack_frame[source.0 as usize];
                }

                tag!(LoadConstant) => {
                    let Operation::LoadConstant { dest, constant } = operation!(LoadConstant, op)
                    else {
                        unreachable!()
                    };
                    registers.stack_frame[dest.0 as usize] = constants[constant.0 as usize];
                }

                tag!(LoadBool) => {
                    let Operation::LoadBool {
                        dest,
                        value,
                        skip_next,
                    } = operation!(LoadBool, op)
                    else {
                        unreachable!()
                    };
                    registers.stack_frame[dest.0 as usize] = Value::Boolean(value);
                    if skip_next {
                        pc += 1;
                    }
                }

                tag!(LoadNil) => {
                    let Operation::LoadNil { dest, count } = operation!(LoadNil, op) else {
                        unreachable!()
                    };
                    let dest = dest.0 as usize;
                    registers.stack_frame[dest..dest + count as usize].fill(Value::Nil);
                }

                tag!(NewTable) => {
                    let Operation::NewTable {
                        dest,
                        array_size,
                        map_size,
                    } = operation!(NewTable, op)
                    else {
                        unreachable!()
                    };
                    check!(ctx.ensure_headroom());
                    let table = Table::from_parts(
                        &ctx,
                        check!(RawTable::with_capacity(
                            &ctx,
                            array_size as usize,
                            map_size as usize
                        )),
                        None,
                    );
                    registers.stack_frame[dest.0 as usize] = Value::Table(table);
                }

                tag!(GetTable, register) => {
                    let Operands { a, b, c } = op.operands();
                    let table = registers.stack_frame[b as usize];
                    let key = registers.stack_frame[c as usize];
                    if let Some(value) = get_present(table, key) {
                        registers.stack_frame[a as usize] = value;
                    } else {
                        finish!(RegisterIndex(a), check!(meta_ops::index(ctx, table, key)));
                    }
                }

                tag!(GetTable, constant) => {
                    let Operands { a, b, c } = op.operands();
                    let table = registers.stack_frame[b as usize];
                    let key = constants[c as usize];
                    if let Some(value) = get_present_constant(table, key) {
                        registers.stack_frame[a as usize] = value;
                    } else {
                        finish!(RegisterIndex(a), check!(meta_ops::index(ctx, table, key)));
                    }
                }

                tag!(SetTable, register) => {
                    let Operation::SetTable { table, key, value } = operation!(SetTable, op) else {
                        unreachable!()
                    };
                    let table = registers.stack_frame[table.0 as usize];
                    let key = rc!(key);
                    let value = rc!(value);
                    if replace_present(ctx, table, key, value) {
                        // This is the most common case.
                    } else if let Some(call) = check!(meta_ops::new_index(ctx, table, key, value)) {
                        frame!().call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::None,
                        )?;
                        next_frame!();
                    }
                }

                tag!(SetTable, constant) => {
                    let Operation::SetTable { table, key, value } = operation!(SetTable, op) else {
                        unreachable!()
                    };
                    let table = registers.stack_frame[table.0 as usize];
                    let key = rc!(key);
                    let value = rc!(value);
                    if replace_present_constant(ctx, table, key, value) {
                        // This is the most common case.
                    } else if let Some(call) = check!(meta_ops::new_index(ctx, table, key, value)) {
                        frame!().call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::None,
                        )?;
                        next_frame!();
                    }
                }

                tag!(GetUpTable) => {
                    let Operation::GetUpTable { dest, table, key } = operation!(GetUpTable, op)
                    else {
                        unreachable!()
                    };
                    let table = registers.get_upvalue(&ctx, current_upvalues[table.0 as usize]);
                    let key = rc!(key);
                    if let Some(value) = get_present_constant(table, key) {
                        registers.stack_frame[dest.0 as usize] = value;
                    } else {
                        finish!(dest, check!(meta_ops::index(ctx, table, key)));
                    }
                }

                tag!(SetUpTable) => {
                    let Operation::SetUpTable { table, key, value } = operation!(SetUpTable, op)
                    else {
                        unreachable!()
                    };
                    let table = registers.get_upvalue(&ctx, current_upvalues[table.0 as usize]);
                    let key = rc!(key);
                    let value = rc!(value);
                    if replace_present_constant(ctx, table, key, value) {
                        // This is the most common case.
                    } else if let Some(call) = check!(meta_ops::new_index(ctx, table, key, value)) {
                        frame!().call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::None,
                        )?;
                        next_frame!();
                    }
                }

                tag!(SetList) => {
                    let Operation::SetList { base, count } = operation!(SetList, op) else {
                        unreachable!()
                    };
                    frame!().set_table_list(&ctx, base, count)?;
                    registers = lua_frame.registers();
                }

                tag!(Call) => {
                    let Operation::Call {
                        func,
                        args,
                        returns,
                    } = operation!(Call, op)
                    else {
                        unreachable!()
                    };
                    match frame!().call_function(ctx, func, args, returns)? {
                        AfterCall::Continue => next_frame!(),
                        AfterCall::Stop => {
                            remaining -= 1;
                            break 'frame;
                        }
                    }
                }

                tag!(TailCall) => {
                    let Operation::TailCall { func, args } = operation!(TailCall, op) else {
                        unreachable!()
                    };
                    frame!().tail_call_function(ctx, func, args)?;
                    next_frame!();
                }

                tag!(Return) => {
                    let Operation::Return { start, count } = operation!(Return, op) else {
                        unreachable!()
                    };
                    if frame!().close_variable(ctx, RegisterIndex(0))? {
                        next_frame!();
                    }
                    lua_frame.return_upper(&ctx, start, count)?;
                    next_frame!();
                }

                tag!(VarArgs) => {
                    let Operation::VarArgs { dest, count } = operation!(VarArgs, op) else {
                        unreachable!()
                    };
                    frame!().varargs(dest, count)?;
                    registers = lua_frame.registers();
                }

                tag!(Jump) => {
                    let Operation::Jump {
                        offset,
                        close_upvalues,
                    } = operation!(Jump, op)
                    else {
                        unreachable!()
                    };
                    if let Some(r) = close_upvalues.to_u8() {
                        if frame!().close_variable(ctx, RegisterIndex(r))? {
                            next_frame!();
                        }
                        registers = lua_frame.registers();
                        registers.close_upvalues(&ctx, RegisterIndex(r));
                    }
                    pc = add_offset(pc, offset);
                }

                tag!(MarkClose) => {
                    let Operation::MarkClose { value, name } = operation!(MarkClose, op) else {
                        unreachable!()
                    };
                    frame!().mark_to_close(ctx, value, name)?;
                    registers = lua_frame.registers();
                }

                tag!(Test) => {
                    let Operation::Test { value, is_true } = operation!(Test, op) else {
                        unreachable!()
                    };
                    let value = registers.stack_frame[value.0 as usize];
                    skip_or_jump!(value.to_bool() == is_true);
                }

                tag!(TestSet) => {
                    let Operation::TestSet {
                        dest,
                        value,
                        is_true,
                    } = operation!(TestSet, op)
                    else {
                        unreachable!()
                    };
                    let value = registers.stack_frame[value.0 as usize];
                    if value.to_bool() == is_true {
                        pc += 1;
                    } else {
                        registers.stack_frame[dest.0 as usize] = value;
                    }
                }

                tag!(Closure) => {
                    let Operation::Closure { proto, dest } = operation!(Closure, op) else {
                        unreachable!()
                    };
                    let proto = current_prototype.prototypes[proto.0 as usize];
                    if proto.upvalues.contains(&UpValueDescriptor::Environment) {
                        check!(Err(VMError::BadEnvUpValue));
                    }
                    check!(ctx.ensure_headroom());
                    let closure = Closure::from_parts(
                        &ctx,
                        proto,
                        proto.upvalues.iter().map(|&desc| match desc {
                            UpValueDescriptor::Environment => unreachable!(),
                            UpValueDescriptor::ParentLocal(reg) => {
                                registers.open_upvalue(&ctx, reg)
                            }
                            UpValueDescriptor::Outer(uvindex) => {
                                current_upvalues[uvindex.0 as usize]
                            }
                        }),
                    );
                    registers.stack_frame[dest.0 as usize] =
                        Value::Function(Function::Closure(closure));
                }

                tag!(NumericForPrep) => {
                    let Operation::NumericForPrep { base, jump } = operation!(NumericForPrep, op)
                    else {
                        unreachable!()
                    };
                    let base = base.0 as usize;
                    if !check!(prepare_numeric_for(
                        &mut registers.stack_frame[base..base + 4]
                    )) {
                        pc = add_offset(pc, jump);
                    }
                }

                tag!(NumericForLoop) => {
                    let Operation::NumericForLoop { base, jump } = operation!(NumericForLoop, op)
                    else {
                        unreachable!()
                    };
                    let base = base.0 as usize;
                    let values: [Value; 4] =
                        registers.stack_frame[base..base + 4].try_into().unwrap();
                    match values {
                        [Value::Integer(index), Value::Integer(count), Value::Integer(step), _] => {
                            // The number of iterations does not have a sign.
                            if count != 0 {
                                let index = Value::Integer(index.wrapping_add(step));
                                registers.stack_frame[base] = index;
                                registers.stack_frame[base + 1] =
                                    Value::Integer(count.wrapping_sub(1));
                                registers.stack_frame[base + 3] = index;
                                pc = add_offset(pc, jump);
                            }
                        }
                        [Value::Number(index), Value::Number(limit), Value::Number(step), _] => {
                            let index = index + step;
                            let has_next = if step > 0.0 {
                                index <= limit
                            } else {
                                limit <= index
                            };
                            if has_next {
                                registers.stack_frame[base] = Value::Number(index);
                                registers.stack_frame[base + 3] = Value::Number(index);
                                pc = add_offset(pc, jump);
                            }
                        }
                        // Only possible in bytecode that has not been created by the compiler.
                        [index, limit, step, _] => {
                            check!(Err(VMError::BadForLoop(
                                index.type_name(),
                                limit.type_name(),
                                step.type_name(),
                            )));
                        }
                    }
                }

                tag!(GenericForCall) => {
                    let Operation::GenericForCall { base, var_count } =
                        operation!(GenericForCall, op)
                    else {
                        unreachable!()
                    };
                    if !iterate_table(ctx, registers.stack_frame, base, var_count) {
                        frame!().call_function_keep(ctx, base, 2, VarCount::constant(var_count))?;
                        next_frame!();
                    }
                }

                tag!(GenericForLoop) => {
                    let Operation::GenericForLoop { base, jump } = operation!(GenericForLoop, op)
                    else {
                        unreachable!()
                    };
                    let control = registers.stack_frame[base.0 as usize + 2];
                    if !control.is_nil() {
                        registers.stack_frame[base.0 as usize] = control;
                        pc = add_offset(pc, jump);
                    }
                }

                tag!(Method) => {
                    let Operation::Method { base, table, key } = operation!(Method, op) else {
                        unreachable!()
                    };
                    let table = registers.stack_frame[table.0 as usize];
                    let key = rc!(key);
                    registers.stack_frame[base.0 as usize + 1] = table;
                    if let Some(value) = get_present_constant(table, key) {
                        registers.stack_frame[base.0 as usize] = value;
                    } else {
                        finish!(base, check!(meta_ops::index(ctx, table, key)));
                    }
                }

                tag!(Concat) => {
                    let Operation::Concat {
                        dest,
                        source,
                        count,
                    } = operation!(Concat, op)
                    else {
                        unreachable!()
                    };
                    let base = source.0 as usize;
                    let values = &registers.stack_frame[base..base + count as usize];
                    match check!(meta_ops::concat_many(ctx, values)) {
                        ConcatMetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                        ConcatMetaResult::Call(func) => {
                            // This would be nice to do in-place (without copying params)
                            // but that turns out to be difficult to do without corrupting
                            // the stack, and likely isn't worth the complexity for the
                            // fallback case.
                            let args = values.to_owned();
                            frame!().call_meta_function(
                                ctx,
                                func,
                                &args,
                                MetaReturn::Register(dest),
                            )?;
                            next_frame!();
                        }
                    }
                }

                tag!(GetUpValue) => {
                    let Operation::GetUpValue { source, dest } = operation!(GetUpValue, op) else {
                        unreachable!()
                    };
                    registers.stack_frame[dest.0 as usize] =
                        registers.get_upvalue(&ctx, current_upvalues[source.0 as usize]);
                }

                tag!(SetUpValue) => {
                    let Operation::SetUpValue { source, dest } = operation!(SetUpValue, op) else {
                        unreachable!()
                    };
                    registers.set_upvalue(
                        &ctx,
                        current_upvalues[dest.0 as usize],
                        registers.stack_frame[source.0 as usize],
                    );
                }

                tag!(Length) => {
                    let Operation::Length { dest, source } = operation!(Length, op) else {
                        unreachable!()
                    };
                    finish!(
                        dest,
                        check!(meta_ops::len(ctx, registers.stack_frame[source.0 as usize]))
                    );
                }

                tag!(Eq) => {
                    let Operation::Eq {
                        skip_if,
                        left,
                        right,
                    } = operation!(Eq, op)
                    else {
                        unreachable!()
                    };
                    compare!(skip_if, left, right, meta_ops::equal, ==);
                }

                tag!(Less) => {
                    let Operation::Less {
                        skip_if,
                        left,
                        right,
                    } = operation!(Less, op)
                    else {
                        unreachable!()
                    };
                    compare!(skip_if, left, right, meta_ops::less_than, <);
                }

                tag!(LessEq) => {
                    let Operation::LessEq {
                        skip_if,
                        left,
                        right,
                    } = operation!(LessEq, op)
                    else {
                        unreachable!()
                    };
                    compare!(skip_if, left, right, meta_ops::less_equal, <=);
                }

                tag!(Not) => {
                    let Operation::Not { dest, source } = operation!(Not, op) else {
                        unreachable!()
                    };
                    let source = registers.stack_frame[source.0 as usize];
                    registers.stack_frame[dest.0 as usize] = (!source.to_bool()).into();
                }

                tag!(Minus) => {
                    let Operation::Minus { dest, source } = operation!(Minus, op) else {
                        unreachable!()
                    };
                    let value = registers.stack_frame[source.0 as usize];
                    finish!(dest, check!(meta_ops::negate(ctx, value)));
                }

                tag!(BitNot) => {
                    let Operation::BitNot { dest, source } = operation!(BitNot, op) else {
                        unreachable!()
                    };
                    let value = registers.stack_frame[source.0 as usize];
                    finish!(dest, check!(meta_ops::bitwise_not(ctx, value)));
                }

                tag!(Add) => {
                    let Operation::Add { dest, left, right } = operation!(Add, op) else {
                        unreachable!()
                    };
                    arithmetic!(
                        dest,
                        left,
                        right,
                        meta_ops::add,
                        |a, b| Some(a.wrapping_add(b)),
                        |a, b| a + b
                    );
                }

                tag!(Sub) => {
                    let Operation::Sub { dest, left, right } = operation!(Sub, op) else {
                        unreachable!()
                    };
                    arithmetic!(
                        dest,
                        left,
                        right,
                        meta_ops::subtract,
                        |a, b| Some(a.wrapping_sub(b)),
                        |a, b| a - b
                    );
                }

                tag!(Mul) => {
                    let Operation::Mul { dest, left, right } = operation!(Mul, op) else {
                        unreachable!()
                    };
                    arithmetic!(
                        dest,
                        left,
                        right,
                        meta_ops::multiply,
                        |a, b| Some(a.wrapping_mul(b)),
                        |a, b| a * b
                    );
                }

                tag!(Div) => {
                    let Operation::Div { dest, left, right } = operation!(Div, op) else {
                        unreachable!()
                    };
                    let left = rc!(left);
                    let right = rc!(right);
                    let result = match (left, right) {
                        (Value::Number(a), Value::Number(b)) => Some(a / b),
                        (Value::Integer(a), Value::Integer(b)) => Some(a as Number / b as Number),
                        (Value::Number(a), Value::Integer(b)) => Some(a / b as Number),
                        (Value::Integer(a), Value::Number(b)) => Some(a as Number / b),
                        _ => None,
                    };
                    match result {
                        Some(value) => {
                            registers.stack_frame[dest.0 as usize] = Value::Number(value)
                        }
                        None => finish!(dest, check!(meta_ops::float_divide(ctx, left, right))),
                    }
                }

                tag!(IDiv) => {
                    let Operation::IDiv { dest, left, right } = operation!(IDiv, op) else {
                        unreachable!()
                    };
                    arithmetic!(
                        dest,
                        left,
                        right,
                        meta_ops::floor_divide,
                        integer_floor_div,
                        |a, b| floor(a / b)
                    );
                }

                tag!(Mod) => {
                    let Operation::Mod { dest, left, right } = operation!(Mod, op) else {
                        unreachable!()
                    };
                    arithmetic!(
                        dest,
                        left,
                        right,
                        meta_ops::modulo,
                        integer_modulo,
                        number_modulo
                    );
                }

                tag!(Pow) => {
                    let Operation::Pow { dest, left, right } = operation!(Pow, op) else {
                        unreachable!()
                    };
                    let left = rc!(left);
                    let right = rc!(right);
                    finish!(dest, check!(meta_ops::exponentiate(ctx, left, right)));
                }

                tag!(BitAnd) => {
                    let Operation::BitAnd { dest, left, right } = operation!(BitAnd, op) else {
                        unreachable!()
                    };
                    bitwise!(dest, left, right, meta_ops::bitwise_and, &);
                }

                tag!(BitOr) => {
                    let Operation::BitOr { dest, left, right } = operation!(BitOr, op) else {
                        unreachable!()
                    };
                    bitwise!(dest, left, right, meta_ops::bitwise_or, |);
                }

                tag!(BitXor) => {
                    let Operation::BitXor { dest, left, right } = operation!(BitXor, op) else {
                        unreachable!()
                    };
                    bitwise!(dest, left, right, meta_ops::bitwise_xor, ^);
                }

                tag!(ShiftLeft) => {
                    let Operation::ShiftLeft { dest, left, right } = operation!(ShiftLeft, op)
                    else {
                        unreachable!()
                    };
                    let left = rc!(left);
                    let right = rc!(right);
                    finish!(dest, check!(meta_ops::shift_left(ctx, left, right)));
                }

                tag!(ShiftRight) => {
                    let Operation::ShiftRight { dest, left, right } = operation!(ShiftRight, op)
                    else {
                        unreachable!()
                    };
                    let left = rc!(left);
                    let right = rc!(right);
                    finish!(dest, check!(meta_ops::shift_right(ctx, left, right)));
                }

                _ => panic!("invalid opcode"),
            }

            remaining -= 1;
            if remaining == 0 {
                *registers.pc = pc;
                break 'frame;
            }
        }
    }

    Ok(max_instructions - remaining)
}

/// Get a value from a table if there is one, so that metatables don't matter.
#[inline]
fn get_present<'gc>(table: Value<'gc>, key: Value<'gc>) -> Option<Value<'gc>> {
    match table {
        Value::Table(table) => Some(table.get_raw(key)).filter(|v| !v.is_nil()),
        _ => None,
    }
}

/// The same, but faster for strings. Nearly all constant keys are the name of a field.
#[inline]
fn get_present_constant<'gc>(table: Value<'gc>, key: Value<'gc>) -> Option<Value<'gc>> {
    match (table, key) {
        (Value::Table(table), Value::String(key)) => {
            let value = table.into_inner().borrow().raw_table.get_field(key);
            Some(value).filter(|v| !v.is_nil())
        }
        _ => get_present(table, key),
    }
}

/// Change a value in a table if there is already one, so that metatables don't matter.
#[inline]
fn replace_present<'gc>(
    ctx: Context<'gc>,
    table: Value<'gc>,
    key: Value<'gc>,
    value: Value<'gc>,
) -> bool {
    match table {
        Value::Table(table) => {
            let mut state = table.into_inner().borrow_mut(&ctx);
            state.raw_table.replace(key, value)
        }
        _ => false,
    }
}

/// The same, but faster for strings.
#[inline]
fn replace_present_constant<'gc>(
    ctx: Context<'gc>,
    table: Value<'gc>,
    key: Value<'gc>,
    value: Value<'gc>,
) -> bool {
    match (table, key) {
        (Value::Table(table), Value::String(key)) => {
            let mut state = table.into_inner().borrow_mut(&ctx);
            state.raw_table.replace_field(key, value)
        }
        _ => replace_present(ctx, table, key, value),
    }
}

/// Do the same as the functions returned by `pairs` and `ipairs`, for tables where this is possible without
/// calling a metamethod. Returns false if the iterator has to be called instead.
#[inline]
fn iterate_table<'gc>(
    ctx: Context<'gc>,
    registers: &mut [Value<'gc>],
    base: RegisterIndex,
    var_count: u8,
) -> bool {
    let base = base.0 as usize;
    let [Value::Function(Function::Callback(iterator)), Value::Table(table), control] =
        registers[base..base + 3]
    else {
        return false;
    };
    let Some(variables) = registers.get_mut(base + 4..base + 4 + var_count as usize) else {
        return false;
    };
    let iterators = ctx.iterators();
    let (key, value) = if iterators.next == Some(iterator) {
        match table.next(control) {
            NextValue::Found { key, value } => (key, value),
            NextValue::Last => (Value::Nil, Value::Nil),
            NextValue::NotFound => return false,
        }
    } else if iterators.ipairs == Some(iterator) {
        let Value::Integer(index) = control else {
            return false;
        };
        let key = Value::Integer(index.wrapping_add(1));
        match table.get_raw(key) {
            Value::Nil if table.metatable().is_some() => return false,
            Value::Nil => (Value::Nil, Value::Nil),
            value => (key, value),
        }
    } else {
        return false;
    };
    variables.fill(Value::Nil);
    for (variable, v) in variables.iter_mut().zip([key, value]) {
        *variable = v;
    }
    true
}

fn add_offset(pc: usize, offset: i16) -> usize {
    pc.checked_add_signed(offset as isize).unwrap()
}

/// Prepare the registers of a numeric `for` loop, returns false if it has no iterations.
///
/// For loops over integers, the limit is replaced by the number of iterations after the first one. This
/// way the index can't overflow.
fn prepare_numeric_for<'gc>(registers: &mut [Value<'gc>]) -> Result<bool, VMError> {
    let [init, limit, step, variable] = registers else {
        unreachable!();
    };

    if let (&mut Value::Integer(i), &mut Value::Integer(s)) = (&mut *init, &mut *step) {
        if s == 0 {
            return Err(VMError::ForStepIsZero);
        }
        let last = match *limit {
            Value::Integer(limit) => limit,
            other => {
                let limit = other
                    .to_number()
                    .ok_or(VMError::BadForValue("limit", other.type_name()))?;
                if limit.is_nan() {
                    return Ok(false);
                }
                // Limits that don't fit in an integer are never reached, or already exceeded.
                let rounded = if s > 0 { floor(limit) } else { ceil(limit) };
                match number_to_integer(rounded) {
                    Some(limit) => limit,
                    None if (rounded > 0.0) != (s > 0) => return Ok(false),
                    None if rounded > 0.0 => Integer::MAX,
                    None => Integer::MIN,
                }
            }
        };
        if if s > 0 { i > last } else { i < last } {
            return Ok(false);
        }
        let distance = if s > 0 {
            last.wrapping_sub(i)
        } else {
            i.wrapping_sub(last)
        };
        *limit = Value::Integer((distance as Unsigned / s.unsigned_abs()) as Integer);
        *variable = *init;
        return Ok(true);
    }

    let to_number = |value: Value<'gc>, name| {
        value
            .to_number()
            .ok_or(VMError::BadForValue(name, value.type_name()))
    };
    let l = to_number(*limit, "limit")?;
    let s = to_number(*step, "step")?;
    let i = to_number(*init, "initial value")?;
    if s == 0.0 {
        return Err(VMError::ForStepIsZero);
    }
    if if s > 0.0 { l < i } else { i < l } {
        return Ok(false);
    }
    *init = Value::Number(i);
    *limit = Value::Number(l);
    *step = Value::Number(s);
    *variable = *init;
    Ok(true)
}
