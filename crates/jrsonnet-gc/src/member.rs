use std::{cell::Cell, fmt, marker::PhantomData, ptr::NonNull};

use crate::{
	gcbox::{DynPointee, GcPointee, RawGc},
	scope::{Local, Scope},
	trace::{NonMoving, Trace},
};

/// Pointer to a gc object, stored in a field of another gc object.
///
/// Unlike [`Local`], a member is not a root: its target is kept alive only
/// while the containing object is. A member can't be constructed directly, it
/// appears when the rooted form of a type, which holds a [`Local`] at that
/// place, is moved into the heap.
///
/// To use the target, either borrow it shortly using [`get`](Self::get), or
/// root it in a scope using [`root`](Self::root).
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

	/// Roots the target in `scope`.
	pub fn root<'s>(&self, scope: &Scope<'s>) -> Local<'s, T> {
		scope.root_raw(self.raw())
	}

	/// Whether both members point to the same object.
	pub fn ptr_eq(a: &Self, b: &Self) -> bool {
		a.raw() == b.raw()
	}
}

impl<T: ?Sized + GcPointee> Member<T> {
	/// Borrows the target without rooting it.
	///
	/// The scope is borrowed for as long as the reference is alive, so the
	/// reference can't be held across an allocation or a collection.
	#[inline]
	pub fn get<'a>(&'a self, _scope: &'a Scope<'_>) -> &'a T {
		#[cfg(feature = "gc-move-stress")]
		self.raw().assert_live();
		unsafe { &*T::value_ptr(self.raw()) }
	}
}

impl<T: ?Sized + NonMoving> Member<T> {
	/// Borrows the target of a [non-moving](NonMoving) type as a [`Local`],
	/// which is valid for as long as the member is borrowed, with no scope
	/// needed.
	pub fn pinned(&self) -> Local<'_, T> {
		unsafe { Local::from_raw(self.raw()) }
	}
}

impl<D: ?Sized + DynPointee> Member<D> {
	/// Borrows the target of a trait object member as its concrete type `T`,
	/// `None` if the type doesn't match. See [`get`](Self::get).
	pub fn downcast_ref<'a, T: Trace>(&'a self, _scope: &'a Scope<'_>) -> Option<&'a T> {
		let raw = self.raw();
		unsafe { raw.is_type::<D, T>() }.then(|| unsafe { &*T::value_ptr(raw) })
	}
}

/// Nullable [`Member`], its rooted form is `Option<Local<'s, T>>`.
#[repr(transparent)]
pub struct OptMember<T: ?Sized> {
	raw: Cell<Option<RawGc>>,
	_marker: PhantomData<*const T>,
}

impl<T: ?Sized> OptMember<T> {
	/// Member pointing to nothing.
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

	/// Whether the member points to an object.
	pub fn is_some(&self) -> bool {
		self.raw().is_some()
	}

	/// Whether the member points to nothing.
	pub fn is_none(&self) -> bool {
		self.raw().is_none()
	}

	/// Roots the target in `scope`, see [`Member::root`].
	pub fn root<'s>(&self, scope: &Scope<'s>) -> Option<Local<'s, T>> {
		self.raw().map(|raw| scope.root_raw(raw))
	}
}

impl<T: ?Sized + GcPointee> OptMember<T> {
	/// Borrows the target without rooting it, and without borrowing a scope.
	///
	/// For the code which has no scope at hand, like the
	/// `#[gc(unsafe_on_unroot)]` hooks.
	///
	/// # Safety
	///
	/// Nothing should allocate in the heap or run the garbage collection for
	/// as long as the reference is alive.
	#[inline]
	pub unsafe fn get_unscoped(&self) -> Option<&T> {
		self.raw().map(|raw| unsafe { &*T::value_ptr(raw) })
	}

	/// Borrows the target without rooting it, see [`Member::get`].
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
