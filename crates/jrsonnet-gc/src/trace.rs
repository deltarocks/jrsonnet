use std::{
	cell::{Cell, OnceCell, RefCell},
	cmp::{Ordering, Reverse},
	collections::{BTreeMap, BTreeSet, HashMap, HashSet},
	marker::PhantomData,
	num::{
		NonZeroI8, NonZeroI16, NonZeroI32, NonZeroI64, NonZeroI128, NonZeroIsize, NonZeroU8,
		NonZeroU16, NonZeroU32, NonZeroU64, NonZeroU128, NonZeroUsize,
	},
	ptr::NonNull,
	rc::Rc,
	sync::Arc,
	time::Duration,
};

use crate::{
	gcbox::RawGc,
	member::{Member, OptMember},
};

pub struct Visitor<'a> {
	pub(crate) slots: &'a mut Vec<NonNull<RawGc>>,
	pub(crate) external: usize,
	pub(crate) epoch: u32,
}

impl Visitor<'_> {
	pub fn visit<T: ?Sized>(&mut self, member: &Member<T>) {
		self.slots.push(member.slot());
	}
	pub fn external_bytes(&mut self, bytes: usize) {
		self.external += bytes;
	}
	pub(crate) fn visit_raw(&mut self, slot: NonNull<RawGc>) {
		self.slots.push(slot);
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropKind {
	None,
	Deferred,
	Send,
}

#[diagnostic::on_unimplemented(
	message = "`{Self}` is not a gc type",
	note = "derive it with `#[derive(Trace)]`, or `#[derive(Leaf)]` if it holds no gc pointers"
)]
pub unsafe trait Trace: 'static {
	const NEEDS_TRACE: bool = true;
	const HAS_CELLS: bool = false;
	const DROP: DropKind = DropKind::Deferred;
	const NON_MOVING: bool = false;
	fn trace(&self, visitor: &mut Visitor<'_>);
}

#[diagnostic::on_unimplemented(
	message = "`{Self}` may be moved by the gc",
	note = "declare it `#[gc(non_moving)]` to hand out pinned references"
)]
pub unsafe trait NonMoving: crate::GcPointee {}

#[diagnostic::on_unimplemented(
	message = "`{Self}` may hold gc pointers, but is used where it won't be traced",
	note = "contents of `Rc`, `Arc`, `RefCell`, `Cell` and `OnceCell`, set elements, map keys, and `#[gc(leaf)]` or `#[derive(Leaf)]` fields are not traced",
	note = "use `GcCell`, `GcOnceCell`, `GcVec` or `GcMap` for traced containers, and `#[derive(Leaf)]` for plain data"
)]
pub unsafe trait NoGc: Trace {}

#[diagnostic::on_unimplemented(
	message = "drop glue of `{Self}` may not run on a gc worker thread",
	note = "declare the containing type #[gc(drop = deferred)], or make this type send-droppable"
)]
pub unsafe trait SendDrop {}

#[macro_export]
macro_rules! unsafe_leaf {
	($($ty:ty),* $(,)?) => {$(
		unsafe impl $crate::Trace for $ty {
			const NEEDS_TRACE: bool = false;
			#[inline(always)]
			fn trace(&self, _: &mut $crate::Visitor<'_>) {}
		}
		unsafe impl $crate::NoGc for $ty {}
		unsafe impl $crate::Rootable for $ty {
			type Rooted<'s> = Self;
			#[inline(always)]
			unsafe fn unroot(r: Self) -> Self {
				r
			}
			#[inline(always)]
			fn visit_locals(_: &Self, _: &mut dyn FnMut($crate::RawGc)) {}
		}
		impl $crate::RootClone for $ty {
			#[inline(always)]
			fn root(&self, _: &$crate::Scope<'_>) -> Self {
				::core::clone::Clone::clone(self)
			}
			#[inline(always)]
			unsafe fn copy_unrooted(&self) -> Self {
				::core::clone::Clone::clone(self)
			}
		}
		impl<'r> $crate::IntoHeap<'r> for $ty {
			type Heap = $ty;
			#[inline]
			fn into_rooted(self) -> Self {
				self
			}
		}
	)*};
}

unsafe_leaf!(
	(),
	bool,
	char,
	u8,
	u16,
	u32,
	u64,
	u128,
	usize,
	i8,
	i16,
	i32,
	i64,
	i128,
	isize,
	f32,
	f64,
	String,
	Ordering,
	Duration,
	NonZeroU8,
	NonZeroU16,
	NonZeroU32,
	NonZeroU64,
	NonZeroU128,
	NonZeroUsize,
	NonZeroI8,
	NonZeroI16,
	NonZeroI32,
	NonZeroI64,
	NonZeroI128,
	NonZeroIsize,
);

macro_rules! generic_leaf {
	($($name:ident<$param:ident $(: ?$sized:ident)?>),* $(,)?) => {$(
		unsafe impl<$param: $(?$sized +)? NoGc> Trace for $name<$param> {
			const NEEDS_TRACE: bool = false;
			#[inline(always)]
			fn trace(&self, _: &mut Visitor<'_>) {}
		}
		unsafe impl<$param: $(?$sized +)? NoGc> NoGc for $name<$param> {}
		unsafe impl<$param: $(?$sized +)? NoGc> crate::Rootable for $name<$param> {
			type Rooted<'s> = Self;
			#[inline(always)]
			unsafe fn unroot(r: Self) -> Self {
				r
			}
			#[inline(always)]
			fn visit_locals(_: &Self, _: &mut dyn FnMut(RawGc)) {}
		}
		impl<$param: $(?$sized +)? NoGc> crate::RootClone for $name<$param>
		where
			$name<$param>: Clone,
		{
			#[inline(always)]
			fn root(&self, _: &crate::Scope<'_>) -> Self {
				Clone::clone(self)
			}
			#[inline(always)]
			unsafe fn copy_unrooted(&self) -> Self {
				Clone::clone(self)
			}
		}
		impl<$param: $(?$sized +)? NoGc> crate::IntoHeap<'_> for $name<$param> {
			type Heap = Self;
			#[inline]
			fn into_rooted(self) -> Self {
				self
			}
		}
	)*};
}

generic_leaf!(
	Rc<T: ?Sized>,
	Arc<T: ?Sized>,
	PhantomData<T: ?Sized>,
	RefCell<T>,
	OnceCell<T>,
	Reverse<T>,
);

macro_rules! set_leaf {
	($name:ident<$k:ident $(, $s:ident)?> where $($bound:tt)*) => {
		unsafe impl<$k: NoGc $(, $s: 'static)?> Trace for $name<$k $(, $s)?> {
			const NEEDS_TRACE: bool = false;
			#[inline(always)]
			fn trace(&self, _: &mut Visitor<'_>) {}
		}
		unsafe impl<$k: NoGc $(, $s: 'static)?> NoGc for $name<$k $(, $s)?> {}
		unsafe impl<$k: NoGc $(, $s: 'static)?> crate::Rootable for $name<$k $(, $s)?> {
			type Rooted<'s> = Self;
			#[inline(always)]
			unsafe fn unroot(r: Self) -> Self {
				r
			}
			#[inline(always)]
			fn visit_locals(_: &Self, _: &mut dyn FnMut(RawGc)) {}
		}
		impl<$k: NoGc $(, $s: 'static)?> crate::RootClone for $name<$k $(, $s)?>
		where
			$($bound)*
		{
			#[inline(always)]
			fn root(&self, _: &crate::Scope<'_>) -> Self {
				Clone::clone(self)
			}
			#[inline(always)]
			unsafe fn copy_unrooted(&self) -> Self {
				Clone::clone(self)
			}
		}
		impl<$k: NoGc $(, $s: 'static)?> crate::IntoHeap<'_> for $name<$k $(, $s)?> {
			type Heap = Self;
			#[inline]
			fn into_rooted(self) -> Self {
				self
			}
		}
	};
}

set_leaf!(HashSet<K, S> where HashSet<K, S>: Clone);
set_leaf!(BTreeSet<K> where BTreeSet<K>: Clone);

unsafe impl<K: SendDrop, S: SendDrop> SendDrop for HashSet<K, S> {}
unsafe impl<K: SendDrop> SendDrop for BTreeSet<K> {}

unsafe impl<T: NoGc + Copy> Trace for Cell<T> {
	const NEEDS_TRACE: bool = false;
	fn trace(&self, _: &mut Visitor<'_>) {}
}
unsafe impl<T: NoGc + Copy> NoGc for Cell<T> {}
unsafe impl<T: NoGc + Copy> crate::Rootable for Cell<T> {
	type Rooted<'s> = Self;
	unsafe fn unroot(r: Self) -> Self {
		r
	}
	fn visit_locals(_: &Self, _: &mut dyn FnMut(RawGc)) {}
}
impl<T: NoGc + Copy> crate::RootClone for Cell<T> {
	fn root(&self, _: &crate::Scope<'_>) -> Self {
		self.clone()
	}
	unsafe fn copy_unrooted(&self) -> Self {
		self.clone()
	}
}
impl<T: NoGc + Copy> crate::IntoHeap<'_> for Cell<T> {
	type Heap = Self;
	fn into_rooted(self) -> Self {
		self
	}
}

unsafe impl Trace for str {
	const NEEDS_TRACE: bool = false;
	fn trace(&self, _: &mut Visitor<'_>) {}
}
unsafe impl NoGc for str {}

unsafe impl<T: Trace> Trace for [T] {
	const NEEDS_TRACE: bool = T::NEEDS_TRACE;
	const HAS_CELLS: bool = T::HAS_CELLS;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		if T::NEEDS_TRACE {
			visitor.external_bytes(size_of_val(self));
			for v in self {
				v.trace(visitor);
			}
		}
	}
}
unsafe impl<T: NoGc> NoGc for [T] {}

unsafe impl<T: ?Sized + 'static> Trace for Member<T> {
	fn trace(&self, visitor: &mut Visitor<'_>) {
		visitor.visit(self);
	}
}

unsafe impl<T: ?Sized + 'static> Trace for OptMember<T> {
	fn trace(&self, visitor: &mut Visitor<'_>) {
		if let Some(slot) = self.slot() {
			visitor.visit_raw(slot);
		}
	}
}

unsafe impl<T: Trace> Trace for Option<T> {
	const NEEDS_TRACE: bool = T::NEEDS_TRACE;
	const HAS_CELLS: bool = T::HAS_CELLS;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		if let Some(v) = self {
			v.trace(visitor);
		}
	}
}
unsafe impl<T: NoGc> NoGc for Option<T> {}

unsafe impl<T: Trace, E: Trace> Trace for Result<T, E> {
	const NEEDS_TRACE: bool = T::NEEDS_TRACE || E::NEEDS_TRACE;
	const HAS_CELLS: bool = T::HAS_CELLS || E::HAS_CELLS;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		match self {
			Ok(v) => v.trace(visitor),
			Err(e) => e.trace(visitor),
		}
	}
}
unsafe impl<T: NoGc, E: NoGc> NoGc for Result<T, E> {}

unsafe impl<T: Trace + ?Sized> Trace for Box<T> {
	const NEEDS_TRACE: bool = T::NEEDS_TRACE;
	const HAS_CELLS: bool = T::HAS_CELLS;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		(**self).trace(visitor);
	}
}
unsafe impl<T: NoGc + ?Sized> NoGc for Box<T> {}

unsafe impl<T: Trace> Trace for Vec<T> {
	const NEEDS_TRACE: bool = T::NEEDS_TRACE;
	const HAS_CELLS: bool = T::HAS_CELLS;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		self.as_slice().trace(visitor);
	}
}
unsafe impl<T: NoGc> NoGc for Vec<T> {}

unsafe impl<T: Trace, const N: usize> Trace for [T; N] {
	const NEEDS_TRACE: bool = T::NEEDS_TRACE;
	const HAS_CELLS: bool = T::HAS_CELLS;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		self.as_slice().trace(visitor);
	}
}
unsafe impl<T: NoGc, const N: usize> NoGc for [T; N] {}

unsafe impl<K: NoGc, V: Trace, S: 'static> Trace for HashMap<K, V, S> {
	const NEEDS_TRACE: bool = V::NEEDS_TRACE;
	const HAS_CELLS: bool = V::HAS_CELLS;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		if V::NEEDS_TRACE {
			visitor.external_bytes(self.len() * size_of::<(K, V)>());
			for v in self.values() {
				v.trace(visitor);
			}
		}
	}
}
unsafe impl<K: NoGc, V: NoGc, S: 'static> NoGc for HashMap<K, V, S> {}

unsafe impl<K: NoGc, V: Trace> Trace for BTreeMap<K, V> {
	const NEEDS_TRACE: bool = V::NEEDS_TRACE;
	const HAS_CELLS: bool = V::HAS_CELLS;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		if V::NEEDS_TRACE {
			visitor.external_bytes(self.len() * size_of::<(K, V)>());
			for v in self.values() {
				v.trace(visitor);
			}
		}
	}
}
unsafe impl<K: NoGc, V: NoGc> NoGc for BTreeMap<K, V> {}

macro_rules! for_tuples {
	($m:ident) => {
		$m!(A);
		$m!(A B);
		$m!(A B C);
		$m!(A B C D);
		$m!(A B C D E);
		$m!(A B C D E F);
		$m!(A B C D E F G);
		$m!(A B C D E F G H);
		$m!(A B C D E F G H I);
		$m!(A B C D E F G H I J);
		$m!(A B C D E F G H I J K);
		$m!(A B C D E F G H I J K L);
	};
}
pub(crate) use for_tuples;

macro_rules! tuple_trace {
	($($name:ident)+) => {
		unsafe impl<$($name: Trace),+> Trace for ($($name,)+) {
			const NEEDS_TRACE: bool = false $(|| $name::NEEDS_TRACE)+;
			const HAS_CELLS: bool = false $(|| $name::HAS_CELLS)+;
			#[allow(non_snake_case)]
			fn trace(&self, visitor: &mut Visitor<'_>) {
				let ($($name,)+) = self;
				$($name.trace(visitor);)+
			}
		}
		unsafe impl<$($name: NoGc),+> NoGc for ($($name,)+) {}
	};
}

for_tuples!(tuple_trace);

#[diagnostic::do_not_recommend]
unsafe impl<T: ?Sized + 'static> Trace for &'static T {
	const NEEDS_TRACE: bool = false;
	const DROP: DropKind = DropKind::None;
	#[inline]
	fn trace(&self, _: &mut Visitor<'_>) {}
}
#[diagnostic::do_not_recommend]
unsafe impl<T: ?Sized + 'static> NoGc for &'static T {}
#[diagnostic::do_not_recommend]
unsafe impl<T: ?Sized + 'static> crate::Rootable for &'static T {
	type Rooted<'s> = Self;
	#[inline]
	unsafe fn unroot(r: Self) -> Self {
		r
	}
	#[inline]
	fn visit_locals(_: &Self, _: &mut dyn FnMut(RawGc)) {}
}
#[diagnostic::do_not_recommend]
impl<T: ?Sized + 'static> crate::RootClone for &'static T {
	#[inline]
	fn root(&self, _: &crate::Scope<'_>) -> Self {
		self
	}
	#[inline]
	unsafe fn copy_unrooted(&self) -> Self {
		self
	}
}
#[diagnostic::do_not_recommend]
impl<T: ?Sized + 'static> crate::IntoHeap<'_> for &'static T {
	type Heap = Self;
	fn into_rooted(self) -> Self {
		self
	}
}

macro_rules! send_drop {
	($($ty:ty),* $(,)?) => {$(
		unsafe impl SendDrop for $ty {}
	)*};
}

send_drop!(
	(),
	bool,
	char,
	u8,
	u16,
	u32,
	u64,
	u128,
	usize,
	i8,
	i16,
	i32,
	i64,
	i128,
	isize,
	f32,
	f64,
	str,
	String,
	Ordering,
	Duration,
	NonZeroU8,
	NonZeroU16,
	NonZeroU32,
	NonZeroU64,
	NonZeroU128,
	NonZeroUsize,
	NonZeroI8,
	NonZeroI16,
	NonZeroI32,
	NonZeroI64,
	NonZeroI128,
	NonZeroIsize,
	std::hash::RandomState,
);

unsafe impl<H> SendDrop for std::hash::BuildHasherDefault<H> {}
#[diagnostic::do_not_recommend]
unsafe impl<T: ?Sized> SendDrop for &'static T {}
unsafe impl<T: SendDrop> SendDrop for Reverse<T> {}
unsafe impl<T: ?Sized> SendDrop for PhantomData<T> {}
unsafe impl<T: ?Sized> SendDrop for Member<T> {}
unsafe impl<T: ?Sized> SendDrop for OptMember<T> {}
unsafe impl<T: ?Sized + Send + Sync> SendDrop for Arc<T> {}
unsafe impl<T: ?Sized + SendDrop> SendDrop for Box<T> {}
unsafe impl<T: SendDrop> SendDrop for [T] {}
unsafe impl<T: SendDrop, const N: usize> SendDrop for [T; N] {}
unsafe impl<T: SendDrop> SendDrop for Vec<T> {}
unsafe impl<T: SendDrop> SendDrop for Option<T> {}
unsafe impl<T: SendDrop, E: SendDrop> SendDrop for Result<T, E> {}
unsafe impl<T: SendDrop> SendDrop for Cell<T> {}
unsafe impl<T: ?Sized + SendDrop> SendDrop for RefCell<T> {}
unsafe impl<T: SendDrop> SendDrop for OnceCell<T> {}
unsafe impl<K: SendDrop, V: SendDrop, S: SendDrop> SendDrop for HashMap<K, V, S> {}
unsafe impl<K: SendDrop, V: SendDrop> SendDrop for BTreeMap<K, V> {}

macro_rules! tuple_send_drop {
	($($name:ident)+) => {
		unsafe impl<$($name: SendDrop),+> SendDrop for ($($name,)+) {}
	};
}

for_tuples!(tuple_send_drop);
