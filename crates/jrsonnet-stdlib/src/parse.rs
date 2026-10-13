use std::fmt;

use jrsonnet_evaluator::{
	LocalObjBuilder, LocalVal, NumValue, Result, ValSeed, error, function::builtin, val::LocalArr,
};
use jrsonnet_gc::{IBytes, IStr, Scope};
use serde::{
	Deserialize, Deserializer,
	de::{self, DeserializeSeed as _, MapAccess, SeqAccess, Visitor},
};
use serde_saphyr::options;

#[builtin]
pub fn builtin_parse_json<'s>(s: &mut Scope<'s>, str: IStr) -> Result<LocalVal<'s>> {
	let mut de = serde_json::Deserializer::from_str(&str);
	let value = ValSeed(s)
		.deserialize(&mut de)
		.and_then(|v| de.end().map(|()| v))
		.map_err(|e| error!("failed to parse json: {e}"))?;
	Ok(value)
}

enum PlainVal {
	Null,
	Bool(bool),
	Num(NumValue),
	Str(String),
	Bytes(Vec<u8>),
	Arr(Vec<PlainVal>),
	Obj(Vec<(String, PlainVal)>),
}

impl PlainVal {
	fn into_val<'s>(self, s: &mut Scope<'s>) -> LocalVal<'s> {
		match self {
			Self::Null => LocalVal::Null,
			Self::Bool(v) => LocalVal::Bool(v),
			Self::Num(n) => LocalVal::Num(n),
			Self::Str(v) => LocalVal::string(v),
			Self::Bytes(v) => LocalVal::Arr(LocalArr::new(s, IBytes::from(v.as_slice()))),
			Self::Arr(items) => {
				let items = items.into_iter().map(|v| v.into_val(s)).collect();
				LocalVal::Arr(LocalArr::eager(s, items))
			}
			Self::Obj(fields) => {
				let mut out = LocalObjBuilder::with_capacity(fields.len());
				for (k, v) in fields {
					// Jsonnet ignores duplicate keys
					let v = v.into_val(s);
					out.field(k).value(v);
				}
				LocalVal::Obj(out.build(s))
			}
		}
	}
}

impl<'de> Deserialize<'de> for PlainVal {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		struct PlainVisitor;
		impl<'de> Visitor<'de> for PlainVisitor {
			type Value = PlainVal;

			fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
				write!(formatter, "any valid jsonnet value")
			}
			fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
				Ok(PlainVal::Bool(v))
			}
			fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
				Ok(PlainVal::Num(NumValue::new(v).ok_or_else(|| {
					E::custom("only finite numbers are supported")
				})?))
			}
			fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
				#[expect(
					clippy::cast_precision_loss,
					reason = "this is how it works with stdlib functions"
				)]
				Ok(PlainVal::Num(NumValue::new(v as f64).expect("no overflow")))
			}
			fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
				#[expect(
					clippy::cast_precision_loss,
					reason = "this is how it works with stdlib functions"
				)]
				Ok(PlainVal::Num(NumValue::new(v as f64).expect("no overflow")))
			}
			fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
				Ok(PlainVal::Str(v.to_owned()))
			}
			fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
				Ok(PlainVal::Bytes(v.to_vec()))
			}
			fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
				Ok(PlainVal::Null)
			}
			fn visit_some<D: Deserializer<'de>>(
				self,
				deserializer: D,
			) -> Result<Self::Value, D::Error> {
				deserializer.deserialize_any(self)
			}
			fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
				Ok(PlainVal::Null)
			}
			fn visit_newtype_struct<D: Deserializer<'de>>(
				self,
				deserializer: D,
			) -> Result<Self::Value, D::Error> {
				deserializer.deserialize_any(self)
			}
			fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
				let mut out = seq.size_hint().map_or_else(Vec::new, Vec::with_capacity);
				while let Some(v) = seq.next_element()? {
					out.push(v);
				}
				Ok(PlainVal::Arr(out))
			}
			fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
				let mut out = map.size_hint().map_or_else(Vec::new, Vec::with_capacity);
				while let Some(entry) = map.next_entry::<String, PlainVal>()? {
					out.push(entry);
				}
				Ok(PlainVal::Obj(out))
			}
		}
		deserializer.deserialize_any(PlainVisitor)
	}
}

#[builtin]
pub fn builtin_parse_yaml<'s>(s: &mut Scope<'s>, str: IStr) -> Result<LocalVal<'s>> {
	let needs_synthetic_null = str.trim_end().ends_with("\n---");

	let mut out = serde_saphyr::from_multiple_with_options::<PlainVal>(
		&str,
		options! {
			// Golang/C++ compat
			legacy_octal_numbers: true,
			// Disable budget limits - we trust the YAML input
			budget: None,
		},
	)
	.map_err(|e| error!("failed to parse yaml: {e}"))?;

	// saphyr and other yaml implementations disagree on how to handle an empty document in multi-document stream.
	// Saphyr only considers document started after anything is emitted after the document delimiter
	if needs_synthetic_null {
		out.push(PlainVal::Null);
	}

	Ok(if out.is_empty() {
		LocalVal::Null
	} else if out.len() == 1 {
		out.into_iter().next().unwrap().into_val(s)
	} else {
		let items = out.into_iter().map(|v| v.into_val(s)).collect();
		LocalVal::Arr(LocalArr::eager(s, items))
	})
}
