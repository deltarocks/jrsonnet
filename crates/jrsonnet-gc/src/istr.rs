use std::{
	alloc::{self, Layout},
	borrow::Cow,
	cell::Cell,
	cmp, fmt,
	hash::{BuildHasher, Hash, Hasher},
	mem,
	ops::Deref,
	ptr::{self, NonNull},
	slice, str,
	sync::atomic::{AtomicU32, Ordering},
};

use hashbrown::HashTable;
use rustc_hash::FxBuildHasher;

use crate::{
	gcbox::RawGc,
	root::{RootClone, Rootable},
	scope::Scope,
	thread,
	trace::{DropKind, SendDrop, Trace, Visitor},
};

const UTF8: u32 = 1;
const ORPHAN: u32 = 2;
const LOOSE: u32 = 4;
const FORWARD: u32 = 8;

#[repr(C)]
pub(crate) struct StrHeader {
	hash: Cell<u64>,
	size: u32,
	refs: Cell<u32>,
	flags: Cell<u32>,
	mark: AtomicU32,
}

impl StrHeader {
	fn layout(size: usize) -> Layout {
		Layout::new::<Self>()
			.extend(Layout::array::<u8>(size).expect("string too large"))
			.expect("string too large")
			.0
			.pad_to_align()
	}

	unsafe fn bytes<'a>(this: NonNull<Self>) -> &'a [u8] {
		unsafe {
			slice::from_raw_parts(
				this.as_ptr().add(1).cast::<u8>(),
				(*this.as_ptr()).size as usize,
			)
		}
	}

	unsafe fn free(this: NonNull<Self>) {
		unsafe {
			let header = this.as_ref();
			if header.flags.get() & FORWARD != 0 {
				Self::release(Self::forward_target(this));
			}
			let layout = Self::layout((*this.as_ptr()).size as usize);
			alloc::dealloc(this.as_ptr().cast(), layout);
		}
	}

	#[expect(
		clippy::cast_possible_truncation,
		reason = "the value is a pointer, stored by promote"
	)]
	unsafe fn forward_target(this: NonNull<Self>) -> NonNull<Self> {
		unsafe { NonNull::new_unchecked(this.as_ref().hash.get() as usize as *mut Self) }
	}

	unsafe fn retain(this: NonNull<Self>) {
		let header = unsafe { this.as_ref() };
		header.refs.set(header.refs.get() + 1);
	}

	unsafe fn release(this: NonNull<Self>) {
		let header = unsafe { this.as_ref() };
		let refs = header.refs.get() - 1;
		header.refs.set(refs);
		if refs == 0 && header.flags.get() & ORPHAN != 0 {
			unsafe { Self::free(this) };
		}
	}

	fn is_utf8(this: NonNull<Self>) -> bool {
		let header = unsafe { this.as_ref() };
		if header.flags.get() & UTF8 != 0 {
			return true;
		}
		if str::from_utf8(unsafe { Self::bytes(this) }).is_ok() {
			header.flags.set(header.flags.get() | UTF8);
			true
		} else {
			false
		}
	}
}

pub(crate) struct StrPool {
	table: HashTable<NonNull<StrHeader>>,
	young: Vec<NonNull<StrHeader>>,
	loose_young: Vec<NonNull<StrHeader>>,
	loose_old: Vec<NonNull<StrHeader>>,
	allocated: usize,
}

impl StrPool {
	pub(crate) fn new() -> Self {
		Self {
			table: HashTable::with_capacity(256),
			young: Vec::new(),
			loose_young: Vec::new(),
			loose_old: Vec::new(),
			allocated: 0,
		}
	}

	pub(crate) fn intern(&mut self, bytes: &[u8], utf8: bool) -> NonNull<StrHeader> {
		let hash = FxBuildHasher.hash_one(bytes);
		if let Some(found) = self
			.table
			.find(hash, |p| unsafe { StrHeader::bytes(*p) } == bytes)
		{
			let found = *found;
			unsafe { StrHeader::retain(found) };
			if utf8 {
				let header = unsafe { found.as_ref() };
				header.flags.set(header.flags.get() | UTF8);
			}
			return found;
		}
		let size = u32::try_from(bytes.len()).expect("string larger than 4GB");
		let layout = StrHeader::layout(bytes.len());
		let ptr = NonNull::new(unsafe { alloc::alloc(layout) })
			.unwrap_or_else(|| alloc::handle_alloc_error(layout))
			.cast::<StrHeader>();
		unsafe {
			ptr.write(StrHeader {
				hash: Cell::new(hash),
				size,
				refs: Cell::new(1),
				flags: Cell::new(if utf8 { UTF8 } else { 0 }),
				mark: AtomicU32::new(0),
			});
			ptr::copy_nonoverlapping(
				bytes.as_ptr(),
				ptr.as_ptr().add(1).cast::<u8>(),
				bytes.len(),
			);
		}
		self.table
			.insert_unique(hash, ptr, |p| unsafe { p.as_ref() }.hash.get());
		self.young.push(ptr);
		self.allocated += layout.size();
		ptr
	}

	pub(crate) fn alloc_loose(&mut self, bytes: &[u8]) -> NonNull<StrHeader> {
		let size = u32::try_from(bytes.len()).expect("string larger than 4GB");
		let layout = StrHeader::layout(bytes.len());
		let ptr = NonNull::new(unsafe { alloc::alloc(layout) })
			.unwrap_or_else(|| alloc::handle_alloc_error(layout))
			.cast::<StrHeader>();
		unsafe {
			ptr.write(StrHeader {
				hash: Cell::new(0),
				size,
				refs: Cell::new(1),
				flags: Cell::new(UTF8 | LOOSE),
				mark: AtomicU32::new(0),
			});
			ptr::copy_nonoverlapping(
				bytes.as_ptr(),
				ptr.as_ptr().add(1).cast::<u8>(),
				bytes.len(),
			);
		}
		self.loose_young.push(ptr);
		self.allocated += layout.size();
		ptr
	}

	pub(crate) fn lookup(&self, bytes: &[u8]) -> Option<NonNull<StrHeader>> {
		let hash = FxBuildHasher.hash_one(bytes);
		let found = *self
			.table
			.find(hash, |p| unsafe { StrHeader::bytes(*p) } == bytes)?;
		unsafe { StrHeader::retain(found) };
		Some(found)
	}

	pub(crate) fn promote(
		&mut self,
		p: NonNull<StrHeader>,
		insert: bool,
	) -> Option<NonNull<StrHeader>> {
		let header = unsafe { p.as_ref() };
		let flags = header.flags.get();
		if flags & LOOSE == 0 {
			unsafe { StrHeader::retain(p) };
			return Some(p);
		}
		if flags & FORWARD != 0 {
			let c = unsafe { StrHeader::forward_target(p) };
			unsafe { StrHeader::retain(c) };
			return Some(c);
		}
		let bytes = unsafe { StrHeader::bytes(p) };
		let hash = FxBuildHasher.hash_one(bytes);
		if let Some(found) = self
			.table
			.find(hash, |q| unsafe { StrHeader::bytes(*q) } == bytes)
		{
			let c = *found;
			unsafe {
				StrHeader::retain(c);
				StrHeader::retain(c);
				header.hash.set(c.as_ptr() as usize as u64);
			}
			header.flags.set(flags | FORWARD);
			return Some(c);
		}
		if !insert {
			return None;
		}
		header.hash.set(hash);
		header.flags.set(flags & !LOOSE);
		self.table
			.insert_unique(hash, p, |q| unsafe { q.as_ref() }.hash.get());
		unsafe { StrHeader::retain(p) };
		Some(p)
	}

	pub(crate) fn take_allocated(&mut self) -> usize {
		mem::take(&mut self.allocated)
	}

	pub(crate) fn sweep(&mut self, epoch: u32, minor: bool) {
		let dead = |p: NonNull<StrHeader>| {
			let header = unsafe { p.as_ref() };
			header.refs.get() == 0 && header.mark.load(Ordering::Relaxed) != epoch
		};
		if minor {
			for p in mem::take(&mut self.loose_young) {
				if unsafe { p.as_ref() }.flags.get() & LOOSE == 0 {
					continue;
				}
				if dead(p) {
					unsafe { StrHeader::free(p) };
				} else {
					self.loose_old.push(p);
				}
			}
		} else {
			self.loose_old.append(&mut self.loose_young);
			self.loose_old.retain(|p| {
				if unsafe { p.as_ref() }.flags.get() & LOOSE == 0 {
					false
				} else if dead(*p) {
					unsafe { StrHeader::free(*p) };
					false
				} else {
					true
				}
			});
		}
		if minor {
			for p in mem::take(&mut self.young) {
				if dead(p) {
					let hash = unsafe { p.as_ref() }.hash.get();
					if let Ok(entry) = self.table.find_entry(hash, |q| *q == p) {
						entry.remove();
					}
					unsafe { StrHeader::free(p) };
				}
			}
		} else {
			self.table.retain(|p| {
				if dead(*p) {
					unsafe { StrHeader::free(*p) };
					false
				} else {
					true
				}
			});
			self.young.clear();
		}
	}

	pub(crate) fn orphan_all(&mut self) {
		for p in self.loose_young.drain(..).chain(self.loose_old.drain(..)) {
			let header = unsafe { p.as_ref() };
			if header.flags.get() & LOOSE == 0 {
				continue;
			}
			if header.refs.get() == 0 {
				unsafe { StrHeader::free(p) };
			} else {
				header.flags.set(header.flags.get() | ORPHAN);
			}
		}
		for p in self.table.drain() {
			let header = unsafe { p.as_ref() };
			if header.refs.get() == 0 {
				unsafe { StrHeader::free(p) };
			} else {
				header.flags.set(header.flags.get() | ORPHAN);
			}
		}
		self.young.clear();
	}

	pub(crate) fn len(&self) -> usize {
		self.table.len()
	}
}

fn intern(bytes: &[u8], utf8: bool) -> NonNull<StrHeader> {
	let heap = thread::current_or_new_heap().expect("no gc heap for string interning");
	unsafe { heap.as_ref() }.intern(bytes, utf8)
}

impl Visitor<'_> {
	#[inline]
	pub(crate) fn visit_str(&self, header: NonNull<StrHeader>) {
		unsafe { header.as_ref() }
			.mark
			.store(self.epoch, Ordering::Relaxed);
	}
}

/// Interned string
///
/// Provides O(1) comparsions and hashing, cheap copy, and cheap conversion to [`IBytes`]
///
/// Strings are interned in the pool of the current thread heap. The handle is
/// reference counted, and keeps the string alive on its own, so it can be
/// held outside of any scope, but it can't be sent to another thread. Inside
/// of the gc objects, the string is stored as [`HeapIStr`].
pub struct IStr(NonNull<StrHeader>);

impl IStr {
	/// Interned empty string.
	#[must_use]
	pub fn empty() -> Self {
		"".into()
	}

	/// The string contents.
	#[must_use]
	pub fn as_str(&self) -> &str {
		self
	}

	/// Converts to the interned byte array with the same contents, without
	/// copying.
	#[must_use]
	pub fn cast_bytes(self) -> IBytes {
		let ptr = self.0;
		mem::forget(self);
		IBytes(ptr)
	}

	/// Length of the string in bytes.
	pub fn len32(&self) -> u32 {
		unsafe { self.0.as_ref() }.size
	}
}

impl Clone for IStr {
	fn clone(&self) -> Self {
		unsafe { StrHeader::retain(self.0) };
		Self(self.0)
	}
}

impl Drop for IStr {
	fn drop(&mut self) {
		unsafe { StrHeader::release(self.0) };
	}
}

impl Deref for IStr {
	type Target = str;
	fn deref(&self) -> &str {
		unsafe { str::from_utf8_unchecked(StrHeader::bytes(self.0)) }
	}
}

impl PartialEq for IStr {
	fn eq(&self, other: &Self) -> bool {
		self.0 == other.0
	}
}

impl Eq for IStr {}

impl PartialEq<str> for IStr {
	fn eq(&self, other: &str) -> bool {
		self.as_str() == other
	}
}

impl PartialOrd for IStr {
	fn partial_cmp(&self, other: &Self) -> Option<cmp::Ordering> {
		Some(self.cmp(other))
	}
}

impl Ord for IStr {
	fn cmp(&self, other: &Self) -> cmp::Ordering {
		self.as_str().cmp(other.as_str())
	}
}

impl Hash for IStr {
	fn hash<H: Hasher>(&self, state: &mut H) {
		state.write_usize(self.0.addr().get());
	}
}

impl fmt::Debug for IStr {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Debug::fmt(self.as_str(), f)
	}
}

impl fmt::Display for IStr {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Display::fmt(self.as_str(), f)
	}
}

/// Interned byte array
///
/// Shares the pool with [`IStr`]: a string and a byte array with the same
/// contents are the same allocation. Inside of the gc objects, it is stored
/// as [`HeapIBytes`].
pub struct IBytes(NonNull<StrHeader>);

impl IBytes {
	/// Converts to the interned string without copying, `None` if the
	/// contents are not valid utf-8.
	#[must_use]
	pub fn cast_str(self) -> Option<IStr> {
		if StrHeader::is_utf8(self.0) {
			let ptr = self.0;
			mem::forget(self);
			Some(IStr(ptr))
		} else {
			None
		}
	}

	/// The array contents.
	#[must_use]
	pub fn as_slice(&self) -> &[u8] {
		self
	}
}

impl Clone for IBytes {
	fn clone(&self) -> Self {
		unsafe { StrHeader::retain(self.0) };
		Self(self.0)
	}
}

impl Drop for IBytes {
	fn drop(&mut self) {
		unsafe { StrHeader::release(self.0) };
	}
}

impl Deref for IBytes {
	type Target = [u8];
	fn deref(&self) -> &[u8] {
		unsafe { StrHeader::bytes(self.0) }
	}
}

impl PartialEq for IBytes {
	fn eq(&self, other: &Self) -> bool {
		self.0 == other.0
	}
}

impl Eq for IBytes {}

impl PartialOrd for IBytes {
	fn partial_cmp(&self, other: &Self) -> Option<cmp::Ordering> {
		Some(self.cmp(other))
	}
}

impl Ord for IBytes {
	fn cmp(&self, other: &Self) -> cmp::Ordering {
		self.as_slice().cmp(other.as_slice())
	}
}

impl Hash for IBytes {
	fn hash<H: Hasher>(&self, state: &mut H) {
		state.write_usize(self.0.addr().get());
	}
}

impl fmt::Debug for IBytes {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Debug::fmt(self.as_slice(), f)
	}
}

/// Interns a byte array in the pool of the current thread heap, the heap is
/// created if the thread has none yet.
///
/// # Panics
///
/// If the heap can't be created, or the thread is exiting.
#[must_use]
pub fn intern_bytes(bytes: &[u8]) -> IBytes {
	IBytes(intern(bytes, false))
}

/// Interns a string in the pool of the current thread heap, the heap is
/// created if the thread has none yet.
///
/// # Panics
///
/// If the heap can't be created, or the thread is exiting.
#[must_use]
pub fn intern_str(s: &str) -> IStr {
	IStr(intern(s.as_bytes(), true))
}

impl<'c> From<Cow<'c, str>> for IStr {
	fn from(v: Cow<'c, str>) -> Self {
		intern_str(&v)
	}
}

impl From<&str> for IStr {
	fn from(v: &str) -> Self {
		intern_str(v)
	}
}

impl From<String> for IStr {
	fn from(s: String) -> Self {
		intern_str(&s)
	}
}

impl From<&String> for IStr {
	fn from(s: &String) -> Self {
		intern_str(s)
	}
}

impl From<char> for IStr {
	fn from(value: char) -> Self {
		let mut buf = [0; 4];
		intern_str(value.encode_utf8(&mut buf))
	}
}

impl From<&[u8]> for IBytes {
	fn from(v: &[u8]) -> Self {
		intern_bytes(v)
	}
}

/// Loose string: a string of the current thread heap, which is not interned
/// (yet).
///
/// Creating it costs an allocation and a copy, with no hashing and no pool
/// lookup, so it is the cheaper choice for the computed strings which are
/// unlikely to repeat, or to be used as a key. Unlike [`IStr`], it has no
/// O(1) comparison or hashing.
///
/// It is promoted to the interned string on demand by [`intern`](Self::intern)
/// and [`lookup`](Self::lookup), and the result is remembered, so the second
/// promotion of the same string is a flag check.
///
/// The handle is reference counted in the same way as [`IStr`], and inside
/// of the gc objects the string is stored as [`HeapLStr`].
pub struct LStr(NonNull<StrHeader>);

impl LStr {
	/// Copies the string to the current thread heap, the heap is created if
	/// the thread has none yet.
	///
	/// # Panics
	///
	/// If the heap can't be created, or the thread is exiting.
	#[must_use]
	pub fn new(s: &str) -> Self {
		let heap = thread::current_or_new_heap().expect("no gc heap for strings");
		Self(unsafe { heap.as_ref() }.alloc_loose(s.as_bytes()))
	}

	/// The string contents.
	#[must_use]
	pub fn as_str(&self) -> &str {
		self
	}

	fn orphan(&self) -> bool {
		unsafe { self.0.as_ref() }.flags.get() & ORPHAN != 0
	}

	/// Interns the string.
	///
	/// If the pool has no equal string, this very allocation becomes the
	/// interned string, with nothing copied. Otherwise the equal string is
	/// returned, and remembered for the next call.
	///
	/// # Panics
	///
	/// Same as [`new`](Self::new).
	#[must_use]
	pub fn intern(&self) -> IStr {
		if self.orphan() {
			return intern_str(self);
		}
		let heap = thread::current_or_new_heap().expect("no gc heap for strings");
		IStr(
			unsafe { heap.as_ref() }
				.promote(self.0, true)
				.expect("inserted"),
		)
	}

	/// Returns the interned string equal to this one, `None` if the pool
	/// has no such string. Nothing is added to the pool.
	///
	/// Every key of a live object is interned, so `None` means that no
	/// object has a field with this name.
	///
	/// # Panics
	///
	/// Same as [`new`](Self::new).
	#[must_use]
	pub fn lookup(&self) -> Option<IStr> {
		if self.orphan() {
			return lookup_str(self);
		}
		let heap = thread::current_or_new_heap().expect("no gc heap for strings");
		unsafe { heap.as_ref() }.promote(self.0, false).map(IStr)
	}
}

/// Returns the interned string with the given contents, `None` if the pool
/// of the current thread heap has no such string. Nothing is added to the
/// pool.
///
/// # Panics
///
/// If the heap can't be created, or the thread is exiting.
#[must_use]
pub fn lookup_str(s: &str) -> Option<IStr> {
	let heap = thread::current_or_new_heap().expect("no gc heap for strings");
	unsafe { heap.as_ref() }.lookup(s.as_bytes()).map(IStr)
}

impl Clone for LStr {
	fn clone(&self) -> Self {
		unsafe { StrHeader::retain(self.0) };
		Self(self.0)
	}
}

impl Drop for LStr {
	fn drop(&mut self) {
		unsafe { StrHeader::release(self.0) };
	}
}

impl Deref for LStr {
	type Target = str;
	fn deref(&self) -> &str {
		unsafe { str::from_utf8_unchecked(StrHeader::bytes(self.0)) }
	}
}

impl fmt::Debug for LStr {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Debug::fmt(self.as_str(), f)
	}
}

/// Heap form of [`LStr`], for storing loose strings in gc objects, see
/// [`HeapIStr`].
#[repr(transparent)]
pub struct HeapLStr(NonNull<StrHeader>);

unsafe impl Trace for HeapLStr {
	const DROP: DropKind = DropKind::None;
	#[inline]
	fn trace(&self, visitor: &mut Visitor<'_>) {
		visitor.visit_str(self.0);
	}
}

unsafe impl SendDrop for HeapLStr {}

unsafe impl Rootable for HeapLStr {
	type Rooted<'s> = LStr;
	#[inline]
	unsafe fn unroot(rooted: LStr) -> Self {
		let ptr = rooted.0;
		drop(rooted);
		Self(ptr)
	}
	#[inline]
	fn visit_locals(_: &LStr, _: &mut dyn FnMut(RawGc)) {}
}

impl RootClone for HeapLStr {
	#[inline]
	fn root(&self, _: &Scope<'_>) -> LStr {
		unsafe { StrHeader::retain(self.0) };
		LStr(self.0)
	}
	#[inline]
	unsafe fn copy_unrooted(&self) -> Self {
		Self(self.0)
	}
}

impl Deref for HeapLStr {
	type Target = str;
	fn deref(&self) -> &str {
		unsafe { str::from_utf8_unchecked(StrHeader::bytes(self.0)) }
	}
}

impl fmt::Debug for HeapLStr {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Debug::fmt(&**self, f)
	}
}

crate::unsafe_leaf!(IStr, IBytes, LStr);

macro_rules! heap_str {
	($(#[$meta:meta])* $heap:ident, $owned:ident, $target:ty) => {
		$(#[$meta])*
		#[repr(transparent)]
		pub struct $heap(NonNull<StrHeader>);

		unsafe impl Trace for $heap {
			const DROP: DropKind = DropKind::None;
			#[inline]
			fn trace(&self, visitor: &mut Visitor<'_>) {
				visitor.visit_str(self.0);
			}
		}

		unsafe impl SendDrop for $heap {}

		unsafe impl Rootable for $heap {
			type Rooted<'s> = $owned;
			#[inline]
			unsafe fn unroot(rooted: $owned) -> Self {
				let ptr = rooted.0;
				drop(rooted);
				Self(ptr)
			}
			#[inline]
			fn visit_locals(_: &$owned, _: &mut dyn FnMut(RawGc)) {}
		}

		impl RootClone for $heap {
			#[inline]
			fn root(&self, _: &Scope<'_>) -> $owned {
				self.to_owned_handle()
			}
			#[inline]
			unsafe fn copy_unrooted(&self) -> Self {
				Self(self.0)
			}
		}

		impl $heap {
			/// Creates an owned handle for the same interned value, with no
			/// scope needed.
			#[inline]
			pub fn to_owned_handle(&self) -> $owned {
				unsafe { StrHeader::retain(self.0) };
				$owned(self.0)
			}
		}

		impl Deref for $heap {
			type Target = $target;
			fn deref(&self) -> &$target {
				let owned = mem::ManuallyDrop::new($owned(self.0));
				unsafe { &*ptr::from_ref::<$target>(&**owned) }
			}
		}

		impl PartialEq for $heap {
			fn eq(&self, other: &Self) -> bool {
				self.0 == other.0
			}
		}

		impl Eq for $heap {}

		impl PartialEq<$owned> for $heap {
			fn eq(&self, other: &$owned) -> bool {
				self.0 == other.0
			}
		}

		impl Hash for $heap {
			fn hash<H: Hasher>(&self, state: &mut H) {
				state.write_usize(self.0.addr().get());
			}
		}

		impl fmt::Debug for $heap {
			fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
				fmt::Debug::fmt(&**self, f)
			}
		}
	};
}

heap_str!(
	/// Heap form of [`IStr`], for storing interned strings in gc objects.
	///
	/// Unlike [`IStr`], it is not reference counted: the string is kept
	/// alive by the collector, for as long as the containing object is
	/// reachable. It has no drop glue.
	HeapIStr,
	IStr,
	str
);
heap_str!(
	/// Heap form of [`IBytes`], for storing interned byte arrays in gc
	/// objects, see [`HeapIStr`].
	HeapIBytes,
	IBytes,
	[u8]
);

impl hashbrown::Equivalent<HeapIStr> for IStr {
	fn equivalent(&self, key: &HeapIStr) -> bool {
		self.0 == key.0
	}
}

impl hashbrown::Equivalent<HeapIBytes> for IBytes {
	fn equivalent(&self, key: &HeapIBytes) -> bool {
		self.0 == key.0
	}
}
