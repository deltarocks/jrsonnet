use std::marker::PhantomData;

use crate::{
	cells::GcCellVec,
	root::{RootClone, Rootable},
	scope::Scope,
	slice::GcSlice,
	trace::{NoGc, Trace},
};

type Brand<'w> = PhantomData<fn(&'w ()) -> &'w ()>;

pub struct Fresh<'w, T>(T, Brand<'w>);

const fn fresh<'w, T>(value: T) -> Fresh<'w, T> {
	Fresh(value, PhantomData)
}

pub struct Builder<'w, 's> {
	scope: &'w Scope<'s>,
	_brand: Brand<'w>,
}

impl<'w, 's> Builder<'w, 's> {
	pub(crate) const fn new(scope: &'w Scope<'s>) -> Self {
		Self {
			scope,
			_brand: PhantomData,
		}
	}

	pub const fn scope(&self) -> &'w Scope<'s> {
		self.scope
	}

	pub fn unroot<T: Rootable>(&self, value: T::Rooted<'s>) -> Fresh<'w, T> {
		fresh(unsafe { T::unroot(value) })
	}

	pub fn copy<T: RootClone>(&self, value: &T) -> Fresh<'w, T> {
		fresh(unsafe { value.copy_unrooted() })
	}

	pub const fn value<T: NoGc>(&self, value: T) -> Fresh<'w, T> {
		fresh(value)
	}

	pub fn default<T: Trace + Default>(&self) -> Fresh<'w, T> {
		fresh(T::default())
	}

	pub fn take<T>(&self, vec: &GcCellVec<T>) -> Fresh<'w, GcSlice<T>> {
		fresh(unsafe { vec.take_slice() })
	}
}

impl<T> Fresh<'_, T> {
	pub(crate) fn into_inner(self) -> T {
		self.0
	}
}

#[doc(hidden)]
pub mod __private {
	use super::{Builder, Fresh};

	pub unsafe fn take<'w, T>(_builder: &Builder<'w, '_>, value: Fresh<'w, T>) -> T {
		value.0
	}

	pub unsafe fn assemble<'w, T>(_builder: &Builder<'w, '_>, value: T) -> Fresh<'w, T> {
		super::fresh(value)
	}
}

#[macro_export]
macro_rules! fresh {
	($b:expr, $($ty:ident)::+ { $($field:ident : $value:expr),* $(,)? }) => {{
		let __builder = $b;
		let ($($field,)*) = ($($value,)*);
		unsafe {
			$crate::__build::assemble(
				__builder,
				$($ty)::+ { $($field: $crate::__build::take(__builder, $field)),* },
			)
		}
	}};
	($b:expr, $($ty:ident)::+ ( $v0:expr $(,)? )) => {{
		let __builder = $b;
		let __v0 = $v0;
		unsafe {
			$crate::__build::assemble(
				__builder,
				$($ty)::+ ($crate::__build::take(__builder, __v0)),
			)
		}
	}};
	($b:expr, $($ty:ident)::+ ( $v0:expr, $v1:expr $(,)? )) => {{
		let __builder = $b;
		let (__v0, __v1) = ($v0, $v1);
		unsafe {
			$crate::__build::assemble(
				__builder,
				$($ty)::+ (
					$crate::__build::take(__builder, __v0),
					$crate::__build::take(__builder, __v1),
				),
			)
		}
	}};
}
