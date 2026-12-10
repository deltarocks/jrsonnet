use std::{
	cell::{Cell, UnsafeCell},
	collections::HashMap,
	fmt,
	hash::{BuildHasher, Hash, RandomState},
	mem::{self, ManuallyDrop},
	ptr::NonNull,
};

use hashbrown::{Equivalent, HashTable, hash_table::Entry};

use crate::{
	barrier::CellEpoch,
	buffer::GcAlloc,
	cells::{ExclusiveGuard, GcRef, assert_no_cells, assert_shared},
	gcbox::RawGc,
	root::{RootClone, Rootable},
	scope::Scope,
	trace::{SendDrop, Trace, Visitor},
};

/// Mutable hash map field of a gc object.
///
/// Both keys and values may hold gc pointers, and the table itself is
/// allocated in the gc heap. Because of that, keys and values should have no
/// drop glue, which is checked at compile time. The rooted form is
/// `HashMap<Rooted<K>, Rooted<V>, S>`.
///
/// Lookups accept anything [`Equivalent`] to the key, e.g. [`IStr`] for the
/// [`HeapIStr`] keys.
///
/// Reading while the map is being written, or writing while it is borrowed,
/// panics. The same restriction on nesting of mutable gc containers as for
/// [`GcCell`] applies to the values.
///
/// [`IStr`]: crate::IStr
/// [`HeapIStr`]: crate::HeapIStr
/// [`GcCell`]: crate::GcCell
pub struct GcCellMap<K, V, S = RandomState> {
	table: UnsafeCell<ManuallyDrop<HashTable<(K, V), GcAlloc>>>,
	hasher: S,
	borrows: Cell<i32>,
	epoch: CellEpoch,
	dirty: Cell<(u32, u32)>,
}

const ALL_DIRTY: (u32, u32) = (0, u32::MAX);

unsafe fn trace_dirty<K: Trace, V: Trace, S>(cell: NonNull<()>, visitor: &mut Visitor<'_>) {
	let this = unsafe { cell.cast::<GcCellMap<K, V, S>>().as_ref() };
	let table = unsafe { &*this.table.get() };
	table.allocator().trace(visitor);
	let (lo, hi) = this.dirty.get();
	let hi = (hi as usize).min(table.num_buckets());
	for i in lo as usize..hi {
		if let Some((k, v)) = table.get_bucket(i) {
			k.trace(visitor);
			v.trace(visitor);
		}
	}
}

unsafe impl<K: Trace, V: Trace, S: 'static> Trace for GcCellMap<K, V, S> {
	const NEEDS_TRACE: bool = true;
	const HAS_CELLS: bool = true;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		let table = unsafe { &*self.table.get() };
		table.allocator().trace(visitor);
		if K::NEEDS_TRACE || V::NEEDS_TRACE {
			for (k, v) in table.iter() {
				k.trace(visitor);
				v.trace(visitor);
			}
		}
	}
}

unsafe impl<K: SendDrop, V: SendDrop, S: SendDrop> SendDrop for GcCellMap<K, V, S> {}

impl<K, V, S: Default> Default for GcCellMap<K, V, S> {
	fn default() -> Self {
		const {
			assert!(
				!mem::needs_drop::<(K, V)>() && !mem::needs_drop::<S>(),
				"gc map entries must not need drop"
			);
		};
		Self {
			table: UnsafeCell::new(ManuallyDrop::new(HashTable::new_in(GcAlloc::new()))),
			hasher: S::default(),
			borrows: Cell::new(0),
			epoch: CellEpoch::new(),
			dirty: Cell::new((0, 0)),
		}
	}
}

impl<K: Hash, V, S: BuildHasher> GcCellMap<K, V, S> {
	unsafe fn insert_fresh(&self, key: K, value: V) {
		let table = unsafe { &mut *self.table.get() };
		let hash = self.hasher.hash_one(&key);
		table.insert_unique(hash, (key, value), |e| self.hasher.hash_one(&e.0));
	}
}

unsafe impl<K, V, S> Rootable for GcCellMap<K, V, S>
where
	K: Rootable + Hash,
	V: Rootable,
	S: BuildHasher + Default + 'static,
{
	type Rooted<'s> = HashMap<K::Rooted<'s>, V::Rooted<'s>, S>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		let this = Self::default();
		for (k, v) in rooted {
			unsafe { this.insert_fresh(K::unroot(k), V::unroot(v)) };
		}
		this
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		for (k, v) in rooted {
			K::visit_locals(k, f);
			V::visit_locals(v, f);
		}
	}
}

impl<K, V, S> RootClone for GcCellMap<K, V, S>
where
	K: RootClone + Hash,
	for<'s> K::Rooted<'s>: Hash + Eq,
	V: RootClone,
	S: BuildHasher + Default + 'static,
{
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		let table = self.borrow_table();
		table
			.iter()
			.map(|(k, v)| (k.root(scope), v.root(scope)))
			.collect()
	}
	unsafe fn copy_unrooted(&self) -> Self {
		let this = Self::default();
		for (k, v) in self.borrow_table().iter() {
			unsafe { this.insert_fresh(k.copy_unrooted(), v.copy_unrooted()) };
		}
		this
	}
}

impl<K, V, S> GcCellMap<K, V, S> {
	fn borrow_table(&self) -> GcRef<'_, HashTable<(K, V), GcAlloc>> {
		GcRef::new(&self.borrows, || unsafe { &**self.table.get() })
	}

	/// Number of entries.
	pub fn len(&self) -> usize {
		assert_shared(&self.borrows);
		unsafe { &*self.table.get() }.len()
	}

	/// Whether the map has no entries.
	pub fn is_empty(&self) -> bool {
		self.len() == 0
	}

	/// Removes all the entries.
	pub fn clear(&self) {
		let _guard = ExclusiveGuard::new(&self.borrows);
		unsafe { &mut *self.table.get() }.clear();
	}
}

impl<K, V, S: BuildHasher> GcCellMap<K, V, S> {
	/// Whether the map has an entry for the key.
	pub fn contains_key<Q>(&self, key: &Q) -> bool
	where
		Q: ?Sized + Hash + Equivalent<K>,
	{
		self.get_ref(key).is_some()
	}

	/// Borrows the heap form of the value for the key.
	pub fn get_ref<Q>(&self, key: &Q) -> Option<GcRef<'_, V>>
	where
		Q: ?Sized + Hash + Equivalent<K>,
	{
		let hash = self.hasher.hash_one(key);
		assert_shared(&self.borrows);
		let (_, value) = unsafe { &*self.table.get() }.find(hash, |e| key.equivalent(&e.0))?;
		Some(GcRef::new(&self.borrows, || value))
	}

	/// Removes the entry for the key, returns whether it was present.
	pub fn remove<Q>(&self, key: &Q) -> bool
	where
		Q: ?Sized + Hash + Equivalent<K>,
	{
		let hash = self.hasher.hash_one(key);
		let _guard = ExclusiveGuard::new(&self.borrows);
		let table = unsafe { &mut *self.table.get() };
		table
			.find_entry(hash, |e| key.equivalent(&e.0))
			.is_ok_and(|entry| {
				entry.remove();
				true
			})
	}
}

impl<K, V: RootClone, S: BuildHasher> GcCellMap<K, V, S> {
	/// Copies the value for the key out, rooting it in `scope`.
	pub fn get<'s, Q>(&self, key: &Q, scope: &Scope<'s>) -> Option<V::Rooted<'s>>
	where
		Q: ?Sized + Hash + Equivalent<K>,
	{
		self.get_ref(key).map(|v| v.root(scope))
	}

	/// Copies all the entries out, rooting them in `scope`. The order is
	/// unspecified.
	pub fn snapshot<'s>(&self, scope: &Scope<'s>) -> Vec<(K::Rooted<'s>, V::Rooted<'s>)>
	where
		K: RootClone,
	{
		self.borrow_table()
			.iter()
			.map(|(k, v)| (k.root(scope), v.root(scope)))
			.collect()
	}
}

impl<K, V, S> GcCellMap<K, V, S>
where
	K: Rootable + Hash + Eq,
	V: Rootable,
	S: BuildHasher + 'static,
{
	/// Inserts an entry, replacing the value if the key is already present.
	pub fn insert(&self, key: K::Rooted<'_>, value: V::Rooted<'_>) {
		const { assert_no_cells::<V>() };
		let key = unsafe { K::unroot(key) };
		let value = unsafe { V::unroot(value) };
		let hash = self.hasher.hash_one(&key);
		let (index, resized) = {
			let _guard = ExclusiveGuard::new(&self.borrows);
			let table = unsafe { &mut *self.table.get() };
			let buckets = table.num_buckets();
			let entry = match table.entry(hash, |e| e.0 == key, |e| self.hasher.hash_one(&e.0)) {
				Entry::Occupied(mut entry) => {
					entry.get_mut().1 = value;
					entry
				}
				Entry::Vacant(entry) => entry.insert((key, value)),
			};
			let index = entry.bucket_index();
			(index, table.num_buckets() != buckets)
		};
		self.written_at(index, resized);
	}

	/// Inserts an entry without checking if the key is already present.
	///
	/// The map should not contain the key, otherwise it ends up with a
	/// duplicate entry, and which one of them is returned by the lookups is
	/// not specified.
	pub fn insert_unique(&self, key: K::Rooted<'_>, value: V::Rooted<'_>) {
		const { assert_no_cells::<V>() };
		let key = unsafe { K::unroot(key) };
		let value = unsafe { V::unroot(value) };
		let hash = self.hasher.hash_one(&key);
		let (index, resized) = {
			let _guard = ExclusiveGuard::new(&self.borrows);
			let table = unsafe { &mut *self.table.get() };
			debug_assert!(table.find(hash, |e| e.0 == key).is_none());
			let buckets = table.num_buckets();
			let entry = table.insert_unique(hash, (key, value), |e| self.hasher.hash_one(&e.0));
			let index = entry.bucket_index();
			(index, table.num_buckets() != buckets)
		};
		self.written_at(index, resized);
	}

	fn written_at(&self, index: usize, resized: bool) {
		#[allow(clippy::cast_possible_truncation)]
		let index = index as u32;
		let range = if self.epoch.record(self, trace_dirty::<K, V, S>) {
			(index, index + 1)
		} else {
			let (lo, hi) = self.dirty.get();
			(lo.min(index), hi.max(index + 1))
		};
		self.dirty.set(if resized { ALL_DIRTY } else { range });
	}
}

impl<K: fmt::Debug, V: fmt::Debug, S> fmt::Debug for GcCellMap<K, V, S> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_map()
			.entries(self.borrow_table().iter().map(|(k, v)| (k, v)))
			.finish()
	}
}

pub struct GcMap<K, V, S = RandomState> {
	table: ManuallyDrop<HashTable<(K, V), GcAlloc>>,
	hasher: S,
}

unsafe impl<K, V, S> SendDrop for GcMap<K, V, S> {}

impl<K: Hash + Eq, V, S: BuildHasher + Default> GcMap<K, V, S> {
	unsafe fn from_heap_iter(items: impl IntoIterator<Item = (K, V)>) -> Self {
		const {
			assert!(
				!mem::needs_drop::<(K, V)>() && !mem::needs_drop::<S>(),
				"gc map entries must not need drop"
			);
		};
		let items = items.into_iter();
		let hasher = S::default();
		let mut table = HashTable::with_capacity_in(items.size_hint().0, GcAlloc::new());
		for (key, value) in items {
			let hash = hasher.hash_one(&key);
			match table.entry(hash, |e: &(K, V)| e.0 == key, |e| hasher.hash_one(&e.0)) {
				Entry::Occupied(mut entry) => entry.get_mut().1 = value,
				Entry::Vacant(entry) => {
					entry.insert((key, value));
				}
			}
		}
		Self {
			table: ManuallyDrop::new(table),
			hasher,
		}
	}
}

unsafe impl<K: Trace, V: Trace, S: 'static> Trace for GcMap<K, V, S> {
	const NEEDS_TRACE: bool = true;
	const HAS_CELLS: bool = K::HAS_CELLS || V::HAS_CELLS;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		self.table.allocator().trace(visitor);
		if K::NEEDS_TRACE || V::NEEDS_TRACE {
			for (k, v) in self.table.iter() {
				k.trace(visitor);
				v.trace(visitor);
			}
		}
	}
}

unsafe impl<K, V, S> Rootable for GcMap<K, V, S>
where
	K: Rootable + Hash + Eq,
	V: Rootable,
	S: BuildHasher + Default + 'static,
{
	type Rooted<'s> = HashMap<K::Rooted<'s>, V::Rooted<'s>, S>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		unsafe {
			Self::from_heap_iter(
				rooted
					.into_iter()
					.map(|(k, v)| (K::unroot(k), V::unroot(v))),
			)
		}
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		for (k, v) in rooted {
			K::visit_locals(k, f);
			V::visit_locals(v, f);
		}
	}
}

impl<K, V, S> RootClone for GcMap<K, V, S>
where
	K: RootClone + Hash + Eq,
	for<'s> K::Rooted<'s>: Hash + Eq,
	V: RootClone,
	S: BuildHasher + Default + 'static,
{
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		self.iter()
			.map(|(k, v)| (k.root(scope), v.root(scope)))
			.collect()
	}
	unsafe fn copy_unrooted(&self) -> Self {
		unsafe {
			Self::from_heap_iter(
				self.iter()
					.map(|(k, v)| (k.copy_unrooted(), v.copy_unrooted())),
			)
		}
	}
}

impl<K, V, S> GcMap<K, V, S> {
	pub fn len(&self) -> usize {
		self.table.len()
	}

	pub fn is_empty(&self) -> bool {
		self.table.is_empty()
	}

	pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
		self.table.iter().map(|(k, v)| (k, v))
	}
}

impl<K, V, S: BuildHasher> GcMap<K, V, S> {
	pub fn get_ref<Q>(&self, key: &Q) -> Option<&V>
	where
		Q: ?Sized + Hash + Equivalent<K>,
	{
		let hash = self.hasher.hash_one(key);
		self.table
			.find(hash, |e| key.equivalent(&e.0))
			.map(|(_, v)| v)
	}

	pub fn contains_key<Q>(&self, key: &Q) -> bool
	where
		Q: ?Sized + Hash + Equivalent<K>,
	{
		self.get_ref(key).is_some()
	}
}

impl<K, V: RootClone, S: BuildHasher> GcMap<K, V, S> {
	pub fn get<'s, Q>(&self, key: &Q, scope: &Scope<'s>) -> Option<V::Rooted<'s>>
	where
		Q: ?Sized + Hash + Equivalent<K>,
	{
		self.get_ref(key).map(|v| v.root(scope))
	}
}

impl<K: fmt::Debug, V: fmt::Debug, S> fmt::Debug for GcMap<K, V, S> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_map().entries(self.iter()).finish()
	}
}
