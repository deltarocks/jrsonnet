use std::{cell::Cell, fmt, marker::PhantomData, ptr::NonNull};

use crate::{
	gcbox::{DynPointee, GcPointee, RawGc},
	scope::{Local, Scope},
	trace::{NonMoving, Trace},
};

#[repr(transparent)]
pub struct Member<T: ?Sized> {
	raw: Cell<RawGc>,
	_marker: PhantomData<*const T>,
}

impl<T: ?Sized> Member<T> {
	pub(crate) const unsafe fn from_raw(raw: RawGc) -> Self {
		Self {
			raw: Cell::new(raw),
			_marker: PhantomData,
		}
	}

	#[inline]
	pub(crate) fn raw(&self) -> RawGc {
		self.raw.get()
	}

	pub(crate) const fn slot(&self) -> NonNull<RawGc> {
		unsafe { NonNull::new_unchecked(self.raw.as_ptr()) }
	}

	pub fn root<'s>(&self, scope: &Scope<'s>) -> Local<'s, T> {
		scope.root_raw(self.raw())
	}

	pub fn ptr_eq(a: &Self, b: &Self) -> bool {
		a.raw() == b.raw()
	}
}

impl<T: ?Sized + GcPointee> Member<T> {
	#[inline]
	pub fn get<'a>(&'a self, _scope: &'a Scope<'_>) -> &'a T {
		#[cfg(feature = "gc-move-stress")]
		self.raw().assert_live();
		unsafe { &*T::value_ptr(self.raw()) }
	}
}

impl<T: ?Sized + NonMoving> Member<T> {
	pub fn pinned(&self) -> Local<'_, T> {
		unsafe { Local::from_raw(self.raw()) }
	}
}

impl<D: ?Sized + DynPointee> Member<D> {
	pub fn downcast_ref<'a, T: Trace>(&'a self, _scope: &'a Scope<'_>) -> Option<&'a T> {
		let raw = self.raw();
		unsafe { raw.is_type::<D, T>() }.then(|| unsafe { &*T::value_ptr(raw) })
	}
}

#[repr(transparent)]
pub struct OptMember<T: ?Sized> {
	raw: Cell<Option<RawGc>>,
	_marker: PhantomData<*const T>,
}

impl<T: ?Sized> OptMember<T> {
	pub const fn none() -> Self {
		Self {
			raw: Cell::new(None),
			_marker: PhantomData,
		}
	}

	pub(crate) const unsafe fn from_raw(raw: Option<RawGc>) -> Self {
		Self {
			raw: Cell::new(raw),
			_marker: PhantomData,
		}
	}

	#[inline]
	pub(crate) fn raw(&self) -> Option<RawGc> {
		self.raw.get()
	}

	pub(crate) fn slot(&self) -> Option<NonNull<RawGc>> {
		self.raw()
			.map(|_| unsafe { NonNull::new_unchecked(self.raw.as_ptr().cast::<RawGc>()) })
	}

	pub fn is_some(&self) -> bool {
		self.raw().is_some()
	}

	pub fn is_none(&self) -> bool {
		self.raw().is_none()
	}

	pub fn root<'s>(&self, scope: &Scope<'s>) -> Option<Local<'s, T>> {
		self.raw().map(|raw| scope.root_raw(raw))
	}
}

impl<T: ?Sized + GcPointee> OptMember<T> {
	#[inline]
	pub fn get<'a>(&'a self, _scope: &'a Scope<'_>) -> Option<&'a T> {
		self.raw().map(|raw| {
			#[cfg(feature = "gc-move-stress")]
			raw.assert_live();
			unsafe { &*T::value_ptr(raw) }
		})
	}
}

impl<T: ?Sized + GcPointee + fmt::Debug> fmt::Debug for OptMember<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Debug::fmt(&self.raw().map(|raw| unsafe { &*T::value_ptr(raw) }), f)
	}
}

impl<T: ?Sized + GcPointee + fmt::Debug> fmt::Debug for Member<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Debug::fmt(unsafe { &*T::value_ptr(self.raw()) }, f)
	}
}
