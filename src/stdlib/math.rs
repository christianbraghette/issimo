use alloc::rc::Rc;
use core::cell::RefCell;

use gc_arena::Mutation;

use crate::{
    async_sequence, meta_ops,
    num::{self, Rng, Unsigned},
    Callback, CallbackReturn, Context, FromMultiValue, Integer, IntoMultiValue, IntoValue, Number,
    SequenceReturn, Table, Value,
};

fn callback<'gc, F, A, R>(name: &'static str, mc: &Mutation<'gc>, f: F) -> Callback<'gc>
where
    F: Fn(Context<'gc>, A) -> Option<R> + 'static,
    A: FromMultiValue<'gc>,
    R: IntoMultiValue<'gc>,
{
    Callback::from_fn(mc, move |ctx, _, mut stack| {
        if let Some(res) = f(ctx, stack.consume(ctx)?) {
            stack.replace(ctx, res);
            Ok(CallbackReturn::Return)
        } else {
            Err(alloc::format!("Bad argument to {name}")
                .into_value(ctx)
                .into())
        }
    })
}

pub fn load_math<'gc>(ctx: Context<'gc>) {
    let math = Table::new(&ctx);

    load_baseline(ctx, math);
    load_cmp(ctx, math);

    load_random(ctx, math);

    load_trig(ctx, math);
    load_float(ctx, math);

    ctx.set_global("math", math);
}

pub fn load_baseline<'gc>(ctx: Context<'gc>, math: Table<'gc>) {
    math.set_field(
        ctx,
        "abs",
        callback("abs", &ctx, |_, v: Value| {
            if let Value::Integer(i) = v {
                Some(Value::Integer(i.wrapping_abs()))
            } else {
                Some(Value::Number(v.to_number()?.abs()))
            }
        }),
    );

    math.set_field(ctx, "huge", Value::Number(Number::INFINITY));
    math.set_field(ctx, "maxinteger", Value::Integer(Integer::MAX));
    math.set_field(ctx, "mininteger", Value::Integer(Integer::MIN));
    math.set_field(ctx, "pi", Value::Number(core::f32::consts::PI));

    math.set_field(
        ctx,
        "tointeger",
        callback("tointeger", &ctx, |_, v: Value| {
            Some(if let Some(i) = v.to_integer() {
                i.into()
            } else {
                Value::Nil
            })
        }),
    );

    math.set_field(
        ctx,
        "type",
        callback("type", &ctx, |ctx, v: Value| {
            Some(match v {
                Value::Integer(_) => "integer".into_value(ctx),
                Value::Number(_) => "float".into_value(ctx),
                _ => Value::Nil,
            })
        }),
    );
}

pub fn load_cmp<'gc>(ctx: Context<'gc>, math: Table<'gc>) {
    math.set_field(
        ctx,
        "ult",
        callback("ult", &ctx, |_, (a, b): (Integer, Integer)| {
            Some(Value::Boolean((a as Unsigned) < (b as Unsigned)))
        }),
    );

    math.set_field(
        ctx,
        "max",
        Callback::from_fn(&ctx, |ctx, _, stack| {
            if stack.is_empty() {
                return Err("value expected".into_value(ctx).into());
            }
            let s = async_sequence(&ctx, |locals, mut seq| {
                let mut max = locals.stash(&ctx, stack.get(0));
                let args = stack.len();
                async move {
                    for i in 1..args {
                        let (call, bottom) = seq.try_enter(|ctx, locals, _, mut stack| {
                            let bottom = args;
                            match meta_ops::less_than(ctx, locals.fetch(&max), stack[i])? {
                                meta_ops::MetaResult::Value(v) => {
                                    stack.resize(bottom);
                                    stack.push_back(v);
                                    Ok((None, bottom))
                                }
                                meta_ops::MetaResult::Call(meta_ops::MetaCall {
                                    function,
                                    args,
                                }) => {
                                    stack.resize(bottom);
                                    stack.extend(args);
                                    Ok((Some(locals.stash(&ctx, function)), bottom))
                                }
                            }
                        })?;
                        if let Some(func) = call {
                            seq.call(&func, bottom).await?;
                        }
                        seq.enter(|ctx, locals, _, stack| {
                            if stack.get(bottom).to_bool() {
                                max = locals.stash(&ctx, stack.get(i))
                            }
                        });
                    }
                    seq.enter(|ctx, locals, _, mut stack| {
                        stack.replace(ctx, locals.fetch(&max));
                    });
                    Ok(SequenceReturn::Return)
                }
            });
            Ok(CallbackReturn::Sequence(s))
        }),
    );

    math.set_field(
        ctx,
        "min",
        Callback::from_fn(&ctx, |ctx, _, stack| {
            if stack.is_empty() {
                return Err("value expected".into_value(ctx).into());
            }
            let s = async_sequence(&ctx, |locals, mut seq| {
                let mut min = locals.stash(&ctx, stack.get(0));
                let args = stack.len();
                async move {
                    for i in 1..args {
                        let (call, bottom) = seq.try_enter(|ctx, locals, _, mut stack| {
                            let bottom = args;
                            match meta_ops::less_than(ctx, stack.get(i), locals.fetch(&min))? {
                                meta_ops::MetaResult::Value(v) => {
                                    stack.resize(bottom);
                                    stack.push_back(v);
                                    Ok((None, bottom))
                                }
                                meta_ops::MetaResult::Call(meta_ops::MetaCall {
                                    function,
                                    args,
                                }) => {
                                    stack.resize(bottom);
                                    stack.extend(args);
                                    Ok((Some(locals.stash(&ctx, function)), bottom))
                                }
                            }
                        })?;
                        if let Some(func) = call {
                            seq.call(&func, bottom).await?;
                        }
                        seq.enter(|ctx, locals, _, stack| {
                            if stack.get(bottom).to_bool() {
                                min = locals.stash(&ctx, stack.get(i))
                            }
                        });
                    }
                    seq.enter(|ctx, locals, _, mut stack| {
                        stack.replace(ctx, locals.fetch(&min));
                    });
                    Ok(SequenceReturn::Return)
                }
            });
            Ok(CallbackReturn::Sequence(s))
        }),
    );
}

/// Convert a number without a fractional part to an integer if it fits, otherwise to a float.
fn to_int<'gc>(n: Number) -> Value<'gc> {
    match num::number_to_integer(n) {
        Some(i) => Value::Integer(i),
        None => Value::Number(n),
    }
}

/// Apply a rounding function to a value. Integers are always returned as they are, as they may not
/// be exactly representable by a float.
fn round<'gc>(v: Value<'gc>, f: fn(Number) -> Number) -> Option<Value<'gc>> {
    Some(match v {
        Value::Integer(i) => Value::Integer(i),
        v => to_int(f(v.to_number()?)),
    })
}

fn load_functions<'gc>(
    ctx: Context<'gc>,
    math: Table<'gc>,
    functions: &[(&'static str, fn(Number) -> Number)],
) {
    for &(name, f) in functions {
        math.set_field(
            ctx,
            name,
            callback(name, &ctx, move |_, v: Number| Some(f(v))),
        );
    }
}

pub fn load_float<'gc>(ctx: Context<'gc>, math: Table<'gc>) {
    load_functions(
        ctx,
        math,
        &[
            ("deg", Number::to_degrees),
            ("rad", Number::to_radians),
            ("exp", num::exp),
            ("sqrt", num::sqrt),
        ],
    );

    math.set_field(
        ctx,
        "ceil",
        callback("ceil", &ctx, |_, v: Value| round(v, num::ceil)),
    );

    math.set_field(
        ctx,
        "floor",
        callback("floor", &ctx, |_, v: Value| round(v, num::floor)),
    );

    math.set_field(
        ctx,
        "log",
        callback(
            "log",
            &ctx,
            |_, (v, base): (Number, Option<Number>)| match base {
                None => Some(num::ln(v)),
                // These are more accurate than a division
                Some(2.0) => Some(num::log2(v)),
                Some(10.0) => Some(num::log10(v)),
                Some(base) => Some(num::ln(v) / num::ln(base)),
            },
        ),
    );

    math.set_field(
        ctx,
        "fmod",
        callback("fmod", &ctx, |_, (f, g): (Number, Number)| {
            Some(num::fmod(f, g))
        }),
    );

    math.set_field(
        ctx,
        "modf",
        callback("modf", &ctx, |_, f: Number| {
            let int = num::trunc(f);
            let fract = if f.is_infinite() { 0.0 } else { f - int };
            Some((to_int(int), fract))
        }),
    );
}

pub fn load_trig<'gc>(ctx: Context<'gc>, math: Table<'gc>) {
    load_functions(
        ctx,
        math,
        &[
            ("acos", num::acos),
            ("asin", num::asin),
            ("cos", num::cos),
            ("sin", num::sin),
            ("tan", num::tan),
        ],
    );

    math.set_field(
        ctx,
        "atan",
        callback("atan", &ctx, |_, (a, b): (Number, Option<Number>)| {
            Some(num::atan2(a, b.unwrap_or(1.0)))
        }),
    );
}

/// Returns a random generator with an unpredictable seed, if there is any source for one.
///
/// On embedded systems there is no portable way to do this. The initial sequence will always be the
/// same, unless `math.randomseed` is called with a seed coming (for example) from a hardware RNG.
fn initial_rng() -> Rng {
    #[cfg(feature = "std")]
    {
        use std::hash::{BuildHasher, Hasher, RandomState};
        let seed = RandomState::new().build_hasher().finish();
        Rng::from_seed(seed as u32, (seed >> 32) as u32)
    }
    #[cfg(not(feature = "std"))]
    {
        Rng::from_seed(0x9d2c_5680, 0xefc6_0000)
    }
}

pub fn load_random<'gc>(ctx: Context<'gc>, math: Table<'gc>) {
    let seeded_rng = Rc::new(RefCell::new(initial_rng()));

    let rng = Rc::clone(&seeded_rng);
    math.set_field(
        ctx,
        "random",
        callback(
            "random",
            &ctx,
            move |_, (a, b): (Option<Integer>, Option<Integer>)| -> Option<Value> {
                let mut rng = rng.borrow_mut();
                let (low, high) = match (a, b) {
                    (None, None) => return Some(rng.next_number().into()),
                    (Some(0), None) => return Some((rng.next_u32() as Integer).into()),
                    (Some(high), None) => (1, high),
                    (Some(low), Some(high)) => (low, high),
                    (None, Some(_)) => return None,
                };
                (low <= high).then(|| rng.next_in_range(low, high).into())
            },
        ),
    );

    let rng = seeded_rng;
    math.set_field(
        ctx,
        "randomseed",
        callback(
            "randomseed",
            &ctx,
            move |_, (a, b): (Option<Value>, Option<Integer>)| {
                // Floats are allowed as a seed, even if they can't be converted to an integer.
                let seed = match a {
                    None => None,
                    Some(v) => Some(match v.to_integer() {
                        Some(i) => i as u32,
                        None => v.to_number()?.to_bits(),
                    }),
                };
                let mut rng = rng.borrow_mut();
                *rng = match (seed, b) {
                    (Some(a), b) => Rng::from_seed(a, b.unwrap_or(0) as u32),
                    (None, None) if cfg!(feature = "std") => initial_rng(),
                    (None, None) => {
                        let (a, b) = (rng.next_u32(), rng.next_u32());
                        Rng::from_seed(a, b)
                    }
                    (None, Some(_)) => return None,
                };
                Some(())
            },
        ),
    );
}
