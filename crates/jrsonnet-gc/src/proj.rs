use std::{fmt, ops::Deref, ptr::NonNull};

use crate::{
	gcbox::RawGc,
	member::Member,
	root::{RootClone, Rootable},
	scope::{IntoHeap, Local, Scope},
	trace::{DropKind, NoGc, NonMoving, SendDrop, Trace, Visitor},
};

pub struct Proj<'s, O: ?Sized + 'static, T: ?Sized + 'static> {
	owner: Local<'s, O>,
	r: &'s T,
}

impl<O: ?Sized, T: ?Sized> Clone for Proj<'_, O, T> {
	fn clone(&self) -> Self {
		*self
	}
}
impl<O: ?Sized, T: ?Sized> Copy for Proj<'_, O, T> {}

impl<O: ?Sized, T: ?Sized> Deref for Proj<'_, O, T> {
	type Target = T;
	fn deref(&self) -> &T {
		self.r
	}
}

impl<O: ?Sized, T: ?Sized + fmt::Debug> fmt::Debug for Proj<'_, O, T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Debug::fmt(self.r, f)
	}
}

impl<'s, T: ?Sized + NonMoving + NoGc> Proj<'s, T, T> {
	pub fn new(owner: Local<'s, T>) -> Self {
		Self {
			owner,
			r: Local::into_ref(owner),
		}
	}
}

impl<'s, O: ?Sized + NonMoving + NoGc, T: ?Sized> Proj<'s, O, T> {
	pub const fn get(self) -> &'s T {
		self.r
	}

	pub const fn owner(self) -> Local<'s, O> {
		self.owner
	}

	pub fn project<U: ?Sized + 'static>(
		self,
		f: impl for<'a> FnOnce(&'a T) -> &'a U,
	) -> Proj<'s, O, U> {
		Proj {
			owner: self.owner,
			r: f(self.r),
		}
	}

	pub fn try_project<U: ?Sized + 'static>(
		self,
		f: impl for<'a> FnOnce(&'a T) -> Option<&'a U>,
	) -> Option<Proj<'s, O, U>> {
		let owner = self.owner;
		f(self.r).map(|r| Proj { owner, r })
	}
}

impl<'s, O: ?Sized + NonMoving + NoGc, T> Proj<'s, O, [T]> {
	pub fn iter(self) -> impl DoubleEndedIterator<Item = Proj<'s, O, T>> + ExactSizeIterator {
		let owner = self.owner;
		self.r.iter().map(move |r| Proj { owner, r })
	}
}

pub struct HeapProj<O: ?Sized + 'static, T: ?Sized + 'static> {
	owner: Member<O>,
	ptr: NonNull<T>,
}

impl<O: ?Sized + NonMoving + NoGc, T: ?Sized> HeapProj<O, T> {
	pub fn get(&self) -> Proj<'_, O, T> {
		Proj {
			owner: self.owner.pinned(),
			r: unsafe { self.ptr.as_ref() },
		}
	}
}

impl<O: ?Sized + NonMoving + NoGc, T: ?Sized + fmt::Debug> fmt::Debug for HeapProj<O, T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Debug::fmt(self.get().get(), f)
	}
}

unsafe impl<O: ?Sized + NonMoving + NoGc, T: ?Sized + 'static> Trace for HeapProj<O, T> {
	const DROP: DropKind = DropKind::None;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		visitor.visit(&self.owner);
	}
}

unsafe impl<O: ?Sized, T: ?Sized> SendDrop for HeapProj<O, T> {}

unsafe impl<O: ?Sized + NonMoving + NoGc, T: ?Sized + 'static> Rootable for HeapProj<O, T> {
	type Rooted<'s> = Proj<'s, O, T>;
	unsafe fn unroot(rooted: Proj<'_, O, T>) -> Self {
		Self {
			owner: unsafe { Member::from_raw(rooted.owner.raw()) },
			ptr: NonNull::from(rooted.r),
		}
	}
	fn visit_locals(rooted: &Proj<'_, O, T>, f: &mut dyn FnMut(RawGc)) {
		f(rooted.owner.raw());
	}
}

impl<O: ?Sized + NonMoving + NoGc, T: ?Sized + 'static> RootClone for HeapProj<O, T> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Proj<'s, O, T> {
		Proj {
			owner: self.owner.root(scope),
			r: unsafe { self.ptr.as_ref() },
		}
	}
	unsafe fn copy_unrooted(&self) -> Self {
		Self {
			owner: unsafe { Member::from_raw(self.owner.raw()) },
			ptr: self.ptr,
		}
	}
}

impl<'r, O: ?Sized + NonMoving + NoGc, T: ?Sized + 'static> IntoHeap<'r> for Proj<'r, O, T> {
	type Heap = HeapProj<O, T>;
	fn into_rooted(self) -> Proj<'r, O, T> {
		self
	}
}
