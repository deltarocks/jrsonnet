#![allow(non_snake_case)]

use std::cmp::Ordering;

use jrsonnet_evaluator::{
	Error, LocalVal, Result, Thunk, bail,
	function::builtin,
	val::{LocalArr, equals},
};
use jrsonnet_gc::{Scope, scope};

use crate::{eval_on_empty, keyf::KeyF};

#[derive(Copy, Clone)]
enum SortKeyType {
	Number,
	String,
	Unspecialized,
	Unknown,
}

fn get_sort_type<'s, T>(
	values: &[T],
	key_getter: impl Fn(&T) -> &LocalVal<'s>,
) -> Result<SortKeyType> {
	let mut sort_type = SortKeyType::Unknown;
	for i in values {
		let i = key_getter(i);
		match (i, sort_type) {
			(LocalVal::Str(_), SortKeyType::Unknown) => sort_type = SortKeyType::String,
			(LocalVal::Num(_), SortKeyType::Unknown) => sort_type = SortKeyType::Number,
			(LocalVal::Str(_), SortKeyType::String) | (LocalVal::Num(_), SortKeyType::Number) => {}
			(LocalVal::Str(_) | LocalVal::Num(_), _) => {
				bail!("sort elements should have the same types")
			}
			(_, _) => return Ok(SortKeyType::Unspecialized),
		}
	}
	Ok(sort_type)
}

fn compare<'s>(
	s: &mut Scope<'s>,
	err: &mut Option<Error>,
	a: &LocalVal<'s>,
	b: &LocalVal<'s>,
) -> Ordering {
	scope!(let c, s);
	match LocalVal::try_cmp(c, a, b) {
		Ok(ord) => ord,
		Err(e) if err.is_none() => {
			let _ = err.insert(e);
			Ordering::Equal
		}
		Err(_) => Ordering::Equal,
	}
}

fn sort_identity<'s>(
	s: &mut Scope<'s>,
	mut values: Vec<LocalVal<'s>>,
) -> Result<Vec<LocalVal<'s>>> {
	// Fast path, identity key getter
	let sort_type = get_sort_type(&values, |k| k)?;
	match sort_type {
		SortKeyType::Number => values.sort_unstable_by_key(|v| match v {
			LocalVal::Num(n) => *n,
			_ => unreachable!(),
		}),
		SortKeyType::String => values.sort_unstable_by_key(|v| match v {
			LocalVal::Str(s) => s.clone(),
			_ => unreachable!(),
		}),
		SortKeyType::Unknown | SortKeyType::Unspecialized => {
			let mut err = None;
			// evaluate_compare_op will never return equal on types, which are different from
			// jsonnet perspective
			values.sort_unstable_by(|a, b| compare(s, &mut err, a, b));
			if let Some(err) = err {
				return Err(err);
			}
		}
	}
	Ok(values)
}

fn sort_keyf<'s>(
	s: &mut Scope<'s>,
	values: LocalArr<'s>,
	keyf: &KeyF<'s>,
) -> Result<Vec<Thunk<'s>>> {
	// Slow path, user provided key getter
	let mut vk = Vec::with_capacity(values.len());
	for i in 0..values.len32() {
		let value = values.get_lazy32(s, i).expect("in bounds");
		let key = keyf.eval(s, value.clone())?;
		vk.push((value, key));
	}
	let sort_type = get_sort_type(&vk, |v| &v.1)?;
	match sort_type {
		SortKeyType::Number => vk.sort_by_key(|v| match v.1 {
			LocalVal::Num(n) => n,
			_ => unreachable!(),
		}),
		SortKeyType::String => vk.sort_by_key(|v| match &v.1 {
			LocalVal::Str(s) => s.clone(),
			_ => unreachable!(),
		}),
		SortKeyType::Unknown | SortKeyType::Unspecialized => {
			let mut err = None;
			// evaluate_compare_op will never return equal on types, which are different from
			// jsonnet perspective
			vk.sort_by(|(_a, ak), (_b, bk)| compare(s, &mut err, ak, bk));
			if let Some(err) = err {
				return Err(err);
			}
		}
	}
	Ok(vk.into_iter().map(|v| v.0).collect())
}

fn collect_eager<'s>(s: &mut Scope<'s>, arr: LocalArr<'s>) -> Result<Vec<LocalVal<'s>>> {
	let mut out = Vec::with_capacity(arr.len());
	for i in 0..arr.len32() {
		out.push(arr.get32(s, i)?.expect("in bounds"));
	}
	Ok(out)
}

/// * `key_getter` - None, if identity sort required
pub fn sort<'s>(
	s: &mut Scope<'s>,
	values: LocalArr<'s>,
	key_getter: &KeyF<'s>,
) -> Result<LocalArr<'s>> {
	if values.len() <= 1 {
		return Ok(values);
	}
	if key_getter.is_identity() {
		let values = collect_eager(s, values)?;
		let sorted = sort_identity(s, values)?;
		Ok(LocalArr::eager(s, sorted))
	} else {
		let sorted = sort_keyf(s, values, key_getter)?;
		Ok(LocalArr::lazy(s, sorted))
	}
}

#[builtin]
pub fn builtin_sort<'s>(
	s: &mut Scope<'s>,
	arr: LocalArr<'s>,
	#[default] keyF: KeyF<'s>,
) -> Result<LocalArr<'s>> {
	super::sort::sort(s, arr, &keyF)
}

fn val_equals<'s>(s: &mut Scope<'s>, a: &LocalVal<'s>, b: &LocalVal<'s>) -> Result<bool> {
	scope!(let c, s);
	equals(c, a, b)
}

fn uniq_identity<'s>(s: &mut Scope<'s>, arr: Vec<LocalVal<'s>>) -> Result<Vec<LocalVal<'s>>> {
	let mut out = Vec::new();
	let mut last = arr[0].clone();
	out.push(last.clone());
	for next in arr.into_iter().skip(1) {
		if !val_equals(s, &last, &next)? {
			out.push(next.clone());
		}
		last = next;
	}
	Ok(out)
}

fn uniq_keyf<'s>(s: &mut Scope<'s>, arr: LocalArr<'s>, keyf: &KeyF<'s>) -> Result<Vec<Thunk<'s>>> {
	let mut out = Vec::new();
	let last_value = arr.get_lazy32(s, 0).unwrap();
	let mut last_key = keyf.eval(s, last_value.clone())?;
	out.push(last_value);

	for i in 1..arr.len32() {
		let next = arr.get_lazy32(s, i).expect("in bounds");
		let next_key = keyf.eval(s, next.clone())?;
		if !val_equals(s, &last_key, &next_key)? {
			out.push(next.clone());
		}
		last_key = next_key;
	}
	Ok(out)
}

#[builtin]
#[allow(non_snake_case)]
pub fn builtin_uniq<'s>(
	s: &mut Scope<'s>,
	arr: LocalArr<'s>,
	#[default] keyF: KeyF<'s>,
) -> Result<LocalArr<'s>> {
	if arr.len() <= 1 {
		return Ok(arr);
	}
	if keyF.is_identity() {
		let values = collect_eager(s, arr)?;
		let values = uniq_identity(s, values)?;
		Ok(LocalArr::eager(s, values))
	} else {
		let values = uniq_keyf(s, arr, &keyF)?;
		Ok(LocalArr::lazy(s, values))
	}
}

#[builtin]
#[allow(non_snake_case)]
pub fn builtin_set<'s>(
	s: &mut Scope<'s>,
	arr: LocalArr<'s>,
	#[default] keyF: KeyF<'s>,
) -> Result<LocalArr<'s>> {
	if arr.len() <= 1 {
		return Ok(arr);
	}
	if keyF.is_identity() {
		let arr = collect_eager(s, arr)?;
		let arr = sort_identity(s, arr)?;
		let arr = uniq_identity(s, arr)?;
		Ok(LocalArr::eager(s, arr))
	} else {
		let arr = sort_keyf(s, arr, &keyF)?;
		let arr = LocalArr::lazy(s, arr);
		let arr = uniq_keyf(s, arr, &keyF)?;
		Ok(LocalArr::lazy(s, arr))
	}
}

fn array_top1<'s>(
	s: &mut Scope<'s>,
	arr: LocalArr<'s>,
	keyf: &KeyF<'s>,
	ordering: Ordering,
) -> Result<LocalVal<'s>> {
	let mut min = arr.get32(s, 0)?.expect("not empty");
	let mut min_key = keyf.eval(s, Thunk::evaluated(min.clone()))?;
	for i in 1..arr.len32() {
		let cur = arr.get32(s, i)?.expect("in bounds");
		let cur_key = keyf.eval(s, Thunk::evaluated(cur.clone()))?;
		if LocalVal::try_cmp(s, &cur_key, &min_key)? == ordering {
			min = cur;
			min_key = cur_key;
		}
	}
	Ok(min)
}

#[builtin]
pub fn builtin_min_array<'s>(
	s: &mut Scope<'s>,
	arr: LocalArr<'s>,
	#[default] keyF: KeyF<'s>,
	onEmpty: Option<Thunk<'s>>,
) -> Result<LocalVal<'s>> {
	if arr.is_empty() {
		return eval_on_empty(s, onEmpty);
	}
	array_top1(s, arr, &keyF, Ordering::Less)
}
#[builtin]
pub fn builtin_max_array<'s>(
	s: &mut Scope<'s>,
	arr: LocalArr<'s>,
	#[default] keyF: KeyF<'s>,
	onEmpty: Option<Thunk<'s>>,
) -> Result<LocalVal<'s>> {
	if arr.is_empty() {
		return eval_on_empty(s, onEmpty);
	}
	array_top1(s, arr, &keyF, Ordering::Greater)
}
