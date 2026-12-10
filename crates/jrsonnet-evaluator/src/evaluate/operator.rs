use std::cmp::Ordering;

use jrsonnet_gc::{Scope, scope};
use jrsonnet_ir::{BinaryOpType, UnaryOpType};

use crate::{
	Context, LocalVal, Result,
	analyze::LExpr,
	arr::LocalArr,
	bail, error,
	error::ErrorKind::*,
	evaluate::evaluate,
	lir::Lir,
	stdlib::std_format,
	val::{StrValue, equals},
};

pub fn evaluate_unary_op<'s>(op: UnaryOpType, b: &LocalVal<'s>) -> Result<LocalVal<'s>> {
	use LocalVal::*;
	use UnaryOpType::*;
	Ok(match (op, b) {
		(Plus, Num(n)) => LocalVal::Num(*n),
		(Minus, Num(n)) => LocalVal::try_num(-n.get())?,
		(Not, Bool(v)) => Bool(!v),
		#[expect(clippy::cast_precision_loss, reason = "as spec")]
		(BitNot, Num(n)) => LocalVal::try_num(!n.truncate_for_bitwise()? as f64)?,
		(op, o) => bail!(UnaryOperatorDoesNotOperateOnType(op, o.value_type())),
	})
}

pub fn evaluate_add_op<'s>(
	s: &mut Scope<'s>,
	a: &LocalVal<'s>,
	b: &LocalVal<'s>,
) -> Result<LocalVal<'s>> {
	use LocalVal::*;
	Ok(match (a, b) {
		(Str(v1), Str(v2)) => Str(StrValue::concat(s, v1.clone(), v2.clone())),

		(Num(a), Str(b)) => LocalVal::string(format!("{a}{b}")),
		(Str(a), Num(b)) => LocalVal::string(format!("{a}{b}")),

		(Str(a), o) | (o, Str(a)) if a.is_empty() => LocalVal::string(o.to_string(s)?),
		(Str(a), o) => LocalVal::string(format!("{a}{}", o.to_string(s)?)),
		(o, Str(a)) => LocalVal::string(format!("{}{a}", o.to_string(s)?)),

		(Obj(v1), Obj(v2)) => Obj(v2.extend_from(s, *v1)),
		(Arr(a), Arr(b)) => LocalVal::Arr(
			LocalArr::extended(s, *a, *b).ok_or_else(|| error!("array is too large"))?,
		),

		(Num(v1), Num(v2)) => LocalVal::try_num(v1.get() + v2.get())?,

		#[cfg(feature = "exp-bigint")]
		(BigInt(a), BigInt(b)) => BigInt(s.alloc(crate::val::BigIntBox(&a.0 + &b.0))),

		_ => bail!(BinaryOperatorDoesNotOperateOnValues(
			BinaryOpType::Add,
			a.value_type(),
			b.value_type(),
		)),
	})
}

#[cfg_attr(not(feature = "exp-bigint"), allow(clippy::needless_pass_by_ref_mut))]
pub fn evaluate_sub_op<'s>(
	#[cfg_attr(not(feature = "exp-bigint"), allow(unused_variables))] s: &mut Scope<'s>,
	a: &LocalVal<'s>,
	b: &LocalVal<'s>,
) -> Result<LocalVal<'s>> {
	use LocalVal::*;
	Ok(match (a, b) {
		(Num(v1), Num(v2)) => LocalVal::try_num(v1.get() - v2.get())?,

		#[cfg(feature = "exp-bigint")]
		(BigInt(a), BigInt(b)) => BigInt(s.alloc(crate::val::BigIntBox(&a.0 - &b.0))),

		// TODO: Support objects and arrays
		_ => bail!(BinaryOperatorDoesNotOperateOnValues(
			BinaryOpType::Sub,
			a.value_type(),
			b.value_type(),
		)),
	})
}

#[cfg_attr(not(feature = "exp-bigint"), allow(clippy::needless_pass_by_ref_mut))]
pub fn evaluate_mul_op<'s>(
	#[cfg_attr(not(feature = "exp-bigint"), allow(unused_variables))] s: &mut Scope<'s>,
	a: &LocalVal<'s>,
	b: &LocalVal<'s>,
) -> Result<LocalVal<'s>> {
	use LocalVal::*;
	Ok(match (a, b) {
		#[expect(
			clippy::cast_possible_truncation,
			clippy::cast_sign_loss,
			reason = "should not be used with values too large, negative == 0"
		)]
		(Str(s), Num(c)) => LocalVal::string(s.to_string().repeat(c.get() as usize)),
		#[expect(
			clippy::cast_possible_truncation,
			clippy::cast_sign_loss,
			reason = "should not be used with values too large"
		)]
		(Num(c), Str(s)) => LocalVal::string(s.to_string().repeat(c.get() as usize)),

		(Num(v1), Num(v2)) => LocalVal::try_num(v1.get() * v2.get())?,

		#[cfg(feature = "exp-bigint")]
		(BigInt(a), BigInt(b)) => BigInt(s.alloc(crate::val::BigIntBox(&a.0 * &b.0))),

		_ => bail!(BinaryOperatorDoesNotOperateOnValues(
			BinaryOpType::Mul,
			a.value_type(),
			b.value_type(),
		)),
	})
}

fn is_attempt_to_divide_by_zero(a: &LocalVal<'_>, b: &LocalVal<'_>) -> bool {
	use LocalVal::*;
	match (a, b) {
		// string format
		(Str(_), _) => false,

		(_, Num(b)) => **b == 0.,
		#[cfg(feature = "exp-bigint")]
		(_, BigInt(b)) => b.0 == num_bigint::BigInt::ZERO,

		// something else
		_ => false,
	}
}

#[cfg_attr(not(feature = "exp-bigint"), allow(clippy::needless_pass_by_ref_mut))]
pub fn evaluate_div_op<'s>(
	#[cfg_attr(not(feature = "exp-bigint"), allow(unused_variables))] s: &mut Scope<'s>,
	a: &LocalVal<'s>,
	b: &LocalVal<'s>,
) -> Result<LocalVal<'s>> {
	use LocalVal::*;

	if is_attempt_to_divide_by_zero(a, b) {
		bail!(DivisionByZero);
	}

	Ok(match (a, b) {
		(Num(a), Num(b)) => LocalVal::try_num(a.get() / b.get())?,
		#[cfg(feature = "exp-bigint")]
		(BigInt(a), BigInt(b)) => BigInt(s.alloc(crate::val::BigIntBox(&a.0 / &b.0))),
		(a, b) => bail!(BinaryOperatorDoesNotOperateOnValues(
			BinaryOpType::Div,
			a.value_type(),
			b.value_type()
		)),
	})
}

pub fn evaluate_mod_op<'s>(
	s: &mut Scope<'s>,
	a: &LocalVal<'s>,
	b: &LocalVal<'s>,
) -> Result<LocalVal<'s>> {
	use LocalVal::*;

	if is_attempt_to_divide_by_zero(a, b) {
		bail!(DivisionByZero);
	}

	Ok(match (a, b) {
		(Num(a), Num(b)) => LocalVal::try_num(a.get() % b.get())?,
		#[cfg(feature = "exp-bigint")]
		(BigInt(a), BigInt(b)) => BigInt(s.alloc(crate::val::BigIntBox(&a.0 % &b.0))),
		(Str(str), vals) => {
			LocalVal::string(std_format(s, &str.clone().into_flat(), vals.clone())?)
		}
		(a, b) => bail!(BinaryOperatorDoesNotOperateOnValues(
			BinaryOpType::Mod,
			a.value_type(),
			b.value_type()
		)),
	})
}

pub fn evaluate_compare_op<'s>(
	s: &mut Scope<'s>,
	a: &LocalVal<'s>,
	b: &LocalVal<'s>,
	op: BinaryOpType,
) -> Result<Ordering> {
	use LocalVal::*;
	Ok(match (a, b) {
		(Str(a), Str(b)) => a.cmp(b),

		(Num(a), Num(b)) => a.cmp(b),

		#[cfg(feature = "exp-bigint")]
		(BigInt(a), BigInt(b)) => a.0.cmp(&b.0),

		(Arr(a), Arr(b)) => {
			let len = a.len32().min(b.len32());
			for i in 0..len {
				scope!(let c, s);
				let av = a.get32(c, i)?.expect("in bounds");
				let bv = b.get32(c, i)?.expect("in bounds");
				let ord = evaluate_compare_op(c, &av, &bv, op)?;
				if !ord.is_eq() {
					return Ok(ord);
				}
			}
			a.len().cmp(&b.len())
		}
		(_, _) => bail!(BinaryOperatorDoesNotOperateOnValues(
			op,
			a.value_type(),
			b.value_type()
		)),
	})
}

/// Short-circuit operators (`||`, `&&`, `??`) and `in super`
pub fn evaluate_binary_op<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	a: Lir<'s>,
	op: BinaryOpType,
	b: Lir<'s>,
) -> Result<LocalVal<'s>> {
	use BinaryOpType::*;
	use LocalVal::*;

	Ok(match (evaluate(s, ctx, a)?, op, b.get()) {
		(Bool(true), Or, _) => LocalVal::Bool(true),
		(Bool(false), And, _) => LocalVal::Bool(false),
		#[cfg(feature = "exp-null-coaelse")]
		(Null, NullCoaelse, _) => evaluate(s, ctx, b)?,
		#[cfg(feature = "exp-null-coaelse")]
		(a, NullCoaelse, _) => a,
		(a, In, LExpr::Super) => return evaluate_in_super(s, ctx, &a),
		(a, op, _) => {
			let b = evaluate(s, ctx, b)?;
			evaluate_binary_op_eager(s, &a, op, &b)?
		}
	})
}

#[inline(never)]
fn evaluate_in_super<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	a: &LocalVal<'s>,
) -> Result<LocalVal<'s>> {
	let sup_this = ctx.try_sup_this(s)?;
	if !sup_this.has_super() {
		return Ok(LocalVal::Bool(false));
	}
	let field = a.to_string(s)?;
	Ok(LocalVal::Bool(sup_this.field_in_super(s, field)))
}

/// Evaluation of non-short-circuiting binary operators
/// short-circuit operators will be thrown out of here.
fn evaluate_binary_op_eager<'s>(
	s: &mut Scope<'s>,
	a: &LocalVal<'s>,
	op: BinaryOpType,
	b: &LocalVal<'s>,
) -> Result<LocalVal<'s>> {
	use BinaryOpType::*;
	use LocalVal::*;
	Ok(match (a, op, b) {
		(a, Eq, b) => Bool(equals(s, a, b)?),
		(a, Neq, b) => Bool(!equals(s, a, b)?),

		(a, Lt, b) => Bool(evaluate_compare_op(s, a, b, Lt)?.is_lt()),
		(a, Gt, b) => Bool(evaluate_compare_op(s, a, b, Gt)?.is_gt()),
		(a, Lte, b) => Bool(evaluate_compare_op(s, a, b, Lte)?.is_le()),
		(a, Gte, b) => Bool(evaluate_compare_op(s, a, b, Gte)?.is_ge()),

		(Str(a), In, Obj(obj)) => {
			// standalone super obj should not reach this path, because of short-circuit impl
			Bool(a.lookup().is_some_and(|a| obj.has_field_ex(s, a, true)))
		}

		// Bool X Bool
		(Bool(a), And, Bool(b)) => {
			assert!(*a, "a == false would return from short-circuit impl");
			Bool(*b)
		}
		(Bool(a), Or, Bool(b)) => {
			assert!(!a, "a == true would return from short-circuit impl");
			Bool(*b)
		}

		#[cfg(feature = "exp-null-coaelse")]
		(_, NullCoaelse, _) => panic!("?? should return from short-circuit impl"),

		(a, Add, b) => evaluate_add_op(s, a, b)?,
		(a, Sub, b) => evaluate_sub_op(s, a, b)?,
		(a, Mul, b) => evaluate_mul_op(s, a, b)?,
		(a, Div, b) => evaluate_div_op(s, a, b)?,
		(a, Mod, b) => evaluate_mod_op(s, a, b)?,

		(Num(v1), BitAnd, Num(v2)) =>
		{
			#[expect(
				clippy::cast_precision_loss,
				reason = "values are within safe integer ranges"
			)]
			LocalVal::try_num((v1.truncate_for_bitwise()? & v2.truncate_for_bitwise()?) as f64)?
		}
		(Num(v1), BitOr, Num(v2)) =>
		{
			#[expect(
				clippy::cast_precision_loss,
				reason = "values are within safe integer ranges"
			)]
			LocalVal::try_num((v1.truncate_for_bitwise()? | v2.truncate_for_bitwise()?) as f64)?
		}
		(Num(v1), BitXor, Num(v2)) =>
		{
			#[expect(
				clippy::cast_precision_loss,
				reason = "values are within safe integer ranges"
			)]
			LocalVal::try_num((v1.truncate_for_bitwise()? ^ v2.truncate_for_bitwise()?) as f64)?
		}
		(Num(v1), Lhs, Num(v2)) => {
			if v2.get() < 0.0 {
				bail!("shift by negative exponent")
			}
			let base = v1.truncate_for_bitwise()?;
			let exp = v2.truncate_for_bitwise()? % 64;

			#[expect(clippy::cast_sign_loss, reason = "exp is positive")]
			if exp >= 1 && base >= (1i64 << (63 - exp as u32)) {
				bail!("left shift would overflow")
			}
			#[expect(
				clippy::cast_precision_loss,
				clippy::cast_sign_loss,
				reason = "checked as original impl"
			)]
			LocalVal::try_num(base.wrapping_shl(exp as u32) as f64)?
		}
		(Num(v1), Rhs, Num(v2)) => {
			if v2.get() < 0.0 {
				bail!("shift by negative exponent")
			}
			#[expect(
				clippy::cast_sign_loss,
				clippy::cast_possible_truncation,
				reason = "checked as original impl"
			)]
			let exp = ((v2.get() as i64) & 63) as u32;
			#[expect(clippy::cast_precision_loss, reason = "checked as upstream impl")]
			LocalVal::try_num(v1.truncate_for_bitwise()?.wrapping_shr(exp) as f64)?
		}

		// Bigint X Bigint
		_ => bail!(BinaryOperatorDoesNotOperateOnValues(
			op,
			a.value_type(),
			b.value_type(),
		)),
	})
}
