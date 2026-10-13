use std::borrow::Cow;

use jrsonnet_evaluator::{
	Error, LocalObj, LocalVal, Result, ResultExt, bail, ensure_sufficient_stack,
	in_description_frame,
	manifest::{ManifestFormat, escape_string_json_buf},
	val::LocalArr,
};
use jrsonnet_gc::{IStr, Scope, scope};

pub struct TomlFormat<'s> {
	/// Padding before fields, i.e
	/// ```toml
	/// [a]
	///   b = 1
	/// ## <- this
	/// ```
	padding: Cow<'s, str>,
	/// Do not emit sections for objects, consisting only from sections:
	/// ```toml
	/// # false
	/// [a]
	/// [a.b]
	///
	/// # true
	/// [a.b]
	/// ```
	skip_empty_sections: bool,
	/// If true - then order of fields is preserved as written,
	/// instead of sorting alphabetically
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
}
impl TomlFormat<'_> {
	pub fn cli(
		padding: usize,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> Self {
		let padding = " ".repeat(padding);
		Self {
			padding: Cow::Owned(padding),
			skip_empty_sections: true,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		}
	}
	pub fn std_to_toml(
		padding: String,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> Self {
		Self {
			padding: Cow::Owned(padding),
			skip_empty_sections: false,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		}
	}
}

fn bare_allowed(s: &str) -> bool {
	s.bytes()
		.all(|c| matches!(c, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn escape_key_toml_buf(key: &str, buf: &mut String) {
	if bare_allowed(key) {
		buf.push_str(key);
	} else {
		escape_string_json_buf(key, buf);
	}
}

fn is_section<'s>(s: &mut Scope<'s>, val: &LocalVal<'s>) -> Result<bool> {
	Ok(match val {
		LocalVal::Arr(a) => {
			if a.is_empty() {
				return Ok(false);
			}
			for i in 0..a.len32() {
				scope!(let c, s);
				if !matches!(a.get32(c, i)?, Some(LocalVal::Obj(_))) {
					return Ok(false);
				}
			}
			true
		}
		LocalVal::Obj(_) => true,
		_ => false,
	})
}

fn manifest_value<'s>(
	s: &mut Scope<'s>,
	val: &LocalVal<'s>,
	inline: bool,
	buf: &mut String,
	cur_padding: &str,
	options: &TomlFormat<'_>,
) -> Result<()> {
	use std::fmt::Write;
	match val {
		LocalVal::Bool(true) => buf.push_str("true"),
		LocalVal::Bool(false) => buf.push_str("false"),
		LocalVal::Str(str) => {
			escape_string_json_buf(&str.clone().into_flat(), buf);
		}
		LocalVal::Num(n) => write!(buf, "{n}").unwrap(),
		#[cfg(feature = "exp-bigint")]
		LocalVal::BigInt(n) => write!(buf, "{}", n.0).unwrap(),
		LocalVal::Arr(a) => ensure_sufficient_stack(|| {
			buf.push('[');

			let mut had_items = false;
			for i in 0..a.len32() {
				had_items = true;
				scope!(let c, s);
				let e = a
					.get32(c, i)
					.with_description(|| format!("elem <{i}> evaluation"))?
					.expect("in bounds");

				if i != 0 {
					buf.push(',');
				}
				if inline {
					buf.push(' ');
				} else {
					buf.push('\n');
					buf.push_str(cur_padding);
					buf.push_str(&options.padding);
				}

				in_description_frame(
					|| format!("elem <{i}> manifestification"),
					|| manifest_value(c, &e, true, buf, "", options),
				)?;
			}

			if !had_items {
			} else if inline {
				buf.push(' ');
			} else {
				buf.push('\n');
				buf.push_str(cur_padding);
			}
			buf.push(']');
			Ok::<_, Error>(())
		})?,
		LocalVal::Obj(o) => ensure_sufficient_stack(|| {
			o.run_assertions(s)?;
			buf.push('{');

			let mut had_fields = false;
			for (i, k) in o
				.fields(
					s,
					#[cfg(feature = "exp-preserve-order")]
					options.preserve_order,
				)
				.into_iter()
				.enumerate()
			{
				had_fields = true;
				scope!(let c, s);
				let v = o
					.get(c, k.clone())
					.with_description(|| format!("field <{k}> evaluation"))?
					.expect("iterating over keys, field exists");

				if i != 0 {
					buf.push(',');
				}
				buf.push(' ');

				escape_key_toml_buf(&k, buf);
				buf.push_str(" = ");
				in_description_frame(
					|| format!("field <{k}> manifestification"),
					|| manifest_value(c, &v, true, buf, "", options),
				)?;
			}

			if had_fields {
				buf.push(' ');
			}

			buf.push('}');
			Ok::<_, Error>(())
		})?,
		LocalVal::Null => {
			bail!("tried to manifest null")
		}
		LocalVal::Func(_) => {
			bail!("tried to manifest function")
		}
	}
	Ok(())
}

fn manifest_table_internal<'s>(
	s: &mut Scope<'s>,
	obj: LocalObj<'s>,
	path: &mut Vec<IStr>,
	buf: &mut String,
	cur_padding: &mut String,
	options: &TomlFormat<'_>,
) -> Result<()> {
	let mut sections = Vec::new();
	let mut first = true;
	for key in obj.fields(
		s,
		#[cfg(feature = "exp-preserve-order")]
		options.preserve_order,
	) {
		let value = obj
			.get(s, key.clone())
			.with_description(|| format!("field <{key}> evaluation"))?
			.expect("iterating over keys, field exists");
		if is_section(s, &value)? {
			sections.push((key, value));
		} else {
			if !first {
				buf.push('\n');
			}
			first = false;
			buf.push_str(cur_padding);
			escape_key_toml_buf(&key, buf);
			buf.push_str(" = ");
			in_description_frame(
				|| format!("table <{key}> manifestification"),
				|| manifest_value(s, &value, false, buf, cur_padding, options),
			)?;
		}
	}
	for (k, v) in sections {
		if !first {
			buf.push_str("\n\n");
		}
		first = false;
		path.push(k.clone());
		ensure_sufficient_stack(|| {
			in_description_frame(
				|| format!("section <{k}> manifestification"),
				|| match v {
					LocalVal::Obj(obj) => manifest_table(s, obj, path, buf, cur_padding, options),
					LocalVal::Arr(arr) => {
						manifest_table_array(s, arr, path, buf, cur_padding, options)
					}
					_ => unreachable!("iterating over sections"),
				},
			)
		})?;
		path.pop();
	}
	Ok(())
}

fn manifest_table<'s>(
	s: &mut Scope<'s>,
	obj: LocalObj<'s>,
	path: &mut Vec<IStr>,
	buf: &mut String,
	cur_padding: &mut String,
	options: &TomlFormat<'_>,
) -> Result<()> {
	if options.skip_empty_sections && !obj.is_empty(s) && all_sections(s, obj)? {
		manifest_table_internal(s, obj, path, buf, cur_padding, options)?;
		return Ok(());
	}
	buf.push_str(cur_padding);
	buf.push('[');
	for (i, k) in path.iter().enumerate() {
		if i != 0 {
			buf.push('.');
		}
		escape_key_toml_buf(k, buf);
	}
	buf.push(']');
	if obj.is_empty(s) {
		return Ok(());
	}
	buf.push('\n');
	let prev_len = cur_padding.len();
	cur_padding.push_str(&options.padding);
	manifest_table_internal(s, obj, path, buf, cur_padding, options)?;
	cur_padding.truncate(prev_len);
	Ok(())
}
fn all_sections<'s>(s: &mut Scope<'s>, obj: LocalObj<'s>) -> Result<bool> {
	for key in obj.fields(
		s,
		#[cfg(feature = "exp-preserve-order")]
		false,
	) {
		scope!(let c, s);
		let v = obj.get(c, key)?.expect("iterating over keys, field exists");
		if !is_section(c, &v)? {
			return Ok(false);
		}
	}
	Ok(true)
}
fn manifest_table_array<'s>(
	s: &mut Scope<'s>,
	arr: LocalArr<'s>,
	path: &mut Vec<IStr>,
	buf: &mut String,
	cur_padding: &mut String,
	options: &TomlFormat<'_>,
) -> Result<()> {
	let mut formatted_path = String::new();
	{
		formatted_path.push_str(cur_padding);
		formatted_path.push_str("[[");
		for (i, k) in path.iter().enumerate() {
			if i != 0 {
				formatted_path.push('.');
			}
			escape_key_toml_buf(k, &mut formatted_path);
		}
		formatted_path.push_str("]]");
	}
	let prev_len = cur_padding.len();
	cur_padding.push_str(&options.padding);
	for i in 0..arr.len32() {
		let obj = arr
			.get32(s, i)
			.expect("already tested")
			.expect("in bounds")
			.as_obj()
			.expect("already tested");
		if i != 0 {
			buf.push_str("\n\n");
		}
		buf.push_str(&formatted_path);
		if obj.is_empty(s) {
			continue;
		}
		buf.push('\n');
		manifest_table_internal(s, obj, path, buf, cur_padding, options)?;
	}
	cur_padding.truncate(prev_len);
	Ok(())
}

impl ManifestFormat for TomlFormat<'_> {
	fn manifest_buf<'s>(
		&self,
		s: &mut Scope<'s>,
		val: &LocalVal<'s>,
		buf: &mut String,
	) -> jrsonnet_evaluator::Result<()> {
		match val {
			LocalVal::Obj(obj) => {
				manifest_table_internal(s, *obj, &mut Vec::new(), buf, &mut String::new(), self)
			}
			_ => bail!("toml body should be object"),
		}
	}
}
