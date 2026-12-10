use std::collections::BTreeSet;

use jrsonnet_evaluator::{
	Either, LocalObj, LocalObjBuilder, LocalVal, ResultExt, Thunk, bail,
	error::{ErrorKind::*, Result},
	function::{CallLocation, LocalFunc, builtin},
	manifest::JsonFormat,
	typed::{Either2, Either4},
	val::{LocalArr, equals},
};
use jrsonnet_gc::{IStr, Member, RootClone as _, Scope, scope};

use crate::HeapSettings;

#[builtin]
pub fn builtin_length<'s>(
	s: &Scope<'s>,
	x: Either![
		jrsonnet_evaluator::val::StrValue<'s>,
		LocalArr<'s>,
		LocalObj<'s>,
		LocalFunc<'s>
	],
) -> u32 {
	use Either4::*;
	match x {
		A(x) => u32::try_from(x.cow_str().chars().count()).expect("4g limit"),
		B(x) => x.len32(),
		C(x) => x.len32(s),
		D(f) => f.params_len32(),
	}
}

#[builtin]
pub fn builtin_get<'s>(
	s: &mut Scope<'s>,
	o: LocalObj<'s>,
	f: IStr,
	default: Option<Thunk<'s>>,
	#[default(true)] inc_hidden: bool,
) -> Result<LocalVal<'s>> {
	let do_default = move |s: &mut Scope<'s>| {
		let Some(default) = default else {
			return Ok(LocalVal::Null);
		};
		default.evaluate(s)
	};
	// Happy path for invisible fields
	if !inc_hidden && !o.has_field_ex(s, f.clone(), false) {
		return do_default(s);
	}
	let Some(v) = o.get(s, f)? else {
		return do_default(s);
	};
	Ok(v)
}

#[builtin(fields(
	settings: Member<HeapSettings>,
))]
pub fn builtin_ext_var<'s>(
	this: &builtin_ext_var,
	s: &mut Scope<'s>,
	x: IStr,
) -> Result<LocalVal<'s>> {
	let var = this
		.settings
		.get(s)
		.ext_vars
		.get(&x, s)
		.ok_or_else(|| UndefinedExternalVariable(x))?
		.root(s);
	var.evaluate_tailstrict(s)
}

#[builtin(fields(
	settings: Member<HeapSettings>,
))]
pub fn builtin_native<'s>(this: &builtin_native, s: &mut Scope<'s>, x: IStr) -> LocalVal<'s> {
	this.settings
		.get(s)
		.ext_natives
		.get(&x, s)
		.unwrap_or(LocalVal::Null)
}

#[builtin(fields(
	settings: Member<HeapSettings>,
))]
pub fn builtin_trace<'s>(
	this: &builtin_trace,
	s: &mut Scope<'s>,
	loc: CallLocation,
	str: LocalVal<'s>,
	rest: Option<Thunk<'s>>,
) -> Result<LocalVal<'s>> {
	let message = match &str {
		LocalVal::Str(s) => s.clone().into_flat(),
		LocalVal::Func(f) => format!("{f:?}").into(),
		v => v.manifest(s, JsonFormat::debug())?.into(),
	};
	this.settings.get(s).trace_printer.print_trace(loc, message);
	rest.map_or_else(|| Ok(str), |rest| rest.evaluate(s))
}

fn arr_prefix_equals<'s>(
	s: &mut Scope<'s>,
	a: LocalArr<'s>,
	a_offset: u32,
	b: LocalArr<'s>,
) -> Result<bool> {
	for i in 0..b.len32() {
		scope!(let c, s);
		let a = a.get32(c, a_offset + i)?.expect("in bounds");
		let b = b.get32(c, i)?.expect("in bounds");
		if !equals(c, &a, &b)? {
			return Ok(false);
		}
	}
	Ok(true)
}

#[allow(clippy::comparison_chain)]
#[builtin]
pub fn builtin_starts_with<'s>(
	s: &mut Scope<'s>,
	a: Either![IStr, LocalArr<'s>],
	b: Either![IStr, LocalArr<'s>],
) -> Result<bool> {
	Ok(match (a, b) {
		(Either2::A(a), Either2::A(b)) => a.starts_with(b.as_str()),
		(Either2::B(a), Either2::B(b)) => {
			if b.len() > a.len() {
				return Ok(false);
			} else if b.len() == a.len() {
				return equals(s, &LocalVal::Arr(a), &LocalVal::Arr(b));
			}
			arr_prefix_equals(s, a, 0, b)?
		}
		_ => bail!("both arguments should be of the same type"),
	})
}

#[allow(clippy::comparison_chain)]
#[builtin]
pub fn builtin_ends_with<'s>(
	s: &mut Scope<'s>,
	a: Either![IStr, LocalArr<'s>],
	b: Either![IStr, LocalArr<'s>],
) -> Result<bool> {
	Ok(match (a, b) {
		(Either2::A(a), Either2::A(b)) => a.ends_with(b.as_str()),
		(Either2::B(a), Either2::B(b)) => {
			if b.len() > a.len() {
				return Ok(false);
			} else if b.len() == a.len() {
				return equals(s, &LocalVal::Arr(a), &LocalVal::Arr(b));
			}
			arr_prefix_equals(s, a, a.len32() - b.len32(), b)?
		}
		_ => bail!("both arguments should be of the same type"),
	})
}

#[builtin]
pub fn builtin_assert_equal<'s>(
	s: &mut Scope<'s>,
	a: LocalVal<'s>,
	b: LocalVal<'s>,
) -> Result<bool> {
	if equals(s, &a, &b)? {
		return Ok(true);
	}
	// TODO: Use debug output format
	let format = JsonFormat::std_to_json(
		"  ".to_owned(),
		"\n",
		": ",
		#[cfg(feature = "exp-preserve-order")]
		true,
	);
	let a = if let Some(a) = a.as_str() {
		format!("<A>\n{a}\n</A>")
	} else {
		a.manifest(s, &format)
			.description("<a> manifestification")?
	};
	let b = if let Some(b) = b.as_str() {
		format!("<B>\n{b}\n</B>")
	} else {
		b.manifest(s, &format)
			.description("<b> manifestification")?
	};
	bail!("assertion failed: A != B\nA: {a}\nB: {b}")
}

#[builtin]
pub fn builtin_merge_patch<'s>(
	s: &mut Scope<'s>,
	target: LocalVal<'s>,
	patch: LocalVal<'s>,
) -> Result<LocalVal<'s>> {
	let Some(patch) = patch.as_obj() else {
		return Ok(patch);
	};
	let target = target.as_obj().unwrap_or_else(|| LocalObj::empty(s));
	let target_fields = target
		.fields(
			s,
			// FIXME: Makes no sense to preserve order for BTreeSet, it would be better to use IndexSet here?
			// But IndexSet won't allow fast ordered union...
			// // Makes sense to preserve source ordering where possible.
			// // May affect evaluation order, but it is not specified by jsonnet spec.
			// #[cfg(feature = "exp-preserve-order")]
			// true,
			#[cfg(feature = "exp-preserve-order")]
			false,
		)
		.into_iter()
		.collect::<BTreeSet<IStr>>();
	let patch_fields = patch
		.fields(
			s,
			// No need to look at the patch field order, I think?
			// New fields (that will be appended at the end) will be alphabeticaly-ordered,
			// but it is fine for jsonpatch, I don't think people write jsonpatch in jsonnet,
			// when they can use mixins.
			#[cfg(feature = "exp-preserve-order")]
			false,
		)
		.into_iter()
		.collect::<BTreeSet<IStr>>();

	let mut out = LocalObjBuilder::new();
	for field in target_fields.union(&patch_fields) {
		let Some(field_patch) = patch.get(s, field.clone())? else {
			// All lazy fields might be unified into a single filtered object core instead of creating a thunk per, but this implementation is good enough.
			let target_field = target.get_lazy(s, field.clone()).expect(
				"we're iterating over fields union, if field is missing in patch - it exists in target",
			);
			out.field(field.clone()).thunk(target_field);
			continue;
		};
		if matches!(field_patch, LocalVal::Null) {
			continue;
		}
		let field_target = target.get(s, field.clone())?.unwrap_or(LocalVal::Null);
		let value = builtin_merge_patch(s, field_target, field_patch)?;
		out.field(field.clone()).value(value);
	}
	Ok(out.build(s).into())
}
