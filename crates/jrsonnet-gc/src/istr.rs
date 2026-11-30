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

#[repr(C)]
pub(crate) struct StrHeader {
	hash: u64,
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
			let layout = Self::layout((*this.as_ptr()).size as usize);
			alloc::dealloc(this.as_ptr().cast(), layout);
		}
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
	allocated: usize,
}

impl StrPool {
	pub(crate) fn new() -> Self {
		Self {
			table: HashTable::with_capacity(256),
			young: Vec::new(),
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
				hash,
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
			.insert_unique(hash, ptr, |p| unsafe { p.as_ref() }.hash);
		self.young.push(ptr);
		self.allocated += layout.size();
		ptr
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
			for p in mem::take(&mut self.young) {
				if dead(p) {
					let hash = unsafe { p.as_ref() }.hash;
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

crate::unsafe_leaf!(IStr, IBytes);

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
