use std::marker::PhantomData;

use jrsonnet_gc::Scope;
use jrsonnet_types::{ComplexValType, ValType};

use super::PreparedFuncVal;
use crate::{
	CallLocation, LocalVal, Result,
	function::LocalFunc,
	typed::{FromUntyped, IntoUntyped, Typed},
};

#[derive(Debug, Clone)]
pub struct NativeFn<'s, D>(pub(crate) PreparedFuncVal<'s>, PhantomData<D>);

impl<'s, D> NativeFn<'s, D> {
	pub const fn func(&self) -> LocalFunc<'s> {
		self.0.func()
	}
	pub const fn prepared(&self) -> &PreparedFuncVal<'s> {
		&self.0
	}
}
macro_rules! impl_native_desc {
	($i:expr; $($gen:ident)*) => {
		impl<'s, $($gen,)* O> NativeFn<'s, ($($gen,)* O,)>
		where
			$($gen: Typed + IntoUntyped<'s>,)*
			O: Typed + FromUntyped<'s>,
		{
			#[allow(non_snake_case, clippy::too_many_arguments)]
			pub fn call(
				&self,
				s: &mut Scope<'s>,
				$($gen: $gen,)*
			) -> Result<O> {
				let args = [$(IntoUntyped::into_lazy_untyped($gen, s),)*];
				let val = self.0.call(
					s,
					CallLocation::native(),
					&args,
					&[],
				)?;
				O::from_untyped(s, val)
			}
		}
		impl<'s, $($gen,)* O> Typed for NativeFn<'s, ($($gen,)* O,)> {
			const TYPE: &'static ComplexValType = &ComplexValType::Simple(ValType::Func);
		}

		impl<'s, $($gen,)* O> FromUntyped<'s> for NativeFn<'s, ($($gen,)* O,)> {
			fn from_untyped(s: &mut Scope<'s>, untyped: LocalVal<'s>) -> Result<Self> {
				let func = LocalFunc::from_untyped(s, untyped)?;
				Self::try_from(func)
			}
		}
		impl<'s, $($gen,)* O> TryFrom<LocalFunc<'s>> for NativeFn<'s, ($($gen,)* O,)> {
			type Error = crate::Error;
			fn try_from(v: LocalFunc<'s>) -> Result<Self> {
				Ok(Self(
					PreparedFuncVal::new(v, $i, &[])?,
					PhantomData,
				))
			}
		}

	};
	($i:expr; $($cur:ident)* @ $c:ident $($rest:ident)*) => {
		impl_native_desc!($i; $($cur)*);
		impl_native_desc!($i + 1; $($cur)* $c @ $($rest)*);
	};
	($i:expr; $($cur:ident)* @) => {
		impl_native_desc!($i; $($cur)*);
	}
}

impl_native_desc! {
	0; @ A B C D E F G H I J K L
}

mod native_macro {
	#[macro_export]
	macro_rules! NativeFn {
		(($($t:ty),* $(,)?) -> $res:ty) => {
			NativeFn<'s, ($($t,)* $res)>
		}
	}
}
pub use crate::NativeFn;
