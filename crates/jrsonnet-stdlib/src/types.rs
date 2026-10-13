use jrsonnet_evaluator::{LocalVal, function::builtin};
use jrsonnet_gc::IStr;

#[builtin]
pub fn builtin_type(x: LocalVal<'_>) -> IStr {
	x.value_type().name().into()
}

#[builtin]
pub fn builtin_is_string(v: LocalVal<'_>) -> bool {
	matches!(v, LocalVal::Str(_))
}
#[builtin]
pub fn builtin_is_number(v: LocalVal<'_>) -> bool {
	matches!(v, LocalVal::Num(_))
}
#[builtin]
pub fn builtin_is_boolean(v: LocalVal<'_>) -> bool {
	matches!(v, LocalVal::Bool(_))
}
#[builtin]
pub fn builtin_is_object(v: LocalVal<'_>) -> bool {
	matches!(v, LocalVal::Obj(_))
}
#[builtin]
pub fn builtin_is_array(v: LocalVal<'_>) -> bool {
	matches!(v, LocalVal::Arr(_))
}
#[builtin]
pub fn builtin_is_function(v: LocalVal<'_>) -> bool {
	matches!(v, LocalVal::Func(_))
}
#[builtin]
pub fn builtin_is_null(v: LocalVal<'_>) -> bool {
	matches!(v, LocalVal::Null)
}
