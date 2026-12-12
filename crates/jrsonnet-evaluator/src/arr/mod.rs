use std::{
	any::Any,
	fmt::{self},
	num::NonZeroU32,
	ops::{Bound, RangeBounds},
};

use jrsonnet_gc::{DynCoerce, GcCellVec, IntoHeap, Local, Member, Scope, Trace, fresh, scope};

use crate::{Context, HeapVal, LocalVal, Result, Thunk, function::NativeFn, typed::IntoUntyped};

mod spec;
pub use spec::{ArrayLike, *};

#[derive(Trace)]
#[gc(rooted = LocalArr, rooted_derive(Clone, Copy))]
pub struct HeapArr(Member<dyn ArrayLike>);

impl fmt::Debug for HeapArr {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Debug::fmt(&self.0, f)
	}
}

impl fmt::Debug for LocalArr<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Debug::fmt(&*self.0, f)
	}
}

impl<'s> LocalArr<'s> {
	pub(crate) const fn from_local(local: Local<'s, dyn ArrayLike>) -> Self {
		Self(local)
	}
	pub(crate) const fn local(self) -> Local<'s, dyn ArrayLike> {
		self.0
	}
	pub fn new<'r, R>(s: &mut Scope<'s>, value: R) -> Self
	where
		R: IntoHeap<'r>,
		dyn ArrayLike: DynCoerce<R::Heap>,
	{
		Self(s.alloc_dyn::<dyn ArrayLike, R>(value))
	}

	pub fn empty(s: &mut Scope<'s>) -> Self {
		Self::new(s, ())
	}

	pub fn eager(s: &mut Scope<'s>, values: Vec<LocalVal<'s>>) -> Self {
		if values.is_empty() {
			return Self::empty(s);
		}
		Self::new(s, EagerArrayRooted(values))
	}

	pub fn eager_from_cell_vec(s: &mut Scope<'s>, values: Local<'s, GcCellVec<HeapVal>>) -> Self {
		if values.is_empty() {
			return Self::empty(s);
		}
		Self(s.build_dyn::<dyn ArrayLike, _>(|b| fresh!(b, EagerArray(b.take(&values)))))
	}

	pub fn lazy(s: &mut Scope<'s>, values: Vec<Thunk<'s>>) -> Self {
		if values.is_empty() {
			return Self::empty(s);
		}
		Self::new(s, LazyArrayRooted(values))
	}

	pub fn chars(s: &mut Scope<'s>, chars: impl Iterator<Item = char>) -> Self {
		Self::new(s, CharArray(chars.collect()))
	}

	pub fn from_typed<T: IntoUntyped<'s>>(s: &mut Scope<'s>, values: Vec<T>) -> Result<Self> {
		let mut out = Vec::with_capacity(values.len());
		for v in values {
			out.push(v.into_untyped(s)?);
		}
		Ok(Self::eager(s, out))
	}

	pub fn expr(
		s: &mut Scope<'s>,
		ctx: Context<'s>,
		exprs: crate::lir::Lir<'s, [crate::lir::ExprId]>,
	) -> Self {
		Self::new(s, ExprArray::rooted(ctx, exprs))
	}

	pub fn repeated(s: &mut Scope<'s>, data: Self, repeats: u32) -> Option<Self> {
		Some(Self::new(s, RepeatedArray::rooted(data, repeats)?))
	}

	pub fn make(s: &mut Scope<'s>, len: u32, cb: NativeFn!((u32,) -> LocalVal<'s>)) -> Self {
		Self::new(s, MakeArray::rooted(len, cb))
	}

	#[must_use]
	pub fn map(self, s: &mut Scope<'s>, mapper: NativeFn!((LocalVal<'s>) -> LocalVal<'s>)) -> Self {
		Self::new(
			s,
			MappedArray::rooted(self, ArrayMapper::Plain(mapper.prepared().clone())),
		)
	}

	#[must_use]
	pub fn map_with_index(
		self,
		s: &mut Scope<'s>,
		mapper: NativeFn!((u32, LocalVal<'s>) -> LocalVal<'s>),
	) -> Self {
		Self::new(
			s,
			MappedArray::rooted(self, ArrayMapper::WithIndex(mapper.prepared().clone())),
		)
	}

	pub fn filter(self, s: &mut Scope<'s>, filter: NativeFn!((Thunk<'s>) -> bool)) -> Result<Self> {
		// TODO: LocalArr::Picked(inner, indexes) for large arrays
		'eager: {
			let mut out = Vec::new();
			for i in 0..self.len32() {
				let Ok(item) = self.get32(s, i) else {
					break 'eager;
				};
				let item = item.expect("in bounds");
				scope!(let c, s);
				if filter.call(c, Thunk::evaluated(item.clone()))? {
					out.push(item);
				}
			}
			return Ok(Self::eager(s, out));
		};

		let mut out = Vec::new();
		for i in 0..self.len32() {
			let item = self.get_lazy32(s, i).expect("in bounds");
			scope!(let c, s);
			if filter.call(c, item.clone())? {
				out.push(item);
			}
		}
		Ok(Self::lazy(s, out))
	}

	pub fn extended(s: &mut Scope<'s>, a: Self, b: Self) -> Option<Self> {
		Some(if a.is_empty() {
			b
		} else if b.is_empty() {
			a
		} else {
			Self::new(s, ExtendedArray::rooted(a, b)?)
		})
	}

	pub fn range_exclusive(s: &mut Scope<'s>, a: i32, b: i32) -> Self {
		Self::new(s, RangeArray::new_exclusive(a, b))
	}
	pub fn range_inclusive(s: &mut Scope<'s>, a: i32, b: i32) -> Self {
		Self::new(s, RangeArray::new_inclusive(a, b))
	}

	#[inline]
	#[must_use]
	pub fn slice(self, s: &mut Scope<'s>, range: impl RangeBounds<usize>) -> Self {
		fn map_bound(start: bool, bound: Bound<&usize>) -> Option<i32> {
			match bound {
				Bound::Included(&v) => Some(i32::try_from(v).unwrap_or(i32::MAX)),
				Bound::Excluded(&v) => Some(
					i32::try_from(v)
						.unwrap_or(i32::MAX)
						.saturating_add(if start { 1 } else { -1 }),
				),
				Bound::Unbounded => None,
			}
		}
		self.slice32(
			s,
			map_bound(true, range.start_bound()),
			map_bound(false, range.end_bound()),
			None,
		)
	}

	#[must_use]
	pub fn slice32(
		self,
		s: &mut Scope<'s>,
		index: Option<i32>,
		end: Option<i32>,
		step: Option<NonZeroU32>,
	) -> Self {
		let get_idx = |pos: Option<i32>, len: u32, default| match pos {
			Some(v) if v < 0 => len.saturating_add_signed(v),
			#[expect(clippy::cast_sign_loss, reason = "abs value is used")]
			Some(v) => (v as u32).min(len),
			None => default,
		};
		let index = get_idx(index, self.len32(), 0);
		let end = get_idx(end, self.len32(), self.len32());
		let step = step.unwrap_or_else(|| NonZeroU32::new(1).expect("1 != 0"));

		if index >= end {
			return Self::empty(s);
		}

		Self::new(
			s,
			SliceArrayRooted {
				inner: self,
				from: index,
				to: end,
				step: step.get(),
			},
		)
	}

	/// Array length.
	#[inline]
	pub fn len32(self) -> u32 {
		self.0.len32()
	}

	pub fn len(self) -> usize {
		self.len32() as usize
	}

	/// Is array contains no elements?
	#[inline]
	pub fn is_empty(self) -> bool {
		self.0.is_empty()
	}

	#[inline]
	pub fn is_cheap(self, s: &Scope<'_>) -> bool {
		self.0.is_cheap(s)
	}

	/// Get array element by index, evaluating it, if it is lazy.
	///
	/// Returns `None` on out-of-bounds condition.
	#[inline]
	pub fn get32(self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		Local::into_ref(self.0).get32(s, index)
	}

	pub fn get(self, s: &mut Scope<'s>, index: usize) -> Result<Option<LocalVal<'s>>> {
		let Ok(i) = u32::try_from(index) else {
			return Ok(None);
		};
		self.get32(s, i)
	}

	/// Get array element by index, without evaluation.
	///
	/// Returns `None` on out-of-bounds condition.
	#[inline]
	pub fn get_lazy32(self, s: &mut Scope<'s>, index: u32) -> Option<Thunk<'s>> {
		Local::into_ref(self.0).get_lazy32(self, s, index)
	}

	pub fn get_lazy(self, s: &mut Scope<'s>, index: usize) -> Option<Thunk<'s>> {
		u32::try_from(index)
			.ok()
			.and_then(|i| self.get_lazy32(s, i))
	}

	/// Collect elements, returning lazy values.
	pub fn iter_lazy<'a>(
		self,
		s: &'a mut Scope<'s>,
	) -> impl ExactSizeIterator<Item = Thunk<'s>> + 'a {
		(0..self.len32()).map(move |i| self.get_lazy32(s, i).expect("length checked"))
	}

	/// Return a reversed view on current array.
	#[must_use]
	pub fn reversed(self, s: &mut Scope<'s>) -> Self {
		Self::new(s, ReverseArray::rooted(self))
	}

	pub fn ptr_eq(a: Self, b: Self) -> bool {
		Local::ptr_eq(a.0, b.0)
	}

	pub fn as_any(self) -> &'s dyn Any {
		Local::into_ref(self.0).as_any()
	}
}

/// Checks that the usize does not exceed 4g with debug assertions enabled
/// Should only be used on values that can't reasonably exceed this value
#[inline]
pub(crate) fn arridx(i: usize) -> u32 {
	#[allow(
		clippy::cast_possible_truncation,
		reason = "array indexes never exceed 4g"
	)]
	if cfg!(debug_assertions) {
		u32::try_from(i).expect("4g hard limit")
	} else {
		i as u32
	}
}
