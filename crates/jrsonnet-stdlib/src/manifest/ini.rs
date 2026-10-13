use std::collections::BTreeMap;

use jrsonnet_evaluator::{
	LocalObj, LocalVal, Result, ResultExt,
	manifest::{ManifestFormat, ToStringFormat},
	typed::{FromUntyped, Typed},
};
use jrsonnet_gc::{IStr, Scope, scope};

pub struct IniFormat {
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
	final_newline: bool,
}

impl IniFormat {
	pub fn std(#[cfg(feature = "exp-preserve-order")] preserve_order: bool) -> Self {
		Self {
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
			final_newline: true,
		}
	}
	pub fn cli(#[cfg(feature = "exp-preserve-order")] preserve_order: bool) -> Self {
		Self {
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
			final_newline: false,
		}
	}
}

impl ManifestFormat for IniFormat {
	fn manifest_buf<'s>(
		&self,
		s: &mut Scope<'s>,
		val: &LocalVal<'s>,
		buf: &mut String,
	) -> Result<()> {
		let obj = IniObj::from_untyped(s, val.clone()).description("ini object structure")?;
		manifest_ini_obj(s, self, obj, buf)
	}
}

fn manifest_ini_body<'s>(
	s: &mut Scope<'s>,
	#[cfg(feature = "exp-preserve-order")] format: &IniFormat,
	body: LocalObj<'s>,
	out: &mut String,
) -> Result<()> {
	for (i, key) in body
		.fields(
			s,
			#[cfg(feature = "exp-preserve-order")]
			format.preserve_order,
		)
		.into_iter()
		.enumerate()
	{
		if i != 0 || !out.is_empty() {
			out.push('\n');
		}
		scope!(let c, s);
		manifest_ini_field(c, body, &key, out)?;
	}
	Ok(())
}

fn manifest_ini_field<'s>(
	s: &mut Scope<'s>,
	body: LocalObj<'s>,
	key: &IStr,
	out: &mut String,
) -> Result<()> {
	let value = body
		.get(s, key.clone())
		.with_description(|| format!("field <{key}> evaluation"))?
		.expect("iterating over keys, field exists");
	let manifest_desc = || format!("field <{key}> manifestification");
	if let Some(arr) = value.as_arr() {
		for i in 0..arr.len32() {
			if i != 0 {
				out.push('\n');
			}
			let ele = arr
				.get32(s, i)
				.with_description(|| format!("elem <{i}> evaluation"))
				.with_description(manifest_desc)?
				.expect("in bounds");
			out.push_str(key);
			out.push_str(" = ");
			ToStringFormat
				.manifest_buf(s, &ele, out)
				.with_description(manifest_desc)?;
		}
	} else {
		out.push_str(key);
		out.push_str(" = ");
		ToStringFormat
			.manifest_buf(s, &value, out)
			.with_description(manifest_desc)?;
	}
	Ok(())
}

#[derive(Typed, FromUntyped)]
struct IniObj<'s> {
	main: Option<LocalObj<'s>>,
	// TODO: Preserve section order?
	sections: BTreeMap<IStr, LocalObj<'s>>,
}

fn manifest_ini_obj<'s>(
	s: &mut Scope<'s>,
	format: &IniFormat,
	obj: IniObj<'s>,
	out: &mut String,
) -> Result<()> {
	if let Some(main) = obj.main {
		manifest_ini_body(
			s,
			#[cfg(feature = "exp-preserve-order")]
			format,
			main,
			out,
		)
		.description("<main> manifestification")?;
	}
	for (i, (section, val)) in obj.sections.into_iter().enumerate() {
		if i != 0 || !out.is_empty() {
			out.push('\n');
		}
		out.push('[');
		out.push_str(&section);
		out.push(']');
		manifest_ini_body(
			s,
			#[cfg(feature = "exp-preserve-order")]
			format,
			val,
			out,
		)
		.with_description(|| format!("<{section}> section manifestification"))?;
	}
	if format.final_newline {
		out.push('\n');
	}
	Ok(())
}
