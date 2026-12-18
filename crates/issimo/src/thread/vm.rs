use crate::{
    meta_ops::{self, ConcatMetaResult, MetaResult},
    num::{ceil, floor, number_to_integer, Unsigned},
    opcode::{OpCode, Operation, RCIndex},
    table::RawTable,
    thread::thread::MetaReturn,
    types::{RegisterIndex, UpValueDescriptor, VarCount},
    Closure, Constant, Context, Function, Integer, String, Table, Value,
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
    if max_instructions == 0 {
        return Ok(0);
    }

    let current_function = lua_frame.closure();
    let current_prototype = current_function.prototype();
    let current_upvalues = current_function.upvalues();
    let mut registers = lua_frame.registers();
    let mut instructions_run = 0;
    let opcodes: &[OpCode] = &current_prototype.opcodes;

    fn get_rc<'gc>(
        stack_frame: &[Value<'gc>],
        constants: &[Constant<String<'gc>>],
        rc: RCIndex,
    ) -> Value<'gc> {
        match rc {
            RCIndex::Register(r) => stack_frame[r.0 as usize],
            RCIndex::Constant(c) => constants[c.0 as usize].into(),
        }
    }

    loop {
        let op = opcodes[*registers.pc].decode();
        *registers.pc += 1;

        match op {
            Operation::Move { dest, source } => {
                registers.stack_frame[dest.0 as usize] = registers.stack_frame[source.0 as usize];
            }

            Operation::LoadConstant { dest, constant } => {
                registers.stack_frame[dest.0 as usize] =
                    current_prototype.constants[constant.0 as usize].into();
            }

            Operation::LoadBool {
                dest,
                value,
                skip_next,
            } => {
                registers.stack_frame[dest.0 as usize] = Value::Boolean(value);
                if skip_next {
                    *registers.pc += 1;
                }
            }

            Operation::LoadNil { dest, count } => {
                let dest = dest.0 as usize;
                registers.stack_frame[dest..dest + count as usize].fill(Value::Nil);
            }

            Operation::NewTable {
                dest,
                array_size,
                map_size,
            } => {
                ctx.ensure_headroom()?;
                let table = Table::from_parts(
                    &ctx,
                    RawTable::with_capacity(&ctx, array_size as usize, map_size as usize)?,
                    None,
                );
                registers.stack_frame[dest.0 as usize] = Value::Table(table);
            }

            Operation::GetTable { dest, table, key } => {
                let table = registers.stack_frame[table.0 as usize];
                let key = get_rc(&registers.stack_frame, &current_prototype.constants, key);
                match meta_ops::index(ctx, table, key)? {
                    MetaResult::Value(v) => {
                        registers.stack_frame[dest.0 as usize] = v;
                    }
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::SetTable { table, key, value } => {
                let table = registers.stack_frame[table.0 as usize];
                let key = get_rc(&registers.stack_frame, &current_prototype.constants, key);
                let value = get_rc(&registers.stack_frame, &current_prototype.constants, value);
                if let Some(call) = meta_ops::new_index(ctx, table, key, value)? {
                    lua_frame.call_meta_function(
                        ctx,
                        call.function,
                        &call.args,
                        MetaReturn::None,
                    )?;
                    break;
                }
            }

            Operation::GetUpTable { dest, table, key } => {
                let table = registers.get_upvalue(&ctx, current_upvalues[table.0 as usize]);
                let key = get_rc(&registers.stack_frame, &current_prototype.constants, key);
                match meta_ops::index(ctx, table, key)? {
                    MetaResult::Value(v) => {
                        registers.stack_frame[dest.0 as usize] = v;
                    }
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::SetUpTable { table, key, value } => {
                let table = registers.get_upvalue(&ctx, current_upvalues[table.0 as usize]);
                let key = get_rc(&registers.stack_frame, &current_prototype.constants, key);
                let value = get_rc(&registers.stack_frame, &current_prototype.constants, value);
                if let Some(call) = meta_ops::new_index(ctx, table, key, value)? {
                    lua_frame.call_meta_function(
                        ctx,
                        call.function,
                        &call.args,
                        MetaReturn::None,
                    )?;
                    break;
                }
            }

            Operation::SetList { base, count } => {
                lua_frame.set_table_list(&ctx, base, count)?;
                registers = lua_frame.registers();
            }

            Operation::Call {
                func,
                args,
                returns,
            } => {
                lua_frame.call_function(ctx, func, args, returns)?;
                break;
            }

            Operation::TailCall { func, args } => {
                lua_frame.tail_call_function(ctx, func, args)?;
                break;
            }

            Operation::Return { start, count } => {
                if lua_frame.close_variable(ctx, RegisterIndex(0))? {
                    break;
                }
                lua_frame.return_upper(&ctx, start, count)?;
                break;
            }

            Operation::VarArgs { dest, count } => {
                lua_frame.varargs(dest, count)?;
                registers = lua_frame.registers();
            }

            Operation::Jump {
                offset,
                close_upvalues,
            } => {
                if let Some(r) = close_upvalues.to_u8() {
                    if lua_frame.close_variable(ctx, RegisterIndex(r))? {
                        break;
                    }
                    registers = lua_frame.registers();
                    registers.close_upvalues(&ctx, RegisterIndex(r));
                }
                *registers.pc = add_offset(*registers.pc, offset);
            }

            Operation::MarkClose { value, name } => {
                lua_frame.mark_to_close(ctx, value, name)?;
                registers = lua_frame.registers();
            }

            Operation::Test { value, is_true } => {
                let value = registers.stack_frame[value.0 as usize];
                if value.to_bool() == is_true {
                    *registers.pc += 1;
                }
            }

            Operation::TestSet {
                dest,
                value,
                is_true,
            } => {
                let value = registers.stack_frame[value.0 as usize];
                if value.to_bool() == is_true {
                    *registers.pc += 1;
                } else {
                    registers.stack_frame[dest.0 as usize] = value;
                }
            }

            Operation::Closure { proto, dest } => {
                let proto = current_prototype.prototypes[proto.0 as usize];
                if proto.upvalues.contains(&UpValueDescriptor::Environment) {
                    return Err(VMError::BadEnvUpValue.into());
                }
                ctx.ensure_headroom()?;
                let closure = Closure::from_parts(
                    &ctx,
                    proto,
                    proto.upvalues.iter().map(|&desc| match desc {
                        UpValueDescriptor::Environment => unreachable!(),
                        UpValueDescriptor::ParentLocal(reg) => registers.open_upvalue(&ctx, reg),
                        UpValueDescriptor::Outer(uvindex) => current_upvalues[uvindex.0 as usize],
                    }),
                );
                registers.stack_frame[dest.0 as usize] =
                    Value::Function(Function::Closure(closure));
            }

            Operation::NumericForPrep { base, jump } => {
                let base = base.0 as usize;
                if !prepare_numeric_for(&mut registers.stack_frame[base..base + 4])? {
                    *registers.pc = add_offset(*registers.pc, jump);
                }
            }

            Operation::NumericForLoop { base, jump } => {
                let base = base.0 as usize;
                let values: [Value; 4] = registers.stack_frame[base..base + 4].try_into().unwrap();
                match values {
                    [Value::Integer(index), Value::Integer(count), Value::Integer(step), _] => {
                        // The number of iterations does not have a sign.
                        if count != 0 {
                            let index = Value::Integer(index.wrapping_add(step));
                            registers.stack_frame[base] = index;
                            registers.stack_frame[base + 1] = Value::Integer(count.wrapping_sub(1));
                            registers.stack_frame[base + 3] = index;
                            *registers.pc = add_offset(*registers.pc, jump);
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
                            *registers.pc = add_offset(*registers.pc, jump);
                        }
                    }
                    // Only possible in bytecode that has not been created by the compiler.
                    [index, limit, step, _] => {
                        return Err(VMError::BadForLoop(
                            index.type_name(),
                            limit.type_name(),
                            step.type_name(),
                        ));
                    }
                }
            }

            Operation::GenericForCall { base, var_count } => {
                lua_frame.call_function_keep(ctx, base, 2, VarCount::constant(var_count))?;
                break;
            }

            Operation::GenericForLoop { base, jump } => {
                let control = registers.stack_frame[base.0 as usize + 2];
                if !control.is_nil() {
                    registers.stack_frame[base.0 as usize] = control;
                    *registers.pc = add_offset(*registers.pc, jump);
                }
            }

            Operation::Method { base, table, key } => {
                let table = registers.stack_frame[table.0 as usize];
                let key = get_rc(&registers.stack_frame, &current_prototype.constants, key);
                registers.stack_frame[base.0 as usize + 1] = table;
                match meta_ops::index(ctx, table, key)? {
                    MetaResult::Value(v) => {
                        registers.stack_frame[base.0 as usize] = v;
                    }
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(base),
                        )?;
                        break;
                    }
                }
            }

            Operation::Concat {
                dest,
                source,
                count,
            } => {
                let base = source.0 as usize;
                let values = &registers.stack_frame[base..base + count as usize];
                match meta_ops::concat_many(ctx, values)? {
                    ConcatMetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    ConcatMetaResult::Call(func) => {
                        // This would be nice to do in-place (without copying params)
                        // but that turns out to be difficult to do without corrupting
                        // the stack, and likely isn't worth the complexity for the
                        // fallback case.
                        let args = values.to_owned();
                        lua_frame.call_meta_function(
                            ctx,
                            func,
                            &args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::GetUpValue { source, dest } => {
                registers.stack_frame[dest.0 as usize] =
                    registers.get_upvalue(&ctx, current_upvalues[source.0 as usize]);
            }

            Operation::SetUpValue { source, dest } => {
                registers.set_upvalue(
                    &ctx,
                    current_upvalues[dest.0 as usize],
                    registers.stack_frame[source.0 as usize],
                );
            }

            Operation::Length { dest, source } => {
                match meta_ops::len(ctx, registers.stack_frame[source.0 as usize])? {
                    MetaResult::Value(v) => {
                        registers.stack_frame[dest.0 as usize] = v;
                    }
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::Eq {
                skip_if,
                left,
                right,
            } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::equal(ctx, left, right)? {
                    MetaResult::Value(v) => {
                        if v.to_bool() == skip_if {
                            *registers.pc += 1;
                        }
                    }
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::SkipIf(skip_if),
                        )?;
                        break;
                    }
                }
            }

            Operation::Less {
                skip_if,
                left,
                right,
            } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::less_than(ctx, left, right)? {
                    MetaResult::Value(v) => {
                        if v.to_bool() == skip_if {
                            *registers.pc += 1;
                        }
                    }
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::SkipIf(skip_if),
                        )?;
                        break;
                    }
                }
            }

            Operation::LessEq {
                skip_if,
                left,
                right,
            } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::less_equal(ctx, left, right)? {
                    MetaResult::Value(v) => {
                        if v.to_bool() == skip_if {
                            *registers.pc += 1;
                        }
                    }
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::SkipIf(skip_if),
                        )?;
                        break;
                    }
                }
            }

            Operation::Not { dest, source } => {
                let source = registers.stack_frame[source.0 as usize];
                registers.stack_frame[dest.0 as usize] = (!source.to_bool()).into();
            }

            Operation::Minus { dest, source } => {
                let value = registers.stack_frame[source.0 as usize];
                match meta_ops::negate(ctx, value)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::BitNot { dest, source } => {
                let value = registers.stack_frame[source.0 as usize];
                match meta_ops::bitwise_not(ctx, value)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::Add { dest, left, right } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::add(ctx, left, right)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::Sub { dest, left, right } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::subtract(ctx, left, right)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::Mul { dest, left, right } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::multiply(ctx, left, right)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::Div { dest, left, right } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::float_divide(ctx, left, right)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::IDiv { dest, left, right } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::floor_divide(ctx, left, right)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::Mod { dest, left, right } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::modulo(ctx, left, right)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::Pow { dest, left, right } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::exponentiate(ctx, left, right)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::BitAnd { dest, left, right } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::bitwise_and(ctx, left, right)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::BitOr { dest, left, right } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::bitwise_or(ctx, left, right)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::BitXor { dest, left, right } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::bitwise_xor(ctx, left, right)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::ShiftLeft { dest, left, right } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::shift_left(ctx, left, right)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }

            Operation::ShiftRight { dest, left, right } => {
                let left = get_rc(&registers.stack_frame, &current_prototype.constants, left);
                let right = get_rc(&registers.stack_frame, &current_prototype.constants, right);
                match meta_ops::shift_right(ctx, left, right)? {
                    MetaResult::Value(v) => registers.stack_frame[dest.0 as usize] = v,
                    MetaResult::Call(call) => {
                        lua_frame.call_meta_function(
                            ctx,
                            call.function,
                            &call.args,
                            MetaReturn::Register(dest),
                        )?;
                        break;
                    }
                }
            }
        }

        instructions_run += 1;
        if instructions_run >= max_instructions {
            break;
        }
    }

    Ok(instructions_run)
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
