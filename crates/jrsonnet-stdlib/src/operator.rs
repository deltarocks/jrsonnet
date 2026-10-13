//! Some jsonnet operations are desugared to stdlib functions...
//! However, in our case we instead implement them in native, and implement native functions on top of core for backwards compatibility

use jrsonnet_evaluator::{
	LocalVal, NumValue, Result,
	function::builtin,
	stdlib::std_format,
	typed::{Either, Either2},
	val::{equals, primitive_equals},
};
use jrsonnet_gc::{IStr, Scope};

#[builtin]
pub fn builtin_mod<'s>(
	s: &mut Scope<'s>,
	a: Either![NumValue, IStr],
	b: LocalVal<'s>,
) -> Result<LocalVal<'s>> {
	use Either2::*;
	LocalVal::try_mod(
		s,
		&match a {
			A(v) => LocalVal::Num(v),
			B(s) => LocalVal::string(s),
		},
		&b,
	)
}

#[builtin]
pub fn builtin_primitive_equals(x: LocalVal<'_>, y: LocalVal<'_>) -> Result<bool> {
	primitive_equals(&x, &y)
}

#[builtin]
pub fn builtin_equals<'s>(s: &mut Scope<'s>, a: LocalVal<'s>, b: LocalVal<'s>) -> Result<bool> {
	equals(s, &a, &b)
}

#[builtin]
pub fn builtin_xor(x: bool, y: bool) -> bool {
	x ^ y
}

#[builtin]
pub fn builtin_xnor(x: bool, y: bool) -> bool {
	x == y
}

#[builtin]
pub fn builtin_format<'s>(s: &mut Scope<'s>, str: IStr, vals: LocalVal<'s>) -> Result<String> {
	std_format(s, &str, vals)
}
