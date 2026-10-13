use std::{
	cell::{Cell, UnsafeCell},
	fmt,
	ops::Deref,
	ptr::NonNull,
};

use crate::{
	barrier::CellEpoch,
	gcbox::RawGc,
	root::{RootClone, Rootable},
	scope::Scope,
	trace::{NoGc, SendDrop, Trace, Visitor},
};

unsafe impl<T: SendDrop> SendDrop for GcCell<T> {}
unsafe impl<T: SendDrop> SendDrop for GcOnceCell<T> {}
unsafe impl<T: SendDrop> SendDrop for GcVec<T> {}

const EXCLUSIVE: i32 = -1;

pub struct GcRef<'a, T: ?Sized> {
	value: &'a T,
	borrows: &'a Cell<i32>,
}

pub(crate) fn assert_shared(borrows: &Cell<i32>) {
	assert!(borrows.get() != EXCLUSIVE, "gc cell is mutably borrowed");
}

impl<'a, T: ?Sized> GcRef<'a, T> {
	pub(crate) fn new(borrows: &'a Cell<i32>, value: impl FnOnce() -> &'a T) -> Self {
		assert_shared(borrows);
		let value = value();
		borrows.set(borrows.get() + 1);
		Self { value, borrows }
	}
}

impl<T: ?Sized> Deref for GcRef<'_, T> {
	type Target = T;
	fn deref(&self) -> &T {
		self.value
	}
}

impl<T: ?Sized> Drop for GcRef<'_, T> {
	fn drop(&mut self) {
		self.borrows.set(self.borrows.get() - 1);
	}
}

pub(crate) struct ExclusiveGuard<'a>(&'a Cell<i32>);

impl<'a> ExclusiveGuard<'a> {
	pub(crate) fn new(borrows: &'a Cell<i32>) -> Self {
		assert!(borrows.get() == 0, "gc cell is borrowed");
		borrows.set(EXCLUSIVE);
		Self(borrows)
	}
}

impl Drop for ExclusiveGuard<'_> {
	fn drop(&mut self) {
		self.0.set(0);
	}
}

pub struct GcCell<T> {
	value: UnsafeCell<T>,
	borrows: Cell<i32>,
	epoch: CellEpoch,
}

pub(crate) const fn assert_no_cells<T: Trace>() {
	assert!(
		!T::HAS_CELLS,
		"gc cells holding gc references must not be nested inside a mutable gc container"
	);
}

unsafe impl<T: Trace> Trace for GcCell<T> {
	const NEEDS_TRACE: bool = T::NEEDS_TRACE;
	const HAS_CELLS: bool = T::NEEDS_TRACE;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		if T::NEEDS_TRACE {
			unsafe { &*self.value.get() }.trace(visitor);
		}
	}
}

unsafe impl<T: Rootable> Rootable for GcCell<T> {
	type Rooted<'s> = T::Rooted<'s>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		Self {
			value: UnsafeCell::new(unsafe { T::unroot(rooted) }),
			borrows: Cell::new(0),
			epoch: CellEpoch::new(),
		}
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		T::visit_locals(rooted, f);
	}
}

impl<T: RootClone> RootClone for GcCell<T> {
	fn root<'s>(&self, scope: &Scope<'s>) -> T::Rooted<'s> {
		self.get(scope)
	}
	unsafe fn copy_unrooted(&self) -> Self {
		Self {
			value: UnsafeCell::new(unsafe { self.borrow().copy_unrooted() }),
			borrows: Cell::new(0),
			epoch: CellEpoch::new(),
		}
	}
}

impl<T: RootClone> GcCell<T> {
	pub fn get<'s>(&self, scope: &Scope<'s>) -> T::Rooted<'s> {
		self.borrow().root(scope)
	}

	pub fn replace<'s>(&self, scope: &Scope<'s>, value: T::Rooted<'_>) -> T::Rooted<'s> {
		let old = self.get(scope);
		self.set(value);
		old
	}
}

impl<T: Rootable> GcCell<T> {
	pub fn set(&self, value: T::Rooted<'_>) {
		const { assert_no_cells::<T>() };
		let new = unsafe { T::unroot(value) };
		let old = {
			let _guard = ExclusiveGuard::new(&self.borrows);
			unsafe { std::mem::replace(&mut *self.value.get(), new) }
		};
		self.epoch.written(self);
		drop(old);
	}
}

impl<T> GcCell<T> {
	pub fn borrow(&self) -> GcRef<'_, T> {
		GcRef::new(&self.borrows, || unsafe { &*self.value.get() })
	}
}

impl<T: NoGc> GcCell<T> {
	pub fn with_mut<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
		let _guard = ExclusiveGuard::new(&self.borrows);
		f(unsafe { &mut *self.value.get() })
	}
}

impl<T: fmt::Debug> fmt::Debug for GcCell<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_tuple("GcCell").field(&*self.borrow()).finish()
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlreadySet;

pub struct GcOnceCell<T> {
	value: UnsafeCell<Option<T>>,
	epoch: CellEpoch,
}

unsafe impl<T: Trace> Trace for GcOnceCell<T> {
	const NEEDS_TRACE: bool = T::NEEDS_TRACE;
	const HAS_CELLS: bool = T::NEEDS_TRACE;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		if T::NEEDS_TRACE
			&& let Some(v) = unsafe { &*self.value.get() }
		{
			v.trace(visitor);
		}
	}
}

unsafe impl<T: Rootable> Rootable for GcOnceCell<T> {
	type Rooted<'s> = Option<T::Rooted<'s>>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		Self {
			value: UnsafeCell::new(rooted.map(|v| unsafe { T::unroot(v) })),
			epoch: CellEpoch::new(),
		}
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		if let Some(v) = rooted {
			T::visit_locals(v, f);
		}
	}
}

impl<T: RootClone> RootClone for GcOnceCell<T> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		self.get_rooted(scope)
	}
	unsafe fn copy_unrooted(&self) -> Self {
		Self {
			value: UnsafeCell::new(self.get().map(|v| unsafe { v.copy_unrooted() })),
			epoch: CellEpoch::new(),
		}
	}
}

impl<T> GcOnceCell<T> {
	pub fn get(&self) -> Option<&T> {
		unsafe { &*self.value.get() }.as_ref()
	}

	pub fn is_set(&self) -> bool {
		self.get().is_some()
	}
}

impl<T: RootClone> GcOnceCell<T> {
	pub fn get_rooted<'s>(&self, scope: &Scope<'s>) -> Option<T::Rooted<'s>> {
		self.get().map(|v| v.root(scope))
	}
}

impl<T: Rootable> GcOnceCell<T> {
	pub fn set(&self, value: T::Rooted<'_>) -> Result<(), AlreadySet> {
		if self.is_set() {
			return Err(AlreadySet);
		}
		let value = unsafe { T::unroot(value) };
		unsafe { *self.value.get() = Some(value) };
		self.epoch.written(self);
		Ok(())
	}
}

impl<T: fmt::Debug> fmt::Debug for GcOnceCell<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_tuple("GcOnceCell").field(&self.get()).finish()
	}
}

pub struct GcVec<T> {
	items: UnsafeCell<Vec<T>>,
	borrows: Cell<i32>,
	epoch: CellEpoch,
	dirty: Cell<(usize, usize)>,
}

unsafe fn trace_dirty<T: Trace>(cell: NonNull<()>, visitor: &mut Visitor<'_>) {
	let vec = unsafe { cell.cast::<GcVec<T>>().as_ref() };
	let items = unsafe { &*vec.items.get() };
	let (lo, hi) = vec.dirty.get();
	let hi = hi.min(items.len());
	if lo < hi {
		items[lo..hi].trace(visitor);
	}
}

unsafe impl<T: Trace> Trace for GcVec<T> {
	const NEEDS_TRACE: bool = T::NEEDS_TRACE;
	const HAS_CELLS: bool = T::NEEDS_TRACE;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		if T::NEEDS_TRACE {
			unsafe { &*self.items.get() }.as_slice().trace(visitor);
		}
	}
}

unsafe impl<T: Rootable> Rootable for GcVec<T> {
	type Rooted<'s> = Vec<T::Rooted<'s>>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		Self {
			items: UnsafeCell::new(unsafe { Vec::<T>::unroot(rooted) }),
			borrows: Cell::new(0),
			epoch: CellEpoch::new(),
			dirty: Cell::new((0, 0)),
		}
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		Vec::<T>::visit_locals(rooted, f);
	}
}

impl<T: RootClone> RootClone for GcVec<T> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		self.borrow().iter().map(|v| v.root(scope)).collect()
	}
	unsafe fn copy_unrooted(&self) -> Self {
		Self {
			items: UnsafeCell::new(
				self.borrow()
					.iter()
					.map(|v| unsafe { v.copy_unrooted() })
					.collect(),
			),
			borrows: Cell::new(0),
			epoch: CellEpoch::new(),
			dirty: Cell::new((0, 0)),
		}
	}
}

impl<T> GcVec<T> {
	pub fn len(&self) -> usize {
		assert_shared(&self.borrows);
		unsafe { &*self.items.get() }.len()
	}

	pub fn is_empty(&self) -> bool {
		self.len() == 0
	}

	pub fn borrow(&self) -> GcRef<'_, [T]> {
		GcRef::new(&self.borrows, || unsafe { &*self.items.get() }.as_slice())
	}

	pub fn reserve(&self, additional: usize)
	where
		T: Trace,
	{
		const { assert_no_cells::<T>() };
		let _guard = ExclusiveGuard::new(&self.borrows);
		unsafe { &mut *self.items.get() }.reserve(additional);
	}
}

impl<T: RootClone> GcVec<T> {
	pub fn get<'s>(&self, idx: usize, scope: &Scope<'s>) -> Option<T::Rooted<'s>> {
		self.borrow().get(idx).map(|v| v.root(scope))
	}

	pub fn pop<'s>(&self, scope: &Scope<'s>) -> Option<T::Rooted<'s>> {
		let len = self.len();
		if len == 0 {
			return None;
		}
		const { assert_no_cells::<T>() };
		let last = self.get(len - 1, scope);
		let _guard = ExclusiveGuard::new(&self.borrows);
		drop(unsafe { &mut *self.items.get() }.pop());
		last
	}
}

impl<T: Rootable> GcVec<T> {
	pub fn push(&self, value: T::Rooted<'_>) {
		const { assert_no_cells::<T>() };
		let value = unsafe { T::unroot(value) };
		let idx = {
			let _guard = ExclusiveGuard::new(&self.borrows);
			let items = unsafe { &mut *self.items.get() };
			items.push(value);
			items.len() - 1
		};
		self.written_at(idx);
	}

	#[inline]
	fn written_at(&self, idx: usize) {
		if self.epoch.record(self, trace_dirty::<T>) {
			self.dirty.set((idx, idx + 1));
		} else {
			let (lo, hi) = self.dirty.get();
			self.dirty.set((lo.min(idx), hi.max(idx + 1)));
		}
	}

	pub fn set(&self, idx: usize, value: T::Rooted<'_>) {
		const { assert_no_cells::<T>() };
		let value = unsafe { T::unroot(value) };
		let old = {
			let _guard = ExclusiveGuard::new(&self.borrows);
			let items = unsafe { &mut *self.items.get() };
			std::mem::replace(&mut items[idx], value)
		};
		self.written_at(idx);
		drop(old);
	}
}

impl<T: fmt::Debug> fmt::Debug for GcVec<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_list().entries(self.borrow().iter()).finish()
	}
}
