use std::{collections::BTreeMap, ops::Deref};

use jrsonnet_gc::{IBytes, IStr, Scope, scope};
use jrsonnet_ir::NumValue;
use jrsonnet_types::{ComplexValType, ValType};

use crate::{
	LocalObj, LocalObjBuilder, LocalVal, Result, ResultExt, Thunk,
	arr::LocalArr,
	bail,
	error::ErrorKind::*,
	function::LocalFunc,
	typed::CheckType,
	val::{IndexableVal, StrValue},
};

#[doc(hidden)]
pub mod __typed_macro_prelude {
	pub use ::jrsonnet_evaluator::{
		LocalObj, LocalObjBuilder, LocalVal, State,
		error::{ErrorKind, Result as JrResult},
		typed::{
			CheckType, ComplexValType, FromUntyped, IntoUntyped, ParseTypedObj, SerializeTypedObj,
			Typed,
		},
	};
	pub use jrsonnet_gc::{IStr, Scope};
}
pub use jrsonnet_macros::{FromUntyped, IntoUntyped, Typed};

#[diagnostic::on_unimplemented(
	note = "don't implement `ParseTypedObj` directly, it is automatically provided by `FromUntyped` derive"
)]
pub trait ParseTypedObj<'s>: Typed {
	fn parse(s: &mut Scope<'s>, obj: LocalObj<'s>) -> Result<Self>;
}

#[diagnostic::on_unimplemented(
	note = "don't implement `SerializeTypedObj` directly, it is automatically provided by `IntoUntyped` derive"
)]
pub trait SerializeTypedObj<'s>: Typed {
	fn serialize(self, s: &mut Scope<'s>, out: &mut LocalObjBuilder<'s>) -> Result<()>;
	fn into_object(self, s: &mut Scope<'s>) -> Result<LocalObj<'s>> {
		let mut builder = LocalObjBuilder::new();
		self.serialize(s, &mut builder)?;
		Ok(builder.build(s))
	}
}

pub trait Typed: Sized {
	const TYPE: &'static ComplexValType;
}
impl<T> Typed for &T
where
	T: Typed,
{
	const TYPE: &'static ComplexValType = <&T as Typed>::TYPE;
}
pub trait IntoUntyped<'s>: Typed {
	// Whatever caller should use `into_lazy_untyped` instead of `into_untyped`
	fn provides_lazy() -> bool {
		false
	}
	fn into_untyped(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>>;
	fn into_lazy_untyped(self, s: &mut Scope<'s>) -> Thunk<'s> {
		let res = self.into_untyped(s);
		Thunk::result(s, res)
	}
}

pub trait IntoUntypedResult<'s>: Typed {
	/// Hack to make builtins be able to return non-result values, and make macros able to convert those values to result
	/// This method returns identity in impl Typed for Result, and should not be overriden
	#[doc(hidden)]
	fn into_untyped_result(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>>;
}
impl<'s, T> IntoUntypedResult<'s> for T
where
	T: IntoUntyped<'s>,
{
	fn into_untyped_result(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		self.into_untyped(s)
	}
}

pub trait FromUntyped<'s>: Typed {
	fn from_untyped(s: &mut Scope<'s>, untyped: LocalVal<'s>) -> Result<Self>;
	fn from_lazy_untyped(s: &mut Scope<'s>, lazy: Thunk<'s>) -> Result<Self> {
		let value = lazy.evaluate(s)?;
		Self::from_untyped(s, value)
	}

	// Whatever caller should use `from_lazy_untyped` instead of `from_untyped` when possible
	fn wants_lazy() -> bool {
		false
	}
}

impl Typed for Thunk<'_> {
	const TYPE: &'static ComplexValType = &ComplexValType::Lazy(&ComplexValType::Any);
}
impl<'s> IntoUntyped<'s> for Thunk<'s> {
	#[inline]
	fn into_untyped(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		self.evaluate(s)
	}
	fn provides_lazy() -> bool {
		true
	}
	fn into_lazy_untyped(self, _s: &mut Scope<'s>) -> Thunk<'s> {
		self
	}
}
impl<'s> IntoUntyped<'s> for &Thunk<'s> {
	fn into_untyped(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		self.evaluate(s)
	}
	fn provides_lazy() -> bool {
		true
	}
	fn into_lazy_untyped(self, _s: &mut Scope<'s>) -> Thunk<'s> {
		self.clone()
	}
}
impl<'s> FromUntyped<'s> for Thunk<'s> {
	fn from_untyped(_s: &mut Scope<'s>, untyped: LocalVal<'s>) -> Result<Self> {
		Ok(Thunk::evaluated(untyped))
	}

	fn wants_lazy() -> bool {
		true
	}

	fn from_lazy_untyped(_s: &mut Scope<'s>, lazy: Thunk<'s>) -> Result<Self> {
		Ok(lazy)
	}
}

macro_rules! impl_int {
	($($ty:ty)*) => {$(
		impl Typed for $ty {
			const TYPE: &'static ComplexValType =
				&ComplexValType::BoundedNumber(Some(Self::MIN as f64), Some(Self::MAX as f64));
		}
		impl<'s> FromUntyped<'s> for $ty {
			fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
				<Self as Typed>::TYPE.check(s, &value)?;
				match value {
					LocalVal::Num(n) => {
						let n = n.get();
						#[allow(clippy::float_cmp)]
						if n.trunc() != n {
							bail!(
								"cannot convert number with fractional part to {}",
								stringify!($ty)
							)
						}
						#[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation, reason = "checked by TYPE")]
						Ok(n as Self)
					}
					_ => unreachable!(),
				}
			}
		}
		impl<'s> IntoUntyped<'s> for &$ty {
			fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
				Ok(LocalVal::Num((*self).into()))
			}
		}
		impl<'s> IntoUntyped<'s> for $ty {
			fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
				Ok(LocalVal::Num(self.into()))
			}
		}
	)*};
}

impl_int!(i8 u8 i16 u16 i32 u32);

macro_rules! impl_bounded_int {
	($($name:ident = $ty:ty)*) => {$(
		#[derive(Clone, Copy)]
		#[allow(clippy::cast_possible_truncation, reason = "overflow is api misuse")]
		pub struct $name<const MIN: $ty, const MAX: $ty>($ty);
		impl<const MIN: $ty, const MAX: $ty> $name<MIN, MAX> {
			pub const fn new(value: $ty) -> Option<$name<MIN, MAX>> {
				if value >= MIN && value <= MAX {
					Some(Self(value))
				} else {
					None
				}
			}
			pub const fn value(self) -> $ty {
				self.0
			}
		}
		impl<const MIN: $ty, const MAX: $ty> Deref for $name<MIN, MAX> {
			type Target = $ty;
			fn deref(&self) -> &Self::Target {
				&self.0
			}
		}

		impl<const MIN: $ty, const MAX: $ty> Typed for $name<MIN, MAX> {
			#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "overflow is api misuse")]
			const TYPE: &'static ComplexValType =
				&ComplexValType::BoundedNumber(
					Some(MIN as f64),
					Some(MAX as f64),
				);
		}

		impl<'s, const MIN: $ty, const MAX: $ty> FromUntyped<'s> for $name<MIN, MAX> {
			fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
				<Self as Typed>::TYPE.check(s, &value)?;
				match value {
					LocalVal::Num(n) => {
						let n = n.get();
						#[allow(clippy::float_cmp)]
						if n.trunc() != n {
							bail!(
								"cannot convert number with fractional part to {}",
								stringify!($ty)
							)
						}
						#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "overflow is api misuse, the range is checked by TYPE")]
						Ok(Self(n as $ty))
					}
					_ => unreachable!(),
				}
			}
		}

		impl<'s, const MIN: $ty, const MAX: $ty> IntoUntyped<'s> for $name<MIN, MAX> {
			#[allow(clippy::cast_lossless)]
			fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
				Ok(LocalVal::try_num(self.0)?)
			}
		}
	)*};
}

impl_bounded_int!(
	BoundedI8 = i8
	BoundedI16 = i16
	BoundedI32 = i32
	BoundedI64 = i64
	BoundedUsize = usize
);

impl Typed for f64 {
	const TYPE: &'static ComplexValType = &ComplexValType::Simple(ValType::Num);
}
impl<'s> IntoUntyped<'s> for &f64 {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::try_num(*self)?)
	}
}
impl<'s> IntoUntyped<'s> for f64 {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::try_num(self)?)
	}
}
impl<'s> FromUntyped<'s> for f64 {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		match value {
			LocalVal::Num(n) => Ok(n.get()),
			_ => unreachable!(),
		}
	}
}

pub struct PositiveF64(pub f64);
impl Typed for PositiveF64 {
	const TYPE: &'static ComplexValType = &ComplexValType::BoundedNumber(Some(0.0), None);
}
impl<'s> IntoUntyped<'s> for &PositiveF64 {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::try_num(self.0)?)
	}
}
impl<'s> FromUntyped<'s> for PositiveF64 {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		match value {
			LocalVal::Num(n) => Ok(Self(n.get())),
			_ => unreachable!(),
		}
	}
}
impl Typed for usize {
	const TYPE: &'static ComplexValType =
		&ComplexValType::BoundedNumber(Some(0.0), Some(NumValue::MAX_SAFE_INTEGER));
}
impl<'s> IntoUntyped<'s> for usize {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::try_num(self)?)
	}
}
impl<'s> FromUntyped<'s> for usize {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		match value {
			LocalVal::Num(n) => {
				let n = n.get();
				#[allow(clippy::float_cmp)]
				if n.trunc() != n {
					bail!("cannot convert number with fractional part to usize")
				}
				#[allow(
					clippy::cast_possible_truncation,
					clippy::cast_sign_loss,
					reason = "the range is checked by TYPE"
				)]
				Ok(n as Self)
			}
			_ => unreachable!(),
		}
	}
}

impl Typed for IStr {
	const TYPE: &'static ComplexValType = &ComplexValType::Simple(ValType::Str);
}
impl<'s> IntoUntyped<'s> for IStr {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::string(self))
	}
}
impl<'s> FromUntyped<'s> for IStr {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		match value {
			LocalVal::Str(s) => Ok(s.into_flat()),
			_ => unreachable!(),
		}
	}
}

impl Typed for String {
	const TYPE: &'static ComplexValType = &ComplexValType::Simple(ValType::Str);
}
impl<'s> IntoUntyped<'s> for String {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::string(self))
	}
}
impl<'s> FromUntyped<'s> for String {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		match value {
			LocalVal::Str(s) => Ok(s.to_string()),
			_ => unreachable!(),
		}
	}
}

impl Typed for StrValue<'_> {
	const TYPE: &'static ComplexValType = &ComplexValType::Simple(ValType::Str);
}
impl<'s> IntoUntyped<'s> for StrValue<'s> {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Str(self))
	}
}
impl<'s> FromUntyped<'s> for StrValue<'s> {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		match value {
			LocalVal::Str(s) => Ok(s),
			_ => unreachable!(),
		}
	}
}

impl Typed for char {
	const TYPE: &'static ComplexValType = &ComplexValType::Char;
}
impl<'s> IntoUntyped<'s> for &char {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::string(*self))
	}
}
impl<'s> IntoUntyped<'s> for char {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::string(self))
	}
}
impl<'s> FromUntyped<'s> for char {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		match value {
			LocalVal::Str(s) => Ok(s.into_flat().chars().next().unwrap()),
			_ => unreachable!(),
		}
	}
}

// TODO: View into vec using ArrayLike?
impl<T> Typed for Vec<T>
where
	T: Typed,
{
	const TYPE: &'static ComplexValType = &ComplexValType::ArrayRef(T::TYPE);
}
impl<'s, T: Typed + IntoUntyped<'s>> IntoUntyped<'s> for Vec<T> {
	fn into_untyped(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Arr(LocalArr::from_typed(s, self)?))
	}
}
impl<'s, T: Typed + FromUntyped<'s>> FromUntyped<'s> for Vec<T> {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		let LocalVal::Arr(a) = value else {
			<Self as Typed>::TYPE.check(s, &value)?;
			unreachable!("typecheck should fail")
		};
		let mut out = Self::with_capacity(a.len());
		for i in 0..a.len32() {
			let item = a.get32(s, i).and_then(|t| {
				let t = t.expect("in bounds");
				T::from_untyped(s, t).with_description(|| format!("parsing elem <{i}>"))
			})?;
			out.push(item);
		}
		Ok(out)
	}
}

// TODO: View into BTreeMap using ObjectCore?
impl<K, V> Typed for BTreeMap<K, V>
where
	K: Typed + Ord,
	V: Typed,
{
	const TYPE: &'static ComplexValType = &ComplexValType::AttrsOf(V::TYPE);
}
impl<'s, K, V> IntoUntyped<'s> for BTreeMap<K, V>
where
	K: Typed + Ord + IntoUntyped<'s>,
	V: Typed + IntoUntyped<'s>,
{
	fn into_untyped(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		let mut out = LocalObjBuilder::with_capacity(self.len());
		for (k, v) in self {
			let key = k.into_untyped(s)?;
			let Some(key) = key.as_str() else {
				bail!("map key should serialize to string");
			};
			let value = v.into_untyped(s)?;
			out.field(key.into_flat()).value(value);
		}
		Ok(LocalVal::Obj(out.build(s)))
	}
}
impl<'s, K, V> FromUntyped<'s> for BTreeMap<K, V>
where
	K: FromUntyped<'s> + Ord,
	V: FromUntyped<'s>,
{
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		Self::TYPE.check(s, &value)?;
		let obj = value.as_obj().expect("typecheck should fail");

		let mut out = Self::new();
		if V::wants_lazy() {
			for key in obj.fields_ex(
				s,
				false,
				#[cfg(feature = "exp-preserve-order")]
				false,
			) {
				let value = obj.get_lazy(s, key.clone()).expect("field exists");
				let value = V::from_lazy_untyped(s, value)?;
				let key = K::from_untyped(s, LocalVal::Str(key.into()))?;
				let _ = out.insert(key, value);
			}
		} else {
			for key in obj.fields(
				s,
				#[cfg(feature = "exp-preserve-order")]
				false,
			) {
				let value = obj
					.get(s, key.clone())?
					.expect("iterating over keys, field exists");
				let key = K::from_untyped(s, LocalVal::Str(key.into()))?;
				let value = V::from_untyped(s, value)?;
				let _ = out.insert(key, value);
			}
		}
		Ok(out)
	}
}

impl Typed for LocalVal<'_> {
	const TYPE: &'static ComplexValType = &ComplexValType::Any;
}
impl<'s> IntoUntyped<'s> for &LocalVal<'s> {
	#[inline]
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(self.clone())
	}
}
impl<'s> IntoUntyped<'s> for LocalVal<'s> {
	#[inline]
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(self)
	}
}
impl<'s> FromUntyped<'s> for LocalVal<'s> {
	fn from_untyped(_s: &mut Scope<'s>, untyped: LocalVal<'s>) -> Result<Self> {
		Ok(untyped)
	}
}

#[doc(hidden)]
impl<T> Typed for Result<T>
where
	T: Typed,
{
	const TYPE: &'static ComplexValType = &ComplexValType::Any;
}
impl<'s, T: IntoUntyped<'s>> IntoUntypedResult<'s> for Result<T> {
	fn into_untyped_result(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		self?.into_untyped(s)
	}
}

/// Specialization
impl Typed for IBytes {
	const TYPE: &'static ComplexValType =
		&ComplexValType::ArrayRef(&ComplexValType::BoundedNumber(Some(0.0), Some(255.0)));
}
impl<'s> IntoUntyped<'s> for &IBytes {
	fn into_untyped(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Arr(LocalArr::new(s, self.clone())))
	}
}
impl<'s> IntoUntyped<'s> for IBytes {
	fn into_untyped(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Arr(LocalArr::new(s, self)))
	}
}
impl<'s> FromUntyped<'s> for IBytes {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		let LocalVal::Arr(a) = &value else {
			<Self as Typed>::TYPE.check(s, &value)?;
			unreachable!()
		};
		if let Some(bytes) = a.as_any().downcast_ref::<IBytes>() {
			return Ok(bytes.clone());
		}
		<Self as Typed>::TYPE.check(s, &value)?;
		// Any::downcast_ref::<ByteArray>(&a);
		let mut out = Vec::with_capacity(a.len());
		for i in 0..a.len32() {
			scope!(let c, s);
			let r = a.get32(c, i)?.expect("in bounds");
			out.push(u8::from_untyped(c, r)?);
		}
		Ok(out.as_slice().into())
	}
}

pub struct M1;
impl Typed for M1 {
	const TYPE: &'static ComplexValType = &ComplexValType::BoundedNumber(Some(-1.0), Some(-1.0));
}
impl<'s> IntoUntyped<'s> for &M1 {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Num(NumValue::new(-1.0).expect("finite")))
	}
}
impl<'s> FromUntyped<'s> for M1 {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		Ok(Self)
	}
}

macro_rules! decl_either {
	($($name: ident, $($id: ident)*);*) => {$(
		#[derive(Clone)]
		pub enum $name<$($id),*> {
			$($id($id)),*
		}
		impl<$($id),*> Typed for $name<$($id),*>
		where
			$($id: Typed,)*
		{
			const TYPE: &'static ComplexValType = &ComplexValType::UnionRef(&[$($id::TYPE),*]);
		}
		impl<'s, $($id),*> IntoUntyped<'s> for $name<$($id),*>
		where
			$($id: Typed + IntoUntyped<'s>,)*
		{
			fn into_untyped(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
				match self {$(
					$name::$id(v) => v.into_untyped(s)
				),*}
			}
		}

		impl<'s, $($id),*> FromUntyped<'s> for $name<$($id),*>
		where
			$($id: Typed + FromUntyped<'s>,)*
		{
			fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
				$(
					if $id::TYPE.check(s, &value).is_ok() {
						$id::from_untyped(s, value).map(Self::$id)
					} else
				)* {
					<Self as Typed>::TYPE.check(s, &value)?;
					unreachable!()
				}
			}
		}
	)*}
}
decl_either!(
	Either1, A;
	Either2, A B;
	Either3, A B C;
	Either4, A B C D;
	Either5, A B C D E;
	Either6, A B C D E F;
	Either7, A B C D E F G
);
#[macro_export]
macro_rules! Either {
	($a:ty) => {$crate::typed::Either1<$a>};
	($a:ty, $b:ty) => {$crate::typed::Either2<$a, $b>};
	($a:ty, $b:ty, $c:ty) => {$crate::typed::Either3<$a, $b, $c>};
	($a:ty, $b:ty, $c:ty, $d:ty) => {$crate::typed::Either4<$a, $b, $c, $d>};
	($a:ty, $b:ty, $c:ty, $d:ty, $e:ty) => {$crate::typed::Either5<$a, $b, $c, $d, $e>};
	($a:ty, $b:ty, $c:ty, $d:ty, $e:ty, $f:ty) => {$crate::typed::Either6<$a, $b, $c, $d, $e, $f>};
	($a:ty, $b:ty, $c:ty, $d:ty, $e:ty, $f:ty, $g:ty) => {$crate::typed::Either7<$a, $b, $c, $d, $e, $f, $g>};
}
pub use Either;

pub type MyType = Either![u32, f64, String];

impl Typed for LocalArr<'_> {
	const TYPE: &'static ComplexValType = &ComplexValType::Simple(ValType::Arr);
}
impl<'s> IntoUntyped<'s> for LocalArr<'s> {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Arr(self))
	}
}
impl<'s> FromUntyped<'s> for LocalArr<'s> {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		match value {
			LocalVal::Arr(a) => Ok(a),
			_ => unreachable!(),
		}
	}
}

impl Typed for LocalFunc<'_> {
	const TYPE: &'static ComplexValType = &ComplexValType::Simple(ValType::Func);
}
impl<'s> IntoUntyped<'s> for LocalFunc<'s> {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Func(self))
	}
}
impl<'s> FromUntyped<'s> for LocalFunc<'s> {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		match value {
			LocalVal::Func(a) => Ok(a),
			_ => unreachable!(),
		}
	}
}

impl Typed for LocalObj<'_> {
	const TYPE: &'static ComplexValType = &ComplexValType::Simple(ValType::Obj);
}
impl<'s> IntoUntyped<'s> for LocalObj<'s> {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Obj(self))
	}
}
impl<'s> FromUntyped<'s> for LocalObj<'s> {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		match value {
			LocalVal::Obj(a) => Ok(a),
			_ => unreachable!(),
		}
	}
}

impl Typed for bool {
	const TYPE: &'static ComplexValType = &ComplexValType::Simple(ValType::Bool);
}
impl<'s> IntoUntyped<'s> for &bool {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Bool(*self))
	}
}
impl<'s> IntoUntyped<'s> for bool {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Bool(self))
	}
}
impl<'s> FromUntyped<'s> for bool {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		match value {
			LocalVal::Bool(a) => Ok(a),
			_ => unreachable!(),
		}
	}
}

impl Typed for IndexableVal<'_> {
	const TYPE: &'static ComplexValType = &ComplexValType::UnionRef(&[
		&ComplexValType::Simple(ValType::Arr),
		&ComplexValType::Simple(ValType::Str),
	]);
}
impl<'s> IntoUntyped<'s> for IndexableVal<'s> {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		match self {
			Self::Str(s) => Ok(LocalVal::string(s)),
			Self::Arr(a) => Ok(LocalVal::Arr(a)),
		}
	}
}
impl<'s> FromUntyped<'s> for IndexableVal<'s> {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		value.into_indexable()
	}
}

impl Typed for () {
	const TYPE: &'static ComplexValType = &ComplexValType::Simple(ValType::Null);
}
impl<'s> IntoUntyped<'s> for &() {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Null)
	}
}
impl<'s> IntoUntyped<'s> for () {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Null)
	}
}
impl<'s> FromUntyped<'s> for () {
	fn from_untyped(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<Self> {
		<Self as Typed>::TYPE.check(s, &value)?;
		Ok(())
	}
}

impl<T> Typed for Option<T>
where
	T: Typed,
{
	const TYPE: &'static ComplexValType =
		&ComplexValType::UnionRef(&[&ComplexValType::Simple(ValType::Null), T::TYPE]);
}
impl<'s, T> IntoUntyped<'s> for Option<T>
where
	T: Typed + IntoUntyped<'s>,
{
	fn into_untyped(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		self.map_or_else(|| Ok(LocalVal::Null), |v| v.into_untyped(s))
	}
}
impl<'s, T> FromUntyped<'s> for Option<T>
where
	T: Typed + FromUntyped<'s>,
{
	fn from_untyped(s: &mut Scope<'s>, untyped: LocalVal<'s>) -> Result<Self> {
		if matches!(untyped, LocalVal::Null) {
			Ok(None)
		} else {
			T::from_untyped(s, untyped).map(Some)
		}
	}
}

impl Typed for NumValue {
	const TYPE: &'static ComplexValType = &ComplexValType::Simple(ValType::Num);
}
impl<'s> IntoUntyped<'s> for &NumValue {
	fn into_untyped(self, _s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		Ok(LocalVal::Num(*self))
	}
}
impl<'s> FromUntyped<'s> for NumValue {
	fn from_untyped(s: &mut Scope<'s>, untyped: LocalVal<'s>) -> Result<Self> {
		Self::TYPE.check(s, &untyped)?;
		match untyped {
			LocalVal::Num(v) => Ok(v),
			_ => unreachable!(),
		}
	}
}

pub struct Codepoint(u32);
impl Codepoint {
	pub fn try_char(&self) -> Result<char> {
		Ok(char::from_u32(self.0).ok_or_else(|| InvalidUnicodeCodepointGot(self.0))?)
	}
}
impl Typed for Codepoint {
	const TYPE: &'static ComplexValType = u32::TYPE;
}
impl<'s> IntoUntyped<'s> for Codepoint {
	fn into_untyped(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		self.0.into_untyped(s)
	}
}
impl<'s> FromUntyped<'s> for Codepoint {
	fn from_untyped(s: &mut Scope<'s>, untyped: LocalVal<'s>) -> Result<Self> {
		u32::from_untyped(s, untyped)
			.description("invalid codepoint value")
			.map(Self)
	}
}
