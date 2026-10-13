use std::{borrow::Cow, fmt::Write, hint::black_box, ptr};

use jrsonnet_gc::{Scope, scope};

use crate::{
	Error, LocalVal, Result, ResultExt, bail, evaluate::ensure_sufficient_stack,
	in_description_frame,
};

pub trait ManifestFormat {
	fn manifest_buf<'s>(
		&self,
		s: &mut Scope<'s>,
		val: &LocalVal<'s>,
		buf: &mut String,
	) -> Result<()>;
	fn manifest<'s>(&self, s: &mut Scope<'s>, val: &LocalVal<'s>) -> Result<String> {
		let mut out = String::new();
		self.manifest_buf(s, val, &mut out)?;
		Ok(out)
	}
}
impl<T> ManifestFormat for Box<T>
where
	T: ManifestFormat + ?Sized,
{
	fn manifest_buf<'s>(
		&self,
		s: &mut Scope<'s>,
		val: &LocalVal<'s>,
		buf: &mut String,
	) -> Result<()> {
		let inner = &**self;
		inner.manifest_buf(s, val, buf)
	}
}
impl<T> ManifestFormat for &'_ T
where
	T: ManifestFormat + ?Sized,
{
	fn manifest_buf<'s>(
		&self,
		s: &mut Scope<'s>,
		val: &LocalVal<'s>,
		buf: &mut String,
	) -> Result<()> {
		let inner = &**self;
		inner.manifest_buf(s, val, buf)
	}
}

pub struct BlackBoxFormat;
impl ManifestFormat for BlackBoxFormat {
	#[allow(clippy::only_used_in_recursion)]
	fn manifest_buf<'s>(
		&self,
		s: &mut Scope<'s>,
		val: &LocalVal<'s>,
		buf: &mut String,
	) -> Result<()> {
		match val {
			LocalVal::Bool(v) => {
				black_box(v);
			}
			val @ LocalVal::Null => {
				black_box(val);
			}
			LocalVal::Str(str_value) => {
				black_box(format!("{str_value}"));
			}
			LocalVal::Num(num_value) => {
				black_box(num_value);
			}
			LocalVal::Arr(arr_value) => {
				for i in 0..arr_value.len32() {
					scope!(let c, s);
					let ele = arr_value.get32(c, i)?.expect("in bounds");
					self.manifest_buf(c, &ele, buf)?;
				}
			}
			LocalVal::Obj(obj_value) => {
				for name in obj_value.fields(
					s,
					#[cfg(feature = "exp-preserve-order")]
					true,
				) {
					scope!(let c, s);
					let value = obj_value
						.get(c, name.clone())?
						.expect("iterating over keys, field exists");
					black_box(name);
					self.manifest_buf(c, &value, buf)?;
				}
			}
			LocalVal::Func(func_val) => {
				black_box(func_val);
				bail!("tried to manifest function")
			}
			#[cfg(feature = "exp-bigint")]
			LocalVal::BigInt(n) => {
				black_box(n);
			}
		}
		Ok(())
	}
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum JsonFormatting {
	// Applied in manifestification
	Manifest,
	/// Used for std.manifestJson
	/// Empty array/objects extends to "[\n\n]" instead of "[ ]" as in manifest
	Std,
	/// No line breaks, used in `obj+''`
	ToString,
	/// Minified json
	Minify,
}

pub struct JsonFormat<'s> {
	padding: Cow<'s, str>,
	mtype: JsonFormatting,
	newline: &'s str,
	key_val_sep: &'s str,
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
	#[cfg(feature = "exp-bigint")]
	preserve_bigints: bool,
}

impl<'s> JsonFormat<'s> {
	// Minifying format
	pub fn minify(#[cfg(feature = "exp-preserve-order")] preserve_order: bool) -> Self {
		Self {
			padding: Cow::Borrowed(""),
			mtype: JsonFormatting::Minify,
			newline: "\n",
			key_val_sep: ":",
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
			#[cfg(feature = "exp-bigint")]
			preserve_bigints: false,
		}
	}
	/// Same format as std.toString, except does not keeps top-level string as-is
	/// To avoid confusion, the format is private in jrsonnet, use [`ToStringFormat`] instead
	const fn std_to_string_helper() -> Self {
		Self {
			padding: Cow::Borrowed(""),
			mtype: JsonFormatting::ToString,
			newline: "\n",
			key_val_sep: ": ",
			#[cfg(feature = "exp-preserve-order")]
			preserve_order: false,
			#[cfg(feature = "exp-bigint")]
			preserve_bigints: false,
		}
	}
	pub fn std_to_json(
		padding: String,
		newline: &'s str,
		key_val_sep: &'s str,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> Self {
		Self {
			padding: Cow::Owned(padding),
			mtype: JsonFormatting::Std,
			newline,
			key_val_sep,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
			#[cfg(feature = "exp-bigint")]
			preserve_bigints: false,
		}
	}
	// Same format as CLI manifestification
	pub fn cli(
		padding: usize,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> Self {
		if padding == 0 {
			return Self::minify(
				#[cfg(feature = "exp-preserve-order")]
				preserve_order,
			);
		}
		Self {
			padding: Cow::Owned(" ".repeat(padding)),
			mtype: JsonFormatting::Manifest,
			newline: "\n",
			key_val_sep: ": ",
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
			#[cfg(feature = "exp-bigint")]
			preserve_bigints: false,
		}
	}
	// Same format as CLI manifestification
	pub fn debug() -> Self {
		Self {
			padding: Cow::Borrowed("   "),
			mtype: JsonFormatting::Manifest,
			newline: "\n",
			key_val_sep: ": ",
			#[cfg(feature = "exp-preserve-order")]
			preserve_order: true,
			#[cfg(feature = "exp-bigint")]
			preserve_bigints: true,
		}
	}
}
impl Default for JsonFormat<'static> {
	fn default() -> Self {
		Self {
			padding: Cow::Borrowed("    "),
			mtype: JsonFormatting::Manifest,
			newline: "\n",
			key_val_sep: ": ",
			#[cfg(feature = "exp-preserve-order")]
			preserve_order: false,
			#[cfg(feature = "exp-bigint")]
			preserve_bigints: false,
		}
	}
}

pub fn manifest_json_ex<'s>(
	s: &mut Scope<'s>,
	val: &LocalVal<'s>,
	options: &JsonFormat<'_>,
) -> Result<String> {
	let mut out = String::new();
	manifest_json_ex_buf(s, val, &mut out, &mut String::new(), options)?;
	Ok(out)
}

#[allow(clippy::too_many_lines)]
fn manifest_json_ex_buf<'s>(
	s: &mut Scope<'s>,
	val: &LocalVal<'s>,
	buf: &mut String,
	cur_padding: &mut String,
	options: &JsonFormat<'_>,
) -> Result<()> {
	use JsonFormatting::*;

	let mtype = options.mtype;
	match val {
		LocalVal::Bool(v) => {
			if *v {
				buf.push_str("true");
			} else {
				buf.push_str("false");
			}
		}
		LocalVal::Null => buf.push_str("null"),
		LocalVal::Str(s) => {
			buf.reserve(2 + s.len());
			buf.push('"');
			s.chunks(&mut |c| {
				escape_string_json_buf_raw(c, buf);
			});
			buf.push('"');
		}
		LocalVal::Num(n) => write!(buf, "{n}").unwrap(),
		#[cfg(feature = "exp-bigint")]
		LocalVal::BigInt(n) => {
			if options.preserve_bigints {
				write!(buf, "{}", n.0).unwrap();
			} else {
				write!(buf, "{:?}", n.0.to_string()).unwrap();
			}
		}
		LocalVal::Arr(items) => ensure_sufficient_stack(|| {
			buf.push('[');

			let old_len = cur_padding.len();
			cur_padding.push_str(&options.padding);

			let mut had_items = false;
			for i in 0..items.len32() {
				had_items = true;
				scope!(let c, s);
				let item = items
					.get32(c, i)
					.with_description(|| format!("elem <{i}> evaluation"))?
					.expect("in bounds");

				if i != 0 {
					buf.push(',');
				}
				match mtype {
					Manifest | Std => {
						buf.push_str(options.newline);
						buf.push_str(cur_padding);
					}
					ToString if i != 0 => buf.push(' '),
					Minify | ToString => {}
				}

				in_description_frame(
					|| format!("elem <{i}> manifestification"),
					|| manifest_json_ex_buf(c, &item, buf, cur_padding, options),
				)?;
			}

			cur_padding.truncate(old_len);

			match mtype {
				Manifest | ToString if !had_items => {
					// Empty array as "[ ]"
					buf.push(' ');
				}
				Manifest => {
					buf.push_str(options.newline);
					buf.push_str(cur_padding);
				}
				Std => {
					if !had_items {
						// Stdlib formats empty array as "[\n\n]"
						buf.push_str(options.newline);
					}
					buf.push_str(options.newline);
					buf.push_str(cur_padding);
				}
				Minify | ToString => {}
			}

			buf.push(']');
			Ok::<_, Error>(())
		})?,
		LocalVal::Obj(obj) => ensure_sufficient_stack(|| {
			obj.run_assertions(s)?;
			buf.push('{');

			let old_len = cur_padding.len();
			cur_padding.push_str(&options.padding);

			let mut had_fields = false;
			for (i, key) in obj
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
				let value = obj
					.get(c, key.clone())
					.with_description(|| format!("field <{key}> evaluation"))?
					.expect("iterating over keys, field exists");

				if i != 0 {
					buf.push(',');
				}
				match mtype {
					Manifest | Std => {
						buf.push_str(options.newline);
						buf.push_str(cur_padding);
					}
					ToString if i != 0 => buf.push(' '),
					Minify | ToString => {}
				}

				escape_string_json_buf(&key, buf);
				buf.push_str(options.key_val_sep);
				in_description_frame(
					|| format!("field <{key}> manifestification"),
					|| manifest_json_ex_buf(c, &value, buf, cur_padding, options),
				)?;
			}

			cur_padding.truncate(old_len);

			match mtype {
				Manifest | ToString if !had_fields => {
					// Empty object as "{ }"
					buf.push(' ');
				}
				Manifest => {
					buf.push_str(options.newline);
					buf.push_str(cur_padding);
				}
				Std => {
					if !had_fields {
						// Stdlib formats empty object as "{\n\n}"
						buf.push_str(options.newline);
					}
					buf.push_str(options.newline);
					buf.push_str(cur_padding);
				}
				Minify | ToString => {}
			}

			buf.push('}');
			Ok::<_, Error>(())
		})?,
		LocalVal::Func(_) => bail!("tried to manifest function"),
	}
	Ok(())
}

impl ManifestFormat for JsonFormat<'_> {
	fn manifest_buf<'s>(
		&self,
		s: &mut Scope<'s>,
		val: &LocalVal<'s>,
		buf: &mut String,
	) -> Result<()> {
		manifest_json_ex_buf(s, val, buf, &mut String::new(), self)
	}
}

/// Same as [`JsonFormat`] with pre-set options, but top-level string is serialized as-is,
/// without quoting.
pub struct ToStringFormat;
impl ManifestFormat for ToStringFormat {
	fn manifest_buf<'s>(
		&self,
		s: &mut Scope<'s>,
		val: &LocalVal<'s>,
		out: &mut String,
	) -> Result<()> {
		const JSON_TO_STRING: JsonFormat = JsonFormat::std_to_string_helper();
		if let Some(str) = val.as_str() {
			str.into_flat_in(out);
			return Ok(());
		}
		#[cfg(feature = "exp-bigint")]
		if let Some(int) = val.as_bigint() {
			out.push_str(&int.to_str_radix(10));
			return Ok(());
		}
		JSON_TO_STRING.manifest_buf(s, val, out)
	}
}
pub struct StringFormat;
impl ManifestFormat for StringFormat {
	fn manifest_buf<'s>(
		&self,
		_s: &mut Scope<'s>,
		val: &LocalVal<'s>,
		out: &mut String,
	) -> Result<()> {
		let LocalVal::Str(s) = val else {
			bail!(
				"output should be string for string manifest format, got {}",
				val.value_type()
			)
		};
		write!(out, "{s}").unwrap();
		Ok(())
	}
}

pub struct YamlStreamFormat<I> {
	inner: I,
	c_document_end: bool,
	end_newline: bool,
}
impl<I> YamlStreamFormat<I> {
	pub fn std_yaml_stream(inner: I, c_document_end: bool) -> Self {
		Self {
			inner,
			c_document_end,
			// Stdlib format always inserts useless newline at the end
			end_newline: true,
		}
	}
	pub fn cli(inner: I) -> Self {
		Self {
			inner,
			c_document_end: true,
			end_newline: false,
		}
	}
}
impl<I: ManifestFormat> ManifestFormat for YamlStreamFormat<I> {
	fn manifest_buf<'s>(
		&self,
		s: &mut Scope<'s>,
		val: &LocalVal<'s>,
		out: &mut String,
	) -> Result<()> {
		let LocalVal::Arr(arr) = val else {
			bail!(
				"output should be array for yaml stream format, got {}",
				val.value_type()
			)
		};
		for i in 0..arr.len32() {
			if i != 0 {
				out.push('\n');
			}
			scope!(let c, s);
			let v = arr
				.get32(c, i)
				.with_description(|| format!("elem <{i}> evaluation"))?
				.expect("in bounds");
			out.push_str("---\n");
			in_description_frame(
				|| format!("elem <{i}> manifestification"),
				|| self.inner.manifest_buf(c, &v, out),
			)?;
		}
		if self.c_document_end {
			out.push('\n');
			out.push_str("...");
		}
		if self.end_newline {
			out.push('\n');
		}
		Ok(())
	}
}

pub fn escape_string_json(s: &str) -> String {
	let mut buf = String::new();
	escape_string_json_buf(s, &mut buf);
	buf
}

// Json string encoding was borrowed from https://github.com/serde-rs/json

const BB: u8 = b'b'; // \x08
const TT: u8 = b't'; // \x09
const NN: u8 = b'n'; // \x0A
const FF: u8 = b'f'; // \x0C
const RR: u8 = b'r'; // \x0D
const QU: u8 = b'"'; // \x22
const BS: u8 = b'\\'; // \x5C
const UU: u8 = b'u'; // \x00...\x1F except the ones above
const __: u8 = 0;

// Lookup table of escape sequences. A value of b'x' at index i means that byte
// i is escaped as "\x" in JSON. A value of 0 means that byte i is not escaped.
static ESCAPE: [u8; 256] = [
	//   1   2   3   4   5   6   7   8   9   A   B   C   D   E   F
	UU, UU, UU, UU, UU, UU, UU, UU, BB, TT, NN, UU, FF, RR, UU, UU, // 0
	UU, UU, UU, UU, UU, UU, UU, UU, UU, UU, UU, UU, UU, UU, UU, UU, // 1
	__, __, QU, __, __, __, __, __, __, __, __, __, __, __, __, __, // 2
	__, __, __, __, __, __, __, __, __, __, __, __, __, __, __, __, // 3
	__, __, __, __, __, __, __, __, __, __, __, __, __, __, __, __, // 4
	__, __, __, __, __, __, __, __, __, __, __, __, BS, __, __, __, // 5
	__, __, __, __, __, __, __, __, __, __, __, __, __, __, __, __, // 6
	__, __, __, __, __, __, __, __, __, __, __, __, __, __, __, __, // 7
	__, __, __, __, __, __, __, __, __, __, __, __, __, __, __, __, // 8
	__, __, __, __, __, __, __, __, __, __, __, __, __, __, __, __, // 9
	__, __, __, __, __, __, __, __, __, __, __, __, __, __, __, __, // A
	__, __, __, __, __, __, __, __, __, __, __, __, __, __, __, __, // B
	__, __, __, __, __, __, __, __, __, __, __, __, __, __, __, __, // C
	__, __, __, __, __, __, __, __, __, __, __, __, __, __, __, __, // D
	__, __, __, __, __, __, __, __, __, __, __, __, __, __, __, __, // E
	__, __, __, __, __, __, __, __, __, __, __, __, __, __, __, __, // F
];

pub fn escape_string_json_buf(value: &str, buf: &mut String) {
	buf.reserve_exact(value.len() + 2);
	buf.push('"');
	escape_string_json_buf_raw(value, buf);
	buf.push('"');
}

fn escape_string_json_buf_raw(value: &str, buf: &mut String) {
	// Safety: we only write correct utf-8 in this function
	let buf: &mut Vec<u8> = unsafe { &mut *ptr::from_mut(buf).cast::<Vec<u8>>() };
	let bytes = value.as_bytes();

	let mut start = 0;

	for (i, &byte) in bytes.iter().enumerate() {
		let escape = ESCAPE[byte as usize];
		if escape == __ {
			continue;
		}

		if start < i {
			buf.extend_from_slice(&bytes[start..i]);
		}
		start = i + 1;

		match escape {
			self::BB | self::TT | self::NN | self::FF | self::RR | self::QU | self::BS => {
				buf.extend_from_slice(&[b'\\', escape]);
			}
			self::UU => {
				static HEX_DIGITS: [u8; 16] = *b"0123456789abcdef";
				let bytes = &[
					b'\\',
					b'u',
					b'0',
					b'0',
					HEX_DIGITS[(byte >> 4) as usize],
					HEX_DIGITS[(byte & 0xF) as usize],
				];
				buf.extend_from_slice(bytes);
			}
			_ => unreachable!(),
		}
	}

	if start == bytes.len() {
		return;
	}

	buf.extend_from_slice(&bytes[start..]);
}
