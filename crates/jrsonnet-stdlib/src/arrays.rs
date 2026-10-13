#![allow(non_snake_case)]

use jrsonnet_evaluator::{
	Either, LocalObj, LocalObjBuilder, LocalVal, Result, ResultExt, Thunk, bail, error,
	function::{FoldKind, NativeFn, builtin},
	manifest::{ManifestFormat as _, ToStringFormat},
	typed::{BoundedUsize, Either2, FromUntyped},
	val::{IndexableVal, LocalArr, LoopVar, equals},
};
use jrsonnet_gc::{IStr, Scope, scope};

pub fn eval_on_empty<'s>(s: &mut Scope<'s>, on_empty: Option<Thunk<'s>>) -> Result<LocalVal<'s>> {
	if let Some(on_empty) = on_empty {
		on_empty.evaluate(s)
	} else {
		bail!("expected non-empty array")
	}
}

#[builtin]
pub fn builtin_make_array<'s>(
	s: &mut Scope<'s>,
	sz: u32,
	func: NativeFn!((u32,) -> LocalVal<'s>),
) -> Result<LocalArr<'s>> {
	if sz == 0 {
		return Ok(LocalArr::empty(s));
	}
	// Try eager evaluation: call func(i) immediately for each element.
	'eager: {
		let mut out = Vec::with_capacity(sz as usize);
		for i in 0..sz {
			match func.call(s, i) {
				Ok(v) => out.push(v),
				Err(_) => break 'eager,
			}
		}
		return Ok(LocalArr::eager(s, out));
	}
	Ok(LocalArr::make(s, sz, func))
}

#[builtin]
pub fn builtin_repeat<'s>(
	s: &mut Scope<'s>,
	what: Either![IStr, LocalArr<'s>],
	count: u32,
) -> Result<LocalVal<'s>> {
	Ok(match what {
		Either2::A(str) => LocalVal::string(str.repeat(count as usize)),
		Either2::B(arr) => LocalVal::Arr(
			LocalArr::repeated(s, arr, count).ok_or_else(|| error!("repeated length overflow"))?,
		),
	})
}

#[builtin]
pub fn builtin_slice<'s>(
	s: &mut Scope<'s>,
	indexable: IndexableVal<'s>,
	index: Option<Option<i32>>,
	end: Option<Option<i32>>,
	step: Option<Option<BoundedUsize<1, { i32::MAX as usize }>>>,
) -> Result<LocalVal<'s>> {
	indexable
		.slice32(s, index.flatten(), end.flatten(), step.flatten())
		.map(LocalVal::from)
}

#[builtin]
pub fn builtin_map<'s>(
	s: &mut Scope<'s>,
	func: NativeFn!((LocalVal<'s>) -> LocalVal<'s>),
	arr: IndexableVal<'s>,
) -> LocalArr<'s> {
	let arr = arr.to_array(s);
	arr.map(s, func)
}

#[builtin]
pub fn builtin_map_with_index<'s>(
	s: &mut Scope<'s>,
	func: NativeFn!((u32, LocalVal<'s>) -> LocalVal<'s>),
	arr: IndexableVal<'s>,
) -> LocalArr<'s> {
	let arr = arr.to_array(s);
	arr.map_with_index(s, func)
}

#[builtin]
pub fn builtin_map_with_key<'s>(
	s: &mut Scope<'s>,
	func: NativeFn!((IStr, LocalVal<'s>) -> LocalVal<'s>),
	obj: LocalObj<'s>,
) -> Result<LocalObj<'s>> {
	let mut out = LocalObjBuilder::new();
	for k in obj.fields(
		s,
		// Makes sense mapped object should be ordered the same way, should not break anything when the output is not ordered (the default).
		// The thrown error might be different, but jsonnet
		// does not specify the evaluation order.
		#[cfg(feature = "exp-preserve-order")]
		true,
	) {
		let v = obj
			.get(s, k.clone())?
			.expect("iterating over keys, field exists");
		let mapped = func.call(s, k.clone(), v)?;
		out.field(k).value(mapped);
	}
	Ok(out.build(s))
}

#[builtin]
pub fn builtin_flatmap<'s>(
	s: &mut Scope<'s>,
	func: NativeFn!((Either![String, LocalVal<'s>]) -> LocalVal<'s>),
	arr: IndexableVal<'s>,
) -> Result<IndexableVal<'s>> {
	use std::fmt::Write;
	match arr {
		IndexableVal::Str(str) => {
			let mut out = String::new();
			for c in str.chars() {
				scope!(let c_s, s);
				match func.call(c_s, Either2::A(c.to_string()))? {
					LocalVal::Str(o) => write!(out, "{o}").unwrap(),
					LocalVal::Null => {}
					_ => bail!("in std.join all items should be strings"),
				}
			}
			Ok(IndexableVal::Str(out.into()))
		}
		IndexableVal::Arr(a) => {
			let mut out = Vec::new();
			for i in 0..a.len32() {
				let el = a.get32(s, i)?.expect("in bounds");
				match func.call(s, Either2::B(el))? {
					LocalVal::Arr(o) => {
						for j in 0..o.len32() {
							out.push(o.get32(s, j)?.expect("in bounds"));
						}
					}
					LocalVal::Null => {}
					_ => bail!("in std.join all items should be arrays"),
				}
			}
			Ok(IndexableVal::Arr(LocalArr::eager(s, out)))
		}
	}
}

type FilterFunc<'s> = NativeFn!((Thunk<'s>) -> bool);

#[builtin]
pub fn builtin_filter<'s>(
	s: &mut Scope<'s>,
	func: FilterFunc<'s>,
	arr: LocalArr<'s>,
) -> Result<LocalArr<'s>> {
	arr.filter(s, func)
}

#[builtin]
pub fn builtin_filter_map<'s>(
	s: &mut Scope<'s>,
	filter_func: FilterFunc<'s>,
	map_func: NativeFn!((LocalVal<'s>) -> LocalVal<'s>),
	arr: LocalArr<'s>,
) -> Result<LocalArr<'s>> {
	Ok(arr.filter(s, filter_func)?.map(s, map_func))
}

#[builtin]
pub fn builtin_foldl<'s>(
	s: &mut Scope<'s>,
	func: NativeFn!((LocalVal<'s>, Either![LocalVal<'s>, char]) -> LocalVal<'s>),
	arr: Either![LocalArr<'s>, IStr],
	init: LocalVal<'s>,
) -> Result<LocalVal<'s>> {
	if let (LocalVal::Str(init), Either2::A(arr)) = (&init, &arr)
		&& let Some(folder) = func.func().as_folder(FoldKind::Left)
	{
		let mut buf = String::new();
		init.into_flat_in(&mut buf);
		for i in 0..arr.len32() {
			scope!(let c, s);
			let item = arr.get_lazy32(c, i).expect("in bounds");
			let v = folder.eval(c, item)?;
			ToStringFormat.manifest_buf(c, &v, &mut buf)?;
		}
		return Ok(LocalVal::string(buf));
	}

	let acc = LoopVar::new(s, init);
	match arr {
		Either2::A(arr) => {
			for i in 0..arr.len32() {
				scope!(let c, s);
				let item = arr.get32(c, i)?.expect("in bounds");
				let cur = acc.get(c);
				let next = func.call(c, cur, Either2::A(item))?;
				acc.set(next);
			}
		}
		Either2::B(arr) => {
			for ch in arr.chars() {
				scope!(let c, s);
				let cur = acc.get(c);
				let next = func.call(c, cur, Either2::B(ch))?;
				acc.set(next);
			}
		}
	}
	Ok(acc.get(s))
}

#[builtin]
pub fn builtin_foldr<'s>(
	s: &mut Scope<'s>,
	func: NativeFn!((Either![LocalVal<'s>, char], LocalVal<'s>) -> LocalVal<'s>),
	arr: Either![LocalArr<'s>, IStr],
	init: LocalVal<'s>,
) -> Result<LocalVal<'s>> {
	if let (LocalVal::Str(init), Either2::A(arr)) = (&init, &arr)
		&& let Some(folder) = func.func().as_folder(FoldKind::Right)
	{
		let mut buf = String::new();
		for i in 0..arr.len32() {
			scope!(let c, s);
			let item = arr.get_lazy32(c, i).expect("in bounds");
			let v = folder.eval(c, item)?;
			ToStringFormat.manifest_buf(c, &v, &mut buf)?;
		}
		init.into_flat_in(&mut buf);
		return Ok(LocalVal::string(buf));
	}

	let acc = LoopVar::new(s, init);
	match arr {
		Either2::A(arr) => {
			for i in (0..arr.len32()).rev() {
				scope!(let c, s);
				let item = arr.get32(c, i)?.expect("in bounds");
				let cur = acc.get(c);
				let next = func.call(c, Either2::A(item), cur)?;
				acc.set(next);
			}
		}
		Either2::B(arr) => {
			for ch in arr.chars().rev() {
				scope!(let c, s);
				let cur = acc.get(c);
				let next = func.call(c, Either2::B(ch), cur)?;
				acc.set(next);
			}
		}
	}
	Ok(acc.get(s))
}

#[builtin]
pub fn builtin_range<'s>(s: &mut Scope<'s>, from: i32, to: i32) -> Result<LocalArr<'s>> {
	if to < from {
		return Ok(LocalArr::empty(s));
	}
	Ok(LocalArr::range_inclusive(s, from, to))
}

#[builtin]
pub fn builtin_join<'s>(
	s: &mut Scope<'s>,
	sep: IndexableVal<'s>,
	arr: LocalArr<'s>,
) -> Result<IndexableVal<'s>> {
	use std::fmt::Write;
	Ok(match sep {
		IndexableVal::Arr(joiner_items) => {
			let mut out = Vec::new();

			let mut first = true;
			for i in 0..arr.len32() {
				let item = arr.get32(s, i)?.expect("in bounds");
				if let LocalVal::Arr(items) = item {
					if !first {
						out.reserve(joiner_items.len());
						// TODO: extend
						for j in 0..joiner_items.len32() {
							out.push(joiner_items.get32(s, j)?.expect("in bounds"));
						}
					}
					first = false;
					out.reserve(items.len());
					for j in 0..items.len32() {
						out.push(items.get32(s, j)?.expect("in bounds"));
					}
				} else if matches!(item, LocalVal::Null) {
				} else {
					bail!("in std.join all items should be arrays");
				}
			}

			IndexableVal::Arr(LocalArr::eager(s, out))
		}
		IndexableVal::Str(sep) => {
			let mut out = String::new();

			let mut first = true;
			for i in 0..arr.len32() {
				scope!(let c, s);
				let item = arr.get32(c, i)?.expect("in bounds");
				if let LocalVal::Str(item) = item {
					if !first {
						out += &sep;
					}
					first = false;
					write!(out, "{item}").unwrap();
				} else if matches!(item, LocalVal::Null) {
				} else {
					bail!("in std.join all items should be strings");
				}
			}

			IndexableVal::Str(out.into())
		}
	})
}

#[builtin]
pub fn builtin_lines<'s>(s: &mut Scope<'s>, arr: LocalArr<'s>) -> Result<IndexableVal<'s>> {
	let trailing = LocalArr::eager(s, vec![LocalVal::string("")]);
	let arr = LocalArr::extended(s, arr, trailing).ok_or_else(|| error!("array is too large"))?;
	builtin_join(s, IndexableVal::Str("\n".into()), arr)
}

#[builtin]
pub fn builtin_resolve_path(f: String, r: String) -> String {
	let Some(pos) = f.rfind('/') else {
		return r;
	};
	format!("{}{}", &f[..=pos], r)
}

pub fn deep_join_inner<'s>(
	s: &mut Scope<'s>,
	out: &mut String,
	arr: IndexableVal<'s>,
) -> Result<()> {
	use std::fmt::Write;
	match arr {
		IndexableVal::Str(str) => write!(out, "{str}").expect("no error"),
		IndexableVal::Arr(arr) => {
			for i in 0..arr.len32() {
				scope!(let c, s);
				let ele = arr.get32(c, i)?.expect("in bounds");
				let indexable = IndexableVal::from_untyped(c, ele)?;
				deep_join_inner(c, out, indexable)?;
			}
		}
	}
	Ok(())
}

#[builtin]
pub fn builtin_deep_join<'s>(s: &mut Scope<'s>, arr: IndexableVal<'s>) -> Result<String> {
	let mut out = String::new();
	deep_join_inner(s, &mut out, arr)?;
	Ok(out)
}

#[builtin]
pub fn builtin_reverse<'s>(s: &mut Scope<'s>, arr: LocalArr<'s>) -> LocalArr<'s> {
	arr.reversed(s)
}

fn any_all<'s>(s: &mut Scope<'s>, arr: LocalArr<'s>, stop_on: bool) -> Result<bool> {
	for i in 0..arr.len32() {
		scope!(let c, s);
		let v = arr.get32(c, i)?.expect("in bounds");
		if bool::from_untyped(c, v)? == stop_on {
			return Ok(stop_on);
		}
	}
	Ok(!stop_on)
}

#[builtin]
pub fn builtin_any<'s>(s: &mut Scope<'s>, arr: LocalArr<'s>) -> Result<bool> {
	any_all(s, arr, true)
}

#[builtin]
pub fn builtin_all<'s>(s: &mut Scope<'s>, arr: LocalArr<'s>) -> Result<bool> {
	any_all(s, arr, false)
}

fn elem_equals<'s>(s: &mut Scope<'s>, arr: LocalArr<'s>, i: u32, x: &LocalVal<'s>) -> Result<bool> {
	scope!(let c, s);
	let item = arr.get32(c, i)?.expect("in bounds");
	equals(c, &item, x)
}

#[builtin]
pub fn builtin_member<'s>(
	s: &mut Scope<'s>,
	arr: IndexableVal<'s>,
	x: LocalVal<'s>,
) -> Result<bool> {
	match arr {
		IndexableVal::Str(str) => {
			let x: IStr = IStr::from_untyped(s, x)?;
			Ok(!x.is_empty() && str.contains(&*x))
		}
		IndexableVal::Arr(a) => {
			for i in 0..a.len32() {
				if elem_equals(s, a, i, &x)? {
					return Ok(true);
				}
			}
			Ok(false)
		}
	}
}

#[builtin]
pub fn builtin_find<'s>(
	s: &mut Scope<'s>,
	value: LocalVal<'s>,
	arr: LocalArr<'s>,
) -> Result<Vec<usize>> {
	let mut out = Vec::new();
	for i in 0..arr.len32() {
		if elem_equals(s, arr, i, &value)? {
			out.push(i as usize);
		}
	}
	Ok(out)
}

#[builtin]
pub fn builtin_contains<'s>(
	s: &mut Scope<'s>,
	arr: IndexableVal<'s>,
	elem: LocalVal<'s>,
) -> Result<bool> {
	builtin_member(s, arr, elem)
}

#[builtin]
pub fn builtin_count<'s>(s: &mut Scope<'s>, arr: LocalArr<'s>, x: LocalVal<'s>) -> Result<usize> {
	let mut count = 0;
	for i in 0..arr.len32() {
		if elem_equals(s, arr, i, &x)? {
			count += 1;
		}
	}
	Ok(count)
}

#[builtin]
pub fn builtin_avg<'s>(
	s: &mut Scope<'s>,
	arr: Vec<f64>,
	onEmpty: Option<Thunk<'s>>,
) -> Result<LocalVal<'s>> {
	if arr.is_empty() {
		return eval_on_empty(s, onEmpty);
	}
	#[expect(
		clippy::cast_precision_loss,
		reason = "array sizes are bounded to i32 len"
	)]
	Ok(LocalVal::try_num(
		arr.iter().sum::<f64>() / (arr.len() as f64),
	)?)
}

#[builtin]
pub fn builtin_remove_at<'s>(
	s: &mut Scope<'s>,
	arr: LocalArr<'s>,
	at: i32,
) -> Result<LocalArr<'s>> {
	let newArrLeft = arr.slice32(s, None, Some(at), None);
	let newArrRight = arr.slice32(s, Some(at + 1), None, None);

	LocalArr::extended(s, newArrLeft, newArrRight).ok_or_else(|| error!("array is too large"))
}

#[builtin]
pub fn builtin_remove<'s>(
	s: &mut Scope<'s>,
	arr: LocalArr<'s>,
	elem: LocalVal<'s>,
) -> Result<LocalArr<'s>> {
	for index in 0..arr.len32() {
		if elem_equals(s, arr, index, &elem)? {
			#[expect(
				clippy::cast_possible_wrap,
				reason = "array sizes are bounded to i32 len"
			)]
			return builtin_remove_at(s, arr, index as i32);
		}
	}
	Ok(arr)
}

#[builtin]
pub fn builtin_flatten_arrays<'s>(
	s: &mut Scope<'s>,
	arrs: Vec<LocalArr<'s>>,
) -> Result<LocalArr<'s>> {
	pub fn flatten_inner<'s>(s: &mut Scope<'s>, values: &[LocalArr<'s>]) -> Result<LocalArr<'s>> {
		if values.len() == 1 {
			return Ok(values[0]);
		} else if values.len() == 2 {
			return LocalArr::extended(s, values[0], values[1])
				.ok_or_else(|| error!("array is too large"));
		}
		let (a, b) = values.split_at(values.len() / 2);
		let a = flatten_inner(s, a)?;
		let b = flatten_inner(s, b)?;
		LocalArr::extended(s, a, b).ok_or_else(|| error!("array is too large"))
	}
	if arrs.is_empty() {
		return Ok(LocalArr::empty(s));
	} else if arrs.len() == 1 {
		return Ok(arrs.into_iter().next().expect("single"));
	}
	flatten_inner(s, &arrs)
}

#[builtin]
pub fn builtin_flatten_deep_array<'s>(
	s: &mut Scope<'s>,
	value: LocalVal<'s>,
) -> Result<Vec<LocalVal<'s>>> {
	fn process<'s>(
		s: &mut Scope<'s>,
		value: LocalVal<'s>,
		out: &mut Vec<LocalVal<'s>>,
	) -> Result<()> {
		match value {
			LocalVal::Arr(arr) => {
				for i in 0..arr.len32() {
					let ele = arr.get32(s, i)?.expect("in bounds");
					process(s, ele, out)?;
				}
			}
			_ => out.push(value),
		}
		Ok(())
	}
	let mut out = Vec::new();
	process(s, value, &mut out)?;
	Ok(out)
}

#[builtin]
pub fn builtin_prune<'s>(
	s: &mut Scope<'s>,
	a: LocalVal<'s>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Result<LocalVal<'s>> {
	fn is_content(s: &Scope<'_>, val: &LocalVal<'_>) -> bool {
		match val {
			LocalVal::Null => false,
			LocalVal::Arr(a) => !a.is_empty(),
			LocalVal::Obj(o) => !o.is_empty(s),
			_ => true,
		}
	}
	Ok(match a {
		LocalVal::Arr(a) => {
			let mut out = Vec::new();
			for i in 0..a.len32() {
				let ele = a
					.get32(s, i)
					.map(|v| v.expect("in bounds"))
					.and_then(|v| {
						builtin_prune(
							s,
							v,
							#[cfg(feature = "exp-preserve-order")]
							preserve_order,
						)
					})
					.with_description(|| format!("elem <{i}> pruning"))?;
				if is_content(s, &ele) {
					out.push(ele);
				}
			}
			LocalVal::Arr(LocalArr::eager(s, out))
		}
		LocalVal::Obj(o) => {
			let mut out = LocalObjBuilder::new();
			for name in o.fields(
				s,
				#[cfg(feature = "exp-preserve-order")]
				preserve_order,
			) {
				let value = o
					.get(s, name.clone())
					.map(|v| v.expect("iterating over keys, field exists"))
					.and_then(|v| {
						builtin_prune(
							s,
							v,
							#[cfg(feature = "exp-preserve-order")]
							preserve_order,
						)
					})
					.with_description(|| format!("field <{name}> pruning"))?;
				if !is_content(s, &value) {
					continue;
				}
				out.field(name).value(value);
			}
			LocalVal::Obj(out.build(s))
		}
		_ => a,
	})
}
