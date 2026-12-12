use std::cmp::Ordering;

use jrsonnet_evaluator::{LocalVal, Result, function::builtin, val::LocalArr};
use jrsonnet_gc::Scope;

#[builtin]
#[allow(non_snake_case)]
pub fn builtin___compare<'s>(s: &mut Scope<'s>, v1: LocalVal<'s>, v2: LocalVal<'s>) -> Result<i32> {
	Ok(match LocalVal::try_cmp(s, &v1, &v2)? {
		Ordering::Less => -1,
		Ordering::Equal => 0,
		Ordering::Greater => 1,
	})
}

#[builtin]
#[allow(non_snake_case)]
pub fn builtin___compare_array<'s>(
	s: &mut Scope<'s>,
	arr1: LocalArr<'s>,
	arr2: LocalArr<'s>,
) -> Result<i32> {
	builtin___compare(s, LocalVal::Arr(arr1), LocalVal::Arr(arr2))
}

macro_rules! arr_comp {
	($name:ident, $operator:expr) => {
		#[builtin]
		#[allow(non_snake_case)]
		pub fn $name<'s>(
			s: &mut Scope<'s>,
			arr1: LocalArr<'s>,
			arr2: LocalArr<'s>,
		) -> Result<bool> {
			let ordering = LocalVal::try_cmp(s, &LocalVal::Arr(arr1), &LocalVal::Arr(arr2))?;
			Ok($operator.contains(&ordering))
		}
	};
}
arr_comp!(builtin___array_less, [Ordering::Less]);
arr_comp!(builtin___array_greater, [Ordering::Greater]);
arr_comp!(
	builtin___array_less_or_equal,
	[Ordering::Less, Ordering::Equal]
);
arr_comp!(
	builtin___array_greater_or_equal,
	[Ordering::Greater, Ordering::Equal]
);
