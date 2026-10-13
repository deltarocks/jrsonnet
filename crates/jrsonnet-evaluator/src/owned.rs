use std::{collections::HashMap, fmt, hash::BuildHasher};

use jrsonnet_gc::{DynCoerce, Global, IStr, IntoHeap, Scope, with_scope};
use jrsonnet_ir::{NumValue, Visibility, function::FunctionSignature};
use jrsonnet_types::ValType;

use crate::{
	AsPathLike, ContextInitializer, LocalObj, LocalObjBuilder, LocalVal, ObjValueInner,
	PreparedSnippet, Result, State, Thunk, ValSeed,
	arr::{ArrayLike, LocalArr},
	error::ErrorKind::DuplicateFieldName,
	function::{
		CallLocation, FuncDesc, LocalFunc, PreparedFuncVal,
		builtin::{Builtin, NativeCallback, NativeCallbackHandler},
	},
	in_frame,
	manifest::ManifestFormat,
	tla::{TlaArg, apply_tla_in},
	typed::{FromUntyped, IntoUntyped},
	val::{StrValue, equals},
};

#[derive(Clone, Default)]
pub enum Val {
	Bool(bool),
	#[default]
	Null,
	Str(IStr),
	Num(NumValue),
	#[cfg(feature = "exp-bigint")]
	BigInt(Box<num_bigint::BigInt>),
	Arr(Arr),
	Obj(Obj),
	Func(Func),
}

#[derive(Clone)]
pub struct Arr(Global<dyn ArrayLike>);

#[derive(Clone)]
pub struct Obj(Global<ObjValueInner>);

#[derive(Clone)]
pub struct Func(FuncInner);

#[derive(Clone)]
enum FuncInner {
	Normal(Global<FuncDesc>),
	Static(&'static &'static dyn Builtin),
	Builtin(Global<dyn Builtin>),
}

impl Val {
	pub fn from_val(s: &Scope<'_>, val: &LocalVal<'_>) -> Self {
		match val {
			LocalVal::Bool(b) => Self::Bool(*b),
			LocalVal::Null => Self::Null,
			LocalVal::Str(s) => Self::Str(s.into_flat()),
			LocalVal::Num(n) => Self::Num(*n),
			#[cfg(feature = "exp-bigint")]
			LocalVal::BigInt(n) => Self::BigInt(Box::new(n.0.clone())),
			LocalVal::Arr(a) => Self::Arr(Arr::from_arr(s, *a)),
			LocalVal::Obj(o) => Self::Obj(Obj::from_obj(s, *o)),
			LocalVal::Func(f) => Self::Func(Func::from_func(s, *f)),
		}
	}

	pub fn to_val<'s>(&self, s: &mut Scope<'s>) -> LocalVal<'s> {
		match self {
			Self::Bool(b) => LocalVal::Bool(*b),
			Self::Null => LocalVal::Null,
			Self::Str(s) => LocalVal::Str(StrValue::Flat(s.clone())),
			Self::Num(n) => LocalVal::Num(*n),
			#[cfg(feature = "exp-bigint")]
			Self::BigInt(n) => LocalVal::BigInt(s.alloc(crate::val::BigIntBox((**n).clone()))),
			Self::Arr(a) => LocalVal::Arr(a.to_arr(s)),
			Self::Obj(o) => LocalVal::Obj(o.to_obj(s)),
			Self::Func(f) => LocalVal::Func(f.to_func(s)),
		}
	}

	pub fn string(s: impl Into<IStr>) -> Self {
		Self::Str(s.into())
	}

	pub fn num(n: impl Into<NumValue>) -> Self {
		Self::Num(n.into())
	}

	pub fn try_num<V, E>(n: V) -> Result<Self, E>
	where
		NumValue: TryFrom<V, Error = E>,
	{
		Ok(Self::Num(n.try_into()?))
	}

	pub fn arr(items: impl IntoIterator<Item = Self>) -> Self {
		Self::Arr(items.into_iter().collect())
	}

	pub fn function(f: impl Into<Func>) -> Self {
		Self::Func(f.into())
	}

	pub fn value_type(&self) -> ValType {
		match self {
			Self::Bool(_) => ValType::Bool,
			Self::Null => ValType::Null,
			Self::Str(_) => ValType::Str,
			Self::Num(_) => ValType::Num,
			#[cfg(feature = "exp-bigint")]
			Self::BigInt(_) => ValType::BigInt,
			Self::Arr(_) => ValType::Arr,
			Self::Obj(_) => ValType::Obj,
			Self::Func(_) => ValType::Func,
		}
	}

	pub fn as_bool(&self) -> Option<bool> {
		match self {
			Self::Bool(b) => Some(*b),
			_ => None,
		}
	}

	pub fn as_null(&self) -> Option<()> {
		matches!(self, Self::Null).then_some(())
	}

	pub fn as_num(&self) -> Option<f64> {
		match self {
			Self::Num(n) => Some(n.get()),
			_ => None,
		}
	}

	pub fn as_str(&self) -> Option<&IStr> {
		match self {
			Self::Str(s) => Some(s),
			_ => None,
		}
	}

	#[cfg(feature = "exp-bigint")]
	pub fn as_bigint(&self) -> Option<&num_bigint::BigInt> {
		match self {
			Self::BigInt(n) => Some(n),
			_ => None,
		}
	}

	pub fn as_arr(&self) -> Option<Arr> {
		match self {
			Self::Arr(a) => Some(a.clone()),
			_ => None,
		}
	}

	pub fn as_obj(&self) -> Option<Obj> {
		match self {
			Self::Obj(o) => Some(o.clone()),
			_ => None,
		}
	}

	pub fn as_func(&self) -> Option<Func> {
		match self {
			Self::Func(f) => Some(f.clone()),
			_ => None,
		}
	}

	pub fn manifest(&self, format: impl ManifestFormat) -> Result<String> {
		with_scope(|s| {
			let val = self.to_val(s);
			val.manifest(s, format)
		})
	}

	pub fn to_string(&self) -> Result<IStr> {
		with_scope(|s| {
			let val = self.to_val(s);
			val.to_string(s)
		})
	}

	pub fn equals(a: &Self, b: &Self) -> Result<bool> {
		with_scope(|s| {
			let a = a.to_val(s);
			let b = b.to_val(s);
			equals(s, &a, &b)
		})
	}

	pub fn to_typed<T: for<'s> FromUntyped<'s>>(&self) -> Result<T> {
		with_scope(|s| {
			let val = self.to_val(s);
			T::from_untyped(s, val)
		})
	}

	pub fn from_typed<T: for<'s> IntoUntyped<'s>>(value: T) -> Result<Self> {
		with_scope(|s| {
			let val = value.into_untyped(s)?;
			Ok(Self::from_val(s, &val))
		})
	}

	pub fn from_serde(value: impl serde::Serialize) -> Result<Self> {
		with_scope(|s| {
			let val = LocalVal::from_serde(s, value)?;
			Ok(Self::from_val(s, &val))
		})
	}
}

impl fmt::Debug for Val {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Bool(b) => f.debug_tuple("Bool").field(b).finish(),
			Self::Null => f.write_str("Null"),
			Self::Str(s) => f.debug_tuple("Str").field(s).finish(),
			Self::Num(n) => f.debug_tuple("Num").field(&n.get()).finish(),
			#[cfg(feature = "exp-bigint")]
			Self::BigInt(n) => f.debug_tuple("BigInt").field(n).finish(),
			Self::Arr(a) => f.debug_tuple("Arr").field(&a.len()).finish(),
			Self::Obj(_) => f.write_str("Obj"),
			Self::Func(func) => f.debug_tuple("Func").field(&func.name()).finish(),
		}
	}
}

impl From<bool> for Val {
	fn from(value: bool) -> Self {
		Self::Bool(value)
	}
}

impl From<&str> for Val {
	fn from(value: &str) -> Self {
		Self::string(value)
	}
}

impl From<String> for Val {
	fn from(value: String) -> Self {
		Self::string(value)
	}
}

impl From<IStr> for Val {
	fn from(value: IStr) -> Self {
		Self::string(value)
	}
}

impl From<Obj> for Val {
	fn from(value: Obj) -> Self {
		Self::Obj(value)
	}
}

impl From<Arr> for Val {
	fn from(value: Arr) -> Self {
		Self::Arr(value)
	}
}

impl From<Func> for Val {
	fn from(value: Func) -> Self {
		Self::Func(value)
	}
}

impl serde::Serialize for Val {
	fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		with_scope(|s| {
			let val = self.to_val(s);
			val.serialize_with(s, serializer)
		})
	}
}

impl<'de> serde::Deserialize<'de> for Val {
	fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		use serde::de::DeserializeSeed as _;
		with_scope(|s| {
			let val = ValSeed(s).deserialize(deserializer)?;
			Ok(Self::from_val(s, &val))
		})
	}
}

impl Arr {
	pub fn from_arr(s: &Scope<'_>, arr: LocalArr<'_>) -> Self {
		Self(Global::new(s, arr.local()))
	}

	pub fn to_arr<'s>(&self, s: &Scope<'s>) -> LocalArr<'s> {
		LocalArr::from_local(self.0.root(s))
	}

	pub fn empty() -> Self {
		with_scope(|s| {
			let arr = LocalArr::empty(s);
			Self::from_arr(s, arr)
		})
	}

	pub fn len(&self) -> usize {
		self.len32() as usize
	}

	pub fn len32(&self) -> u32 {
		self.0.with(|_, arr| arr.len32())
	}

	pub fn is_empty(&self) -> bool {
		self.0.with(|_, arr| arr.is_empty())
	}

	pub fn get(&self, index: usize) -> Result<Option<Val>> {
		let Ok(index) = u32::try_from(index) else {
			return Ok(None);
		};
		self.get32(index)
	}

	pub fn get32(&self, index: u32) -> Result<Option<Val>> {
		self.0.with(|s, arr| {
			let arr = LocalArr::from_local(arr);
			Ok(arr.get32(s, index)?.map(|v| Val::from_val(s, &v)))
		})
	}

	pub fn iter(&self) -> impl Iterator<Item = Result<Val>> + '_ {
		(0..self.len32()).map(|i| self.get32(i).map(|v| v.expect("in bounds")))
	}

	pub fn push(&mut self, value: Val) {
		*self = with_scope(|s| {
			let arr = self.to_arr(s);
			let mut items: Vec<Thunk<'_>> = arr.iter_lazy(s).collect();
			items.push(Thunk::evaluated(value.to_val(s)));
			let arr = LocalArr::lazy(s, items);
			Self::from_arr(s, arr)
		});
	}

	pub fn ptr_eq(a: &Self, b: &Self) -> bool {
		Global::ptr_eq(&a.0, &b.0)
	}
}

impl FromIterator<Val> for Arr {
	fn from_iter<I: IntoIterator<Item = Val>>(iter: I) -> Self {
		let items = iter.into_iter().collect::<Vec<_>>();
		with_scope(|s| {
			let items = items.iter().map(|v| v.to_val(s)).collect::<Vec<_>>();
			let arr = LocalArr::eager(s, items);
			Self::from_arr(s, arr)
		})
	}
}

impl Obj {
	pub fn from_obj(s: &Scope<'_>, obj: LocalObj<'_>) -> Self {
		Self(Global::new(s, obj.local()))
	}

	pub fn to_obj<'s>(&self, s: &Scope<'s>) -> LocalObj<'s> {
		LocalObj::from_local(self.0.root(s))
	}

	pub fn empty() -> Self {
		with_scope(|s| {
			let obj = LocalObj::empty(s);
			Self::from_obj(s, obj)
		})
	}

	pub fn builder() -> ObjBuilder {
		ObjBuilder::new()
	}

	fn with<R>(&self, f: impl for<'s> FnOnce(&mut Scope<'s>, LocalObj<'s>) -> R) -> R {
		self.0.with(|s, obj| f(s, LocalObj::from_local(obj)))
	}

	pub fn len(&self) -> usize {
		self.with(|s, obj| obj.len(s))
	}

	pub fn len32(&self) -> u32 {
		self.with(|s, obj| obj.len32(s))
	}

	pub fn is_empty(&self) -> bool {
		self.with(|s, obj| obj.is_empty(s))
	}

	pub fn has_field(&self, name: IStr) -> bool {
		self.with(|s, obj| obj.has_field(s, name))
	}

	pub fn has_field_ex(&self, name: IStr, include_hidden: bool) -> bool {
		self.with(|s, obj| obj.has_field_ex(s, name, include_hidden))
	}

	pub fn fields(&self, #[cfg(feature = "exp-preserve-order")] preserve_order: bool) -> Vec<IStr> {
		self.with(|s, obj| {
			obj.fields(
				s,
				#[cfg(feature = "exp-preserve-order")]
				preserve_order,
			)
		})
	}

	pub fn fields_ex(
		&self,
		include_hidden: bool,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> Vec<IStr> {
		self.with(|s, obj| {
			obj.fields_ex(
				s,
				include_hidden,
				#[cfg(feature = "exp-preserve-order")]
				preserve_order,
			)
		})
	}

	pub fn get(&self, key: IStr) -> Result<Option<Val>> {
		self.with(|s, obj| Ok(obj.get(s, key)?.map(|v| Val::from_val(s, &v))))
	}

	pub fn get_or_bail(&self, key: IStr) -> Result<Val> {
		self.with(|s, obj| {
			let v = obj.get_or_bail(s, key)?;
			Ok(Val::from_val(s, &v))
		})
	}

	pub fn iter(
		&self,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> impl Iterator<Item = (IStr, Result<Val>)> + '_ {
		self.fields(
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		)
		.into_iter()
		.map(|field| {
			let value = self
				.get(field.clone())
				.map(|v| v.expect("iterating over keys, field exists"));
			(field, value)
		})
	}

	pub fn run_assertions(&self) -> Result<()> {
		self.with(|s, obj| obj.run_assertions(s))
	}

	pub fn extend_field(&mut self, name: impl Into<IStr>) -> MemberBuilder<'_> {
		MemberBuilder {
			target: MemberTarget::Extend(self),
			name: name.into(),
			add: false,
			visibility: Visibility::Normal,
		}
	}

	pub fn ptr_eq(a: &Self, b: &Self) -> bool {
		Global::ptr_eq(&a.0, &b.0)
	}
}

impl Func {
	pub fn from_func(s: &Scope<'_>, func: LocalFunc<'_>) -> Self {
		Self(match func {
			LocalFunc::Normal(desc) => FuncInner::Normal(Global::new(s, desc)),
			LocalFunc::Static(b) => FuncInner::Static(b),
			LocalFunc::Builtin(b) => FuncInner::Builtin(Global::new(s, b)),
		})
	}

	pub fn to_func<'s>(&self, s: &Scope<'s>) -> LocalFunc<'s> {
		match &self.0 {
			FuncInner::Normal(desc) => LocalFunc::Normal(desc.root(s)),
			FuncInner::Static(b) => LocalFunc::Static(b),
			FuncInner::Builtin(b) => LocalFunc::Builtin(b.root(s)),
		}
	}

	pub fn builtin<B>(builtin: B) -> Self
	where
		B: Builtin + IntoHeap<'static>,
		dyn Builtin: DynCoerce<B::Heap>,
	{
		with_scope(|s| {
			let func = LocalFunc::builtin(s, builtin);
			Self::from_func(s, func)
		})
	}

	#[allow(deprecated)]
	pub fn native(params: Vec<String>, handler: impl NativeCallbackHandler) -> Self {
		Self::builtin(NativeCallback::new(params, handler))
	}

	fn with<R>(&self, f: impl for<'s> FnOnce(&mut Scope<'s>, LocalFunc<'s>) -> R) -> R {
		with_scope(|s| {
			let func = self.to_func(s);
			f(s, func)
		})
	}

	pub fn name(&self) -> IStr {
		self.with(|_, func| func.name())
	}

	pub fn params(&self) -> FunctionSignature {
		self.with(|_, func| func.params())
	}

	pub fn call(&self, positional: &[Val], named: &[(IStr, Val)]) -> Result<Val> {
		self.with(|s, func| {
			let names = named.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>();
			let prepared = PreparedFuncVal::new(func, positional.len(), &names)?;
			let unnamed = positional
				.iter()
				.map(|v| Thunk::evaluated(v.to_val(s)))
				.collect::<Vec<_>>();
			let named = named
				.iter()
				.map(|(_, v)| Thunk::evaluated(v.to_val(s)))
				.collect::<Vec<_>>();
			let result = prepared.call(s, CallLocation::native(), &unnamed, &named)?;
			Ok(Val::from_val(s, &result))
		})
	}
}

impl<B> From<B> for Func
where
	B: Builtin + IntoHeap<'static>,
	dyn Builtin: DynCoerce<B::Heap>,
{
	fn from(value: B) -> Self {
		Self::builtin(value)
	}
}

struct PendingField {
	name: IStr,
	add: bool,
	visibility: Visibility,
	value: Val,
}

pub struct ObjBuilder {
	sup: Option<Obj>,
	fields: Vec<PendingField>,
}

impl ObjBuilder {
	pub fn new() -> Self {
		Self::with_capacity(0)
	}

	pub fn with_capacity(capacity: usize) -> Self {
		Self {
			sup: None,
			fields: Vec::with_capacity(capacity),
		}
	}

	pub fn with_super(&mut self, sup: Obj) -> &mut Self {
		self.sup = Some(sup);
		self
	}

	pub fn field(&mut self, name: impl Into<IStr>) -> MemberBuilder<'_> {
		MemberBuilder {
			target: MemberTarget::Builder(self),
			name: name.into(),
			add: false,
			visibility: Visibility::Normal,
		}
	}

	pub fn method(&mut self, name: impl Into<IStr>, value: impl Into<Func>) -> &mut Self {
		self.field(name).hide().value(Val::Func(value.into()));
		self
	}

	pub fn build(self) -> Obj {
		with_scope(|s| {
			let mut builder = LocalObjBuilder::with_capacity(self.fields.len());
			if let Some(sup) = &self.sup {
				builder.with_super(sup.to_obj(s));
			}
			for field in &self.fields {
				builder
					.field(field.name.clone())
					.with_add(field.add)
					.with_visibility(field.visibility)
					.value(field.value.to_val(s));
			}
			let obj = builder.build(s);
			Obj::from_obj(s, obj)
		})
	}
}

impl Default for ObjBuilder {
	fn default() -> Self {
		Self::new()
	}
}

enum MemberTarget<'a> {
	Builder(&'a mut ObjBuilder),
	Extend(&'a mut Obj),
}

#[must_use = "value not added unless value() was called"]
pub struct MemberBuilder<'a> {
	target: MemberTarget<'a>,
	name: IStr,
	add: bool,
	visibility: Visibility,
}

impl MemberBuilder<'_> {
	pub fn add(mut self) -> Self {
		self.add = true;
		self
	}

	pub fn hide(self) -> Self {
		self.with_visibility(Visibility::Hidden)
	}

	pub fn with_visibility(mut self, visibility: Visibility) -> Self {
		self.visibility = visibility;
		self
	}

	pub fn value(self, value: impl Into<Val>) {
		let _ = self.apply(value.into(), false);
	}

	pub fn try_value(self, value: impl Into<Val>) -> Result<()> {
		self.apply(value.into(), true)
	}

	fn apply(self, value: Val, fail_on_duplicate: bool) -> Result<()> {
		match self.target {
			MemberTarget::Builder(b) => {
				if let Some(pos) = b.fields.iter().position(|f| f.name == self.name) {
					if fail_on_duplicate {
						let name = self.name.clone();
						in_frame(
							CallLocation::native(),
							|| format!("field <{}> initializtion", name.clone()),
							|| Err(DuplicateFieldName(name.clone()).into()),
						)?;
					}
					b.fields.remove(pos);
				}
				b.fields.push(PendingField {
					name: self.name,
					add: self.add,
					visibility: self.visibility,
					value,
				});
				Ok(())
			}
			MemberTarget::Extend(o) => {
				*o = with_scope(|s| {
					let mut obj = o.to_obj(s);
					let value = value.to_val(s);
					obj.extend_field(s, self.name)
						.with_add(self.add)
						.with_visibility(self.visibility)
						.value(value);
					Obj::from_obj(s, obj)
				});
				Ok(())
			}
		}
	}
}

impl State {
	pub fn import(&self, path: impl AsPathLike) -> Result<Val> {
		let _guard = self.enter_nested();
		with_scope(|s| {
			let val = self.import_in(s, path)?;
			Ok(Val::from_val(s, &val))
		})
	}

	pub fn import_from(
		&self,
		from: &jrsonnet_ir::SourcePath,
		path: impl AsPathLike,
	) -> Result<Val> {
		let _guard = self.enter_nested();
		with_scope(|s| {
			let val = self.import_from_in(s, from, path)?;
			Ok(Val::from_val(s, &val))
		})
	}

	pub fn import_resolved(&self, path: jrsonnet_ir::SourcePath) -> Result<Val> {
		let _guard = self.enter_nested();
		with_scope(|s| {
			let val = self.import_resolved_in(s, path)?;
			Ok(Val::from_val(s, &val))
		})
	}

	pub fn evaluate_snippet(&self, name: impl Into<IStr>, code: impl Into<IStr>) -> Result<Val> {
		let _guard = self.enter_nested();
		with_scope(|s| {
			let val = self.evaluate_snippet_in(s, name, code)?;
			Ok(Val::from_val(s, &val))
		})
	}

	pub fn evaluate_snippet_with(
		&self,
		name: impl Into<IStr>,
		code: impl Into<IStr>,
		context_initializer: &dyn ContextInitializer,
	) -> Result<Val> {
		let _guard = self.enter_nested();
		with_scope(|s| {
			let val = self.evaluate_snippet_with_in(s, name, code, context_initializer)?;
			Ok(Val::from_val(s, &val))
		})
	}

	pub fn evaluate_prepared_snippet(&self, prepared: &PreparedSnippet) -> Result<Val> {
		let _guard = self.enter_nested();
		with_scope(|s| {
			let val = self.evaluate_prepared_snippet_in(s, prepared)?;
			Ok(Val::from_val(s, &val))
		})
	}

	pub fn apply_tla<H: BuildHasher>(
		&self,
		args: &HashMap<IStr, TlaArg, H>,
		val: Val,
	) -> Result<Val> {
		let _guard = self.enter_nested();
		apply_tla(args, val)
	}
}

pub fn apply_tla<H: BuildHasher>(args: &HashMap<IStr, TlaArg, H>, val: Val) -> Result<Val> {
	with_scope(|s| {
		let val = val.to_val(s);
		let val = apply_tla_in(s, args, val)?;
		Ok(Val::from_val(s, &val))
	})
}
