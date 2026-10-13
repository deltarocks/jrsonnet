use std::{borrow::Cow, cell::RefCell};

use jrsonnet_gc::{IBytes, IStr, Scope, scope};
use jrsonnet_ir::NumValue;
use serde::{
	Serialize, Serializer,
	de::{self, DeserializeSeed, Visitor},
	ser::{
		Error, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
		SerializeTupleStruct, SerializeTupleVariant,
	},
};

use crate::{
	Error as JrError, LocalObj, LocalObjBuilder, LocalVal, Result, arr::LocalArr, error,
	in_description_frame,
};

pub struct ValSeed<'a, 's>(pub &'a mut Scope<'s>);

impl<'de, 's> DeserializeSeed<'de> for ValSeed<'_, 's> {
	type Value = LocalVal<'s>;

	#[allow(clippy::too_many_lines)]
	fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		struct ValVisitor<'a, 's>(&'a mut Scope<'s>);

		// macro_rules! visit_num {
		// 	($($method:ident => $ty:ty),* $(,)?) => {$(
		// 		fn $method<E>(self, v: $ty) -> Result<Self::Value, E>
		// 		where
		// 			E: serde::de::Error,
		// 		{
		// 			Ok(LocalVal::Num(f64::from(v)))
		// 		}
		// 	)*};
		// }

		impl<'de, 's> Visitor<'de> for ValVisitor<'_, 's> {
			type Value = LocalVal<'s>;

			fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E>
			where
				E: de::Error,
			{
				Ok(LocalVal::Bool(v))
			}
			fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E>
			where
				E: de::Error,
			{
				Ok(LocalVal::Num(NumValue::new(v).ok_or_else(|| {
					E::custom("only finite numbers are supported")
				})?))
			}
			fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
			where
				E: de::Error,
			{
				Ok(LocalVal::string(v))
			}

			// visit_num! {
			// 	visit_i8 => i8,
			// 	visit_i16 => i16,
			// 	visit_i32 => i32,
			// 	visit_u8 => u8,
			// 	visit_u16 => u16,
			// 	visit_u32 => u32,
			// }
			fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E>
			where
				E: de::Error,
			{
				#[expect(
					clippy::cast_precision_loss,
					reason = "this is how it works with stdlib functions"
				)]
				Ok(LocalVal::Num(NumValue::new(v as f64).expect("no overflow")))
			}
			fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E>
			where
				E: de::Error,
			{
				#[expect(
					clippy::cast_precision_loss,
					reason = "this is how it works with stdlib functions"
				)]
				Ok(LocalVal::Num(NumValue::new(v as f64).expect("no overflow")))
			}

			fn visit_bytes<E>(self, v: &[u8]) -> Result<Self::Value, E>
			where
				E: de::Error,
			{
				Ok(LocalVal::Arr(LocalArr::new(self.0, IBytes::from(v))))
			}

			fn visit_none<E>(self) -> Result<Self::Value, E>
			where
				E: de::Error,
			{
				Ok(LocalVal::Null)
			}
			fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
			where
				D: serde::Deserializer<'de>,
			{
				deserializer.deserialize_any(self)
			}

			fn visit_unit<E>(self) -> Result<Self::Value, E>
			where
				E: de::Error,
			{
				Ok(LocalVal::Null)
			}

			fn visit_newtype_struct<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
			where
				D: serde::Deserializer<'de>,
			{
				deserializer.deserialize_any(self)
			}

			fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
			where
				A: de::SeqAccess<'de>,
			{
				let mut out = seq.size_hint().map_or_else(Vec::new, Vec::with_capacity);

				while let Some(val) = seq.next_element_seed(ValSeed(&mut *self.0))? {
					out.push(val);
				}

				Ok(LocalVal::Arr(LocalArr::eager(self.0, out)))
			}

			fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
			where
				A: de::MapAccess<'de>,
			{
				let mut out = map
					.size_hint()
					.map_or_else(LocalObjBuilder::new, LocalObjBuilder::with_capacity);

				while let Some(k) = map.next_key::<Cow<'de, str>>()? {
					let v = map.next_value_seed(ValSeed(&mut *self.0))?;
					// Jsonnet ignores duplicate keys
					out.field(k).value(v);
				}

				Ok(LocalVal::Obj(out.build(self.0)))
			}

			fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
				write!(formatter, "any valid jsonnet value")
			}
		}
		deserializer.deserialize_any(ValVisitor(self.0))
	}
}

pub struct SerializeVal<'a, 'b, 's> {
	scope: &'a RefCell<&'b mut Scope<'s>>,
	val: &'a LocalVal<'s>,
}

impl<'s> LocalVal<'s> {
	pub fn serialize_with<S: Serializer>(
		&self,
		s: &mut Scope<'s>,
		serializer: S,
	) -> Result<S::Ok, S::Error> {
		let scope = RefCell::new(s);
		SerializeVal {
			scope: &scope,
			val: self,
		}
		.serialize(serializer)
	}
}

fn serialize_nested<'s, T, E>(
	s: &mut Scope<'s>,
	val: &LocalVal<'s>,
	f: impl FnOnce(&SerializeVal<'_, '_, 's>) -> Result<T, E>,
) -> Result<T, E> {
	let scope = RefCell::new(s);
	f(&SerializeVal { scope: &scope, val })
}

impl Serialize for SerializeVal<'_, '_, '_> {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		let mut scope = self.scope.borrow_mut();
		let s: &mut Scope<'_> = &mut scope;
		match self.val {
			LocalVal::Bool(v) => serializer.serialize_bool(*v),
			LocalVal::Null => serializer.serialize_none(),
			LocalVal::Str(s) => serializer.serialize_str(&s.clone().into_flat()),
			LocalVal::Num(n) => {
				let n = n.get();
				if n.fract() == 0.0 {
					#[expect(
						clippy::cast_possible_truncation,
						reason = "no correct implementation is possible here; expected"
					)]
					let n = n as i64;
					serializer.serialize_i64(n)
				} else {
					serializer.serialize_f64(n)
				}
			}
			#[cfg(feature = "exp-bigint")]
			LocalVal::BigInt(b) => b.0.serialize(serializer),
			LocalVal::Arr(arr) => {
				let mut seq = serializer.serialize_seq(Some(arr.len()))?;
				for i in 0..arr.len32() {
					let mut serde_error = None;
					scope!(let c, s);
					in_description_frame(
						|| format!("array index [{i}]"),
						|| {
							let e = arr.get32(c, i)?.expect("in bounds");
							if let Err(e) = serialize_nested(c, &e, |e| seq.serialize_element(e)) {
								serde_error = Some(e);
							}
							Ok(())
						},
					)
					.map_err(|e| S::Error::custom(e.to_string()))?;
					if let Some(e) = serde_error {
						return Err(e);
					}
				}
				seq.end()
			}
			LocalVal::Obj(obj) => {
				let mut map = serializer.serialize_map(Some(obj.len32(s) as usize))?;
				for field in obj.fields(
					s,
					#[cfg(feature = "exp-preserve-order")]
					true,
				) {
					let mut serde_error = None;
					// TODO: rewrite using try{} after stabilization
					scope!(let c, s);
					in_description_frame(
						|| format!("object field {field:?}"),
						|| {
							let v = obj
								.get(c, field.clone())?
								.expect("iterating over keys, field exists");
							if let Err(e) =
								serialize_nested(c, &v, |v| map.serialize_entry(field.as_str(), v))
							{
								serde_error = Some(e);
							}
							Ok(())
						},
					)
					.map_err(|e| S::Error::custom(e.to_string()))?;
					if let Some(e) = serde_error {
						return Err(e);
					}
				}
				map.end()
			}
			LocalVal::Func(_) => Err(S::Error::custom("tried to manifest function")),
		}
	}
}

struct IntoVecValSerializer<'a, 's> {
	s: &'a mut Scope<'s>,
	variant: Option<IStr>,
	data: Vec<LocalVal<'s>>,
}
impl<'a, 's> IntoVecValSerializer<'a, 's> {
	fn new(s: &'a mut Scope<'s>) -> Self {
		Self {
			s,
			variant: None,
			data: Vec::new(),
		}
	}
	fn with_capacity(s: &'a mut Scope<'s>, capacity: usize) -> Self {
		Self {
			s,
			variant: None,
			data: Vec::with_capacity(capacity),
		}
	}
	fn variant_with_capacity(
		s: &'a mut Scope<'s>,
		variant: impl Into<IStr>,
		capacity: usize,
	) -> Self {
		Self {
			s,
			variant: Some(variant.into()),
			data: Vec::with_capacity(capacity),
		}
	}
}
impl<'s> SerializeSeq for IntoVecValSerializer<'_, 's> {
	type Ok = LocalVal<'s>;
	type Error = JrError;

	fn serialize_element<T>(&mut self, value: &T) -> Result<()>
	where
		T: ?Sized + Serialize,
	{
		let value = value.serialize(IntoValSerializer(self.s))?;
		self.data.push(value);
		Ok(())
	}

	fn end(self) -> Result<LocalVal<'s>> {
		let inner = LocalVal::Arr(LocalArr::eager(self.s, self.data));
		if let Some(variant) = self.variant {
			let mut out = LocalObj::builder_with_capacity(1);
			out.field(variant).value(inner);
			Ok(LocalVal::Obj(out.build(self.s)))
		} else {
			Ok(inner)
		}
	}
}
impl<'s> SerializeTuple for IntoVecValSerializer<'_, 's> {
	type Ok = LocalVal<'s>;
	type Error = JrError;

	fn serialize_element<T>(&mut self, value: &T) -> Result<()>
	where
		T: ?Sized + Serialize,
	{
		SerializeSeq::serialize_element(self, value)
	}

	fn end(self) -> Result<LocalVal<'s>> {
		SerializeSeq::end(self)
	}
}
impl<'s> SerializeTupleVariant for IntoVecValSerializer<'_, 's> {
	type Ok = LocalVal<'s>;
	type Error = JrError;

	fn serialize_field<T>(&mut self, value: &T) -> Result<()>
	where
		T: ?Sized + Serialize,
	{
		SerializeSeq::serialize_element(self, value)
	}

	fn end(self) -> Result<LocalVal<'s>> {
		SerializeSeq::end(self)
	}
}
impl<'s> SerializeTupleStruct for IntoVecValSerializer<'_, 's> {
	type Ok = LocalVal<'s>;
	type Error = JrError;

	fn serialize_field<T>(&mut self, value: &T) -> Result<()>
	where
		T: ?Sized + Serialize,
	{
		SerializeSeq::serialize_element(self, value)
	}

	fn end(self) -> Result<LocalVal<'s>> {
		SerializeSeq::end(self)
	}
}

struct IntoObjValueSerializer<'a, 's> {
	s: &'a mut Scope<'s>,
	variant: Option<IStr>,
	data: LocalObjBuilder<'s>,
	key: Option<IStr>,
}
impl<'a, 's> IntoObjValueSerializer<'a, 's> {
	fn new(s: &'a mut Scope<'s>) -> Self {
		Self {
			s,
			variant: None,
			data: LocalObj::builder(),
			key: None,
		}
	}
	fn with_capacity(s: &'a mut Scope<'s>, capacity: usize) -> Self {
		Self {
			s,
			variant: None,
			data: LocalObj::builder_with_capacity(capacity),
			key: None,
		}
	}
	fn variant_with_capacity(
		s: &'a mut Scope<'s>,
		variant: impl Into<IStr>,
		capacity: usize,
	) -> Self {
		Self {
			s,
			variant: Some(variant.into()),
			data: LocalObj::builder_with_capacity(capacity),
			key: None,
		}
	}
}
impl<'s> SerializeMap for IntoObjValueSerializer<'_, 's> {
	type Ok = LocalVal<'s>;
	type Error = JrError;

	fn serialize_key<T>(&mut self, key: &T) -> Result<()>
	where
		T: ?Sized + Serialize,
	{
		let key = key.serialize(IntoValSerializer(self.s))?;
		let key = key.to_string(self.s)?;
		self.key = Some(key);
		Ok(())
	}

	fn serialize_value<T>(&mut self, value: &T) -> Result<()>
	where
		T: ?Sized + Serialize,
	{
		let key = self.key.take().expect("no serialize_key called");
		let value = value.serialize(IntoValSerializer(self.s))?;
		self.data.field(key).try_value(value)?;
		Ok(())
	}

	// TODO: serialize_key/serialize_value
	fn serialize_entry<K, V>(&mut self, key: &K, value: &V) -> Result<()>
	where
		K: ?Sized + Serialize,
		V: ?Sized + Serialize,
	{
		let key = key.serialize(IntoValSerializer(self.s))?;
		let key = key.to_string(self.s)?;
		let value = value.serialize(IntoValSerializer(self.s))?;
		self.data.field(key).try_value(value)?;
		Ok(())
	}

	fn end(self) -> Result<LocalVal<'s>> {
		let inner = LocalVal::Obj(self.data.build(self.s));
		if let Some(variant) = self.variant {
			let mut out = LocalObj::builder_with_capacity(1);
			out.field(variant).value(inner);
			Ok(LocalVal::Obj(out.build(self.s)))
		} else {
			Ok(inner)
		}
	}
}
impl<'s> SerializeStruct for IntoObjValueSerializer<'_, 's> {
	type Ok = LocalVal<'s>;
	type Error = JrError;

	fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> Result<()>
	where
		T: ?Sized + Serialize,
	{
		SerializeMap::serialize_entry(self, key, value)?;
		Ok(())
	}

	fn end(self) -> Result<LocalVal<'s>> {
		SerializeMap::end(self)
	}
}
impl<'s> SerializeStructVariant for IntoObjValueSerializer<'_, 's> {
	type Ok = LocalVal<'s>;

	type Error = JrError;

	fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> Result<()>
	where
		T: ?Sized + Serialize,
	{
		SerializeMap::serialize_entry(self, key, value)?;
		Ok(())
	}

	fn end(self) -> Result<LocalVal<'s>> {
		SerializeMap::end(self)
	}
}

struct IntoValSerializer<'a, 's>(&'a mut Scope<'s>);
impl<'a, 's> Serializer for IntoValSerializer<'a, 's> {
	type Ok = LocalVal<'s>;

	type Error = JrError;

	type SerializeSeq = IntoVecValSerializer<'a, 's>;

	type SerializeTuple = IntoVecValSerializer<'a, 's>;

	type SerializeTupleStruct = IntoVecValSerializer<'a, 's>;

	type SerializeTupleVariant = IntoVecValSerializer<'a, 's>;

	type SerializeMap = IntoObjValueSerializer<'a, 's>;

	type SerializeStruct = IntoObjValueSerializer<'a, 's>;

	type SerializeStructVariant = IntoObjValueSerializer<'a, 's>;

	fn serialize_bool(self, v: bool) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Bool(v))
	}

	fn serialize_i8(self, v: i8) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Num(v.into()))
	}

	fn serialize_i16(self, v: i16) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Num(v.into()))
	}

	fn serialize_i32(self, v: i32) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Num(v.into()))
	}

	fn serialize_i64(self, v: i64) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Str(v.to_string().into()))
	}

	fn serialize_u8(self, v: u8) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Num(v.into()))
	}

	fn serialize_u16(self, v: u16) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Num(v.into()))
	}

	fn serialize_u32(self, v: u32) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Num(v.into()))
	}

	fn serialize_u64(self, v: u64) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Str(v.to_string().into()))
	}

	fn serialize_f32(self, v: f32) -> Result<LocalVal<'s>> {
		Ok(LocalVal::try_num(f64::from(v))?)
	}

	fn serialize_f64(self, v: f64) -> Result<LocalVal<'s>> {
		Ok(LocalVal::try_num(v)?)
	}

	fn serialize_char(self, v: char) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Str(v.to_string().into()))
	}

	fn serialize_str(self, v: &str) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Str(v.into()))
	}

	fn serialize_bytes(self, v: &[u8]) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Arr(LocalArr::new(self.0, IBytes::from(v))))
	}

	fn serialize_none(self) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Null)
	}

	fn serialize_some<T>(self, value: &T) -> Result<LocalVal<'s>>
	where
		T: ?Sized + Serialize,
	{
		value.serialize(self)
	}

	fn serialize_unit(self) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Null)
	}

	fn serialize_unit_struct(self, _name: &'static str) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Null)
	}

	fn serialize_unit_variant(
		self,
		_name: &'static str,
		_variant_index: u32,
		variant: &'static str,
	) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Str(variant.into()))
	}

	fn serialize_newtype_struct<T>(self, _name: &'static str, value: &T) -> Result<LocalVal<'s>>
	where
		T: ?Sized + Serialize,
	{
		value.serialize(self)
	}

	fn serialize_newtype_variant<T>(
		self,
		_name: &'static str,
		_variant_index: u32,
		variant: &'static str,
		value: &T,
	) -> Result<LocalVal<'s>>
	where
		T: ?Sized + Serialize,
	{
		let mut out = LocalObj::builder_with_capacity(1);
		let value = value.serialize(IntoValSerializer(self.0))?;
		out.field(variant).value(value);
		Ok(LocalVal::Obj(out.build(self.0)))
	}

	fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
		Ok(match len {
			Some(len) => IntoVecValSerializer::with_capacity(self.0, len),
			None => IntoVecValSerializer::new(self.0),
		})
	}

	fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, Self::Error> {
		Ok(IntoVecValSerializer::with_capacity(self.0, len))
	}

	fn serialize_tuple_struct(
		self,
		_name: &'static str,
		len: usize,
	) -> Result<Self::SerializeTupleStruct, Self::Error> {
		Ok(IntoVecValSerializer::with_capacity(self.0, len))
	}

	fn serialize_tuple_variant(
		self,
		_name: &'static str,
		_variant_index: u32,
		variant: &'static str,
		len: usize,
	) -> Result<Self::SerializeTupleVariant, Self::Error> {
		Ok(IntoVecValSerializer::variant_with_capacity(
			self.0, variant, len,
		))
	}

	fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
		Ok(match len {
			Some(len) => IntoObjValueSerializer::with_capacity(self.0, len),
			None => IntoObjValueSerializer::new(self.0),
		})
	}

	fn serialize_struct(
		self,
		_name: &'static str,
		len: usize,
	) -> Result<Self::SerializeStruct, Self::Error> {
		Ok(IntoObjValueSerializer::with_capacity(self.0, len))
	}

	fn serialize_struct_variant(
		self,
		_name: &'static str,
		_variant_index: u32,
		variant: &'static str,
		len: usize,
	) -> Result<Self::SerializeStructVariant, Self::Error> {
		Ok(IntoObjValueSerializer::variant_with_capacity(
			self.0, variant, len,
		))
	}
}

impl<'s> LocalVal<'s> {
	pub fn from_serde(s: &mut Scope<'s>, v: impl Serialize) -> Result<Self, JrError> {
		v.serialize(IntoValSerializer(s))
	}

	pub fn from_deserializer<'de, D>(s: &mut Scope<'s>, deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		ValSeed(s).deserialize(deserializer)
	}
}

impl serde::ser::Error for JrError {
	fn custom<T>(msg: T) -> Self
	where
		T: std::fmt::Display,
	{
		error!("serde: {msg}")
	}
}
