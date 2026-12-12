use std::{
	cell::{Cell, UnsafeCell},
	fmt,
	mem::{self, ManuallyDrop},
	ops::Deref,
	ptr::NonNull,
};

use crate::{
	barrier::CellEpoch,
	buffer::GcAlloc,
	gcbox::RawGc,
	root::{RootClone, Rootable},
	scope::Scope,
	slice::GcSlice,
	trace::{NoGc, SendDrop, Trace, Visitor},
};

unsafe impl<T: SendDrop> SendDrop for GcCell<T> {}
unsafe impl<T: SendDrop> SendDrop for GcOnceCell<T> {}
unsafe impl<T> SendDrop for GcCellVec<T> {}

const EXCLUSIVE: i32 = -1;

/// Shared borrow of the contents of a mutable gc container.
///
/// While it is alive, writes to the container will panic.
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

/// Mutable field of a gc object, the gc counterpart of `RefCell`.
///
/// Values are written in the rooted form, and are read back by rooting them
/// in a scope. The rooted form of the cell is the rooted form of `T`.
///
/// A `T` which itself contains mutable gc containers holding gc pointers
/// can't be written, this is a compile-time error. Put such containers
/// behind a [`Member`](crate::Member) instead.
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
	/// Copies the value out, rooting it in `scope`.
	///
	/// # Panics
	///
	/// If the cell is being written.
	pub fn get<'s>(&self, scope: &Scope<'s>) -> T::Rooted<'s> {
		self.borrow().root(scope)
	}

	/// Writes the value, and returns the previous one, rooted in `scope`.
	///
	/// # Panics
	///
	/// If the cell is borrowed.
	pub fn replace<'s>(&self, scope: &Scope<'s>, value: T::Rooted<'_>) -> T::Rooted<'s> {
		let old = self.get(scope);
		self.set(value);
		old
	}
}

impl<T: Rootable> GcCell<T> {
	/// Writes the value.
	///
	/// # Panics
	///
	/// If the cell is borrowed.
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
	/// Borrows the heap form of the value.
	///
	/// # Panics
	///
	/// If the cell is being written.
	pub fn borrow(&self) -> GcRef<'_, T> {
		GcRef::new(&self.borrows, || unsafe { &*self.value.get() })
	}
}

impl<T: NoGc> GcCell<T> {
	/// Mutates the value in place, only available for the values holding no
	/// gc pointers.
	///
	/// # Panics
	///
	/// If the cell is borrowed.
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

/// Error of writing to a write-once slot, which already has a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlreadySet;

/// Write-once field of a gc object, the gc counterpart of `OnceCell`.
///
/// As the value never changes after being set, it can be borrowed directly
/// with no borrow tracking. The rooted form of the cell is
/// `Option<Rooted<T>>`.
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
	/// Borrows the heap form of the value, `None` if it is not set yet.
	pub fn get(&self) -> Option<&T> {
		unsafe { &*self.value.get() }.as_ref()
	}

	/// Whether the value is set.
	pub fn is_set(&self) -> bool {
		self.get().is_some()
	}
}

impl<T: RootClone> GcOnceCell<T> {
	/// Copies the value out, rooting it in `scope`, `None` if it is not set
	/// yet.
	pub fn get_rooted<'s>(&self, scope: &Scope<'s>) -> Option<T::Rooted<'s>> {
		self.get().map(|v| v.root(scope))
	}
}

impl<T: Rootable> GcOnceCell<T> {
	/// Sets the value.
	///
	/// # Errors
	///
	/// If the value is already set.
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

/// Mutable vector field of a gc object.
///
/// Unlike `GcCell<Vec<T>>`, it can be modified element by element, and only
/// the modified part is rescanned by the collector. The rooted form is
/// `Vec<Rooted<T>>`.
///
/// Reading while the vector is being written, or writing while it is
/// [borrowed](Self::borrow), panics. The same restriction on nesting of
/// mutable gc containers as for [`GcCell`] applies.
pub struct GcCellVec<T> {
	items: UnsafeCell<ManuallyDrop<Vec<T, GcAlloc>>>,
	borrows: Cell<i32>,
	epoch: CellEpoch,
	dirty: Cell<(u32, u32)>,
}

unsafe fn trace_dirty<T: Trace>(cell: NonNull<()>, visitor: &mut Visitor<'_>) {
	let vec = unsafe { cell.cast::<GcCellVec<T>>().as_ref() };
	let items = vec.items();
	items.allocator().trace(visitor);
	if T::NEEDS_TRACE {
		let (lo, hi) = vec.dirty.get();
		let (lo, hi) = (lo as usize, (hi as usize).min(items.len()));
		if lo < hi {
			for v in &items[lo..hi] {
				v.trace(visitor);
			}
		}
	}
}

unsafe impl<T: Trace> Trace for GcCellVec<T> {
	const NEEDS_TRACE: bool = true;
	const HAS_CELLS: bool = true;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		let items = self.items();
		items.allocator().trace(visitor);
		if T::NEEDS_TRACE {
			for v in items {
				v.trace(visitor);
			}
		}
	}
}

unsafe impl<T: Rootable> Rootable for GcCellVec<T> {
	type Rooted<'s> = Vec<T::Rooted<'s>>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		let len = rooted.len();
		Self::from_items(len, rooted.into_iter().map(|v| unsafe { T::unroot(v) }))
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		Vec::<T>::visit_locals(rooted, f);
	}
}

impl<T: RootClone> RootClone for GcCellVec<T> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		self.borrow().iter().map(|v| v.root(scope)).collect()
	}
	unsafe fn copy_unrooted(&self) -> Self {
		let items = self.borrow();
		Self::from_items(
			items.len(),
			items.iter().map(|v| unsafe { v.copy_unrooted() }),
		)
	}
}

impl<T> GcCellVec<T> {
	fn from_items(len: usize, items: impl Iterator<Item = T>) -> Self {
		const {
			assert!(
				!mem::needs_drop::<T>(),
				"gc vec elements must not need drop"
			);
		};
		let mut vec = Vec::with_capacity_in(len, GcAlloc::new());
		vec.extend(items);
		Self {
			items: UnsafeCell::new(ManuallyDrop::new(vec)),
			borrows: Cell::new(0),
			epoch: CellEpoch::new(),
			dirty: Cell::new((0, 0)),
		}
	}

	fn items(&self) -> &Vec<T, GcAlloc> {
		unsafe { &*self.items.get() }
	}

	#[allow(clippy::mut_from_ref)]
	unsafe fn items_mut(&self) -> &mut Vec<T, GcAlloc> {
		unsafe { &mut *self.items.get() }
	}

	/// Number of elements.
	pub fn len(&self) -> usize {
		assert_shared(&self.borrows);
		self.items().len()
	}

	/// Whether the vector has no elements.
	pub fn is_empty(&self) -> bool {
		self.len() == 0
	}

	/// Borrows the heap form of the elements.
	pub fn borrow(&self) -> GcRef<'_, [T]> {
		GcRef::new(&self.borrows, || self.items().as_slice())
	}

	/// Reserves the capacity for at least `additional` more elements.
	pub fn reserve(&self, additional: usize)
	where
		T: Trace,
	{
		const { assert_no_cells::<T>() };
		{
			let _guard = ExclusiveGuard::new(&self.borrows);
			unsafe { self.items_mut() }.reserve(additional);
		}
		if self.epoch.record(self, trace_dirty::<T>) {
			self.dirty.set((u32::MAX, 0));
		}
	}

	pub(crate) unsafe fn take_slice(&self) -> GcSlice<T> {
		let vec = {
			let _guard = ExclusiveGuard::new(&self.borrows);
			mem::replace(unsafe { self.items_mut() }, Vec::new_in(GcAlloc::new()))
		};
		GcSlice::from_vec(vec)
	}
}

impl<T: RootClone> GcCellVec<T> {
	/// Copies the element out, rooting it in `scope`, `None` if `idx` is out
	/// of bounds.
	pub fn get<'s>(&self, idx: usize, scope: &Scope<'s>) -> Option<T::Rooted<'s>> {
		self.borrow().get(idx).map(|v| v.root(scope))
	}

	/// Removes the last element, and returns it rooted in `scope`.
	pub fn pop<'s>(&self, scope: &Scope<'s>) -> Option<T::Rooted<'s>> {
		let len = self.len();
		if len == 0 {
			return None;
		}
		const { assert_no_cells::<T>() };
		let last = self.get(len - 1, scope);
		let _guard = ExclusiveGuard::new(&self.borrows);
		drop(unsafe { self.items_mut() }.pop());
		last
	}
}

impl<T: Rootable> GcCellVec<T> {
	/// Appends an element.
	pub fn push(&self, value: T::Rooted<'_>) {
		const { assert_no_cells::<T>() };
		let value = unsafe { T::unroot(value) };
		let idx = {
			let _guard = ExclusiveGuard::new(&self.borrows);
			let items = unsafe { self.items_mut() };
			items.push(value);
			items.len() - 1
		};
		self.written_at(idx);
	}

	#[inline]
	fn written_at(&self, idx: usize) {
		let idx = u32::try_from(idx).expect("gc vec is too long");
		if self.epoch.record(self, trace_dirty::<T>) {
			self.dirty.set((idx, idx + 1));
		} else {
			let (lo, hi) = self.dirty.get();
			self.dirty.set((lo.min(idx), hi.max(idx + 1)));
		}
	}

	/// Replaces the element at `idx`.
	///
	/// # Panics
	///
	/// If `idx` is out of bounds.
	pub fn set(&self, idx: usize, value: T::Rooted<'_>) {
		const { assert_no_cells::<T>() };
		let value = unsafe { T::unroot(value) };
		let old = {
			let _guard = ExclusiveGuard::new(&self.borrows);
			let items = unsafe { self.items_mut() };
			std::mem::replace(&mut items[idx], value)
		};
		self.written_at(idx);
		drop(old);
	}
}

impl<T: fmt::Debug> fmt::Debug for GcCellVec<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_list().entries(self.borrow().iter()).finish()
	}
}
