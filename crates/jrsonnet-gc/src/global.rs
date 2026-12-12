use std::{
	cell::{Cell, UnsafeCell},
	marker::PhantomData,
	rc::Rc,
};

use crate::{
	gcbox::{GcPointee, RawGc},
	scope::{Local, Scope},
};

#[derive(Default)]
pub(crate) struct GlobalSlab {
	slots: UnsafeCell<Vec<Option<RawGc>>>,
	free: UnsafeCell<Vec<usize>>,
	alive: Cell<bool>,
}

impl GlobalSlab {
	pub(crate) fn new() -> Rc<Self> {
		Rc::new(Self {
			alive: Cell::new(true),
			..Self::default()
		})
	}

	fn insert(&self, raw: RawGc) -> usize {
		let slots = unsafe { &mut *self.slots.get() };
		let free = unsafe { &mut *self.free.get() };
		if let Some(idx) = free.pop() {
			slots[idx] = Some(raw);
			idx
		} else {
			slots.push(Some(raw));
			slots.len() - 1
		}
	}

	fn get(&self, idx: usize) -> RawGc {
		let slots = unsafe { &*self.slots.get() };
		slots[idx].expect("global slot is occupied")
	}

	fn remove(&self, idx: usize) {
		let slots = unsafe { &mut *self.slots.get() };
		let free = unsafe { &mut *self.free.get() };
		slots[idx] = None;
		free.push(idx);
	}

	pub(crate) fn for_each(&self, mut f: impl FnMut(RawGc)) {
		let slots = unsafe { &*self.slots.get() };
		for raw in slots.iter().flatten() {
			f(*raw);
		}
	}

	pub(crate) fn len(&self) -> usize {
		let slots = unsafe { &*self.slots.get() };
		let free = unsafe { &*self.free.get() };
		slots.len() - free.len()
	}

	pub(crate) fn kill(&self) {
		self.alive.set(false);
		unsafe {
			(*self.slots.get()).clear();
			(*self.free.get()).clear();
		}
	}
}

/// Persistent root: keeps a gc object alive until the handle is dropped,
/// independently of any scope.
///
/// It has no lifetime, so it can be stored in ordinary (non-gc) data
/// structures, and it is the way to keep objects between the
/// [`with_scope`](crate::with_scope) calls. Cloning creates another
/// independent root of the same object.
///
/// The handle belongs to the heap it was created in, and can't be sent to
/// another thread.
pub struct Global<T: ?Sized> {
	slab: Rc<GlobalSlab>,
	idx: usize,
	_marker: PhantomData<*const T>,
}

impl<T: ?Sized + GcPointee> Global<T> {
	/// Creates a persistent root for the object.
	pub fn new(scope: &Scope<'_>, local: Local<'_, T>) -> Self {
		let slab = scope.heap().globals().clone();
		let idx = slab.insert(local.raw());
		Self {
			slab,
			idx,
			_marker: PhantomData,
		}
	}

	fn check(&self, scope: &Scope<'_>) {
		assert!(
			self.slab.alive.get() && Rc::ptr_eq(&self.slab, scope.heap().globals()),
			"global handle used with a different heap"
		);
	}

	/// Roots the object in `scope`.
	///
	/// # Panics
	///
	/// If `scope` belongs to a different heap, or the heap of the handle is
	/// already destroyed.
	pub fn root<'s>(&self, scope: &Scope<'s>) -> Local<'s, T> {
		self.check(scope);
		scope.root_raw(self.slab.get(self.idx))
	}

	/// Same as [`root`](Self::root), but returns `None` instead of panicking.
	pub fn try_root<'s>(&self, scope: &Scope<'s>) -> Option<Local<'s, T>> {
		if !self.slab.alive.get() || !Rc::ptr_eq(&self.slab, scope.heap().globals()) {
			return None;
		}
		Some(scope.root_raw(self.slab.get(self.idx)))
	}

	/// Borrows the object without rooting it in the scope.
	///
	/// # Panics
	///
	/// Same as [`root`](Self::root).
	pub fn get<'a>(&'a self, scope: &'a Scope<'_>) -> &'a T {
		self.check(scope);
		let raw = self.slab.get(self.idx);
		unsafe { &*T::value_ptr(raw) }
	}

	/// Runs `f` with a new root scope of the current thread heap (see
	/// [`with_scope`](crate::with_scope)), and the object rooted in it.
	///
	/// # Panics
	///
	/// Same as [`root`](Self::root).
	pub fn with<R>(&self, f: impl for<'s> FnOnce(&mut Scope<'s>, Local<'s, T>) -> R) -> R {
		crate::with_scope(|s| {
			let local = self.root(s);
			f(s, local)
		})
	}

	/// Whether both handles point to the same object.
	pub fn ptr_eq(a: &Self, b: &Self) -> bool {
		Rc::ptr_eq(&a.slab, &b.slab) && a.slab.get(a.idx) == b.slab.get(b.idx)
	}
}

impl<T: ?Sized> Clone for Global<T> {
	fn clone(&self) -> Self {
		assert!(self.slab.alive.get(), "global handle outlived its heap");
		let idx = self.slab.insert(self.slab.get(self.idx));
		Self {
			slab: self.slab.clone(),
			idx,
			_marker: PhantomData,
		}
	}
}

impl<T: ?Sized> Drop for Global<T> {
	fn drop(&mut self) {
		if self.slab.alive.get() {
			self.slab.remove(self.idx);
		}
	}
}
