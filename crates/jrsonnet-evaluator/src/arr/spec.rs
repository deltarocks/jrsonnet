use std::{
	any::Any,
	fmt::{self, Debug},
};

use jrsonnet_gc::{GcCellVec, GcSlice, IBytes, IStr, Leaf, Member, RootClone, Scope, Trace, scope};

use super::{HeapArr, LocalArr, arridx};
use crate::{
	Context, HeapContext, HeapObj, LocalObj, LocalObjBuilder, LocalVal, Result, Thunk,
	analyze::TrivialVal,
	error::{Error, ErrorBox, ErrorKind::InfiniteRecursionDetected},
	evaluate::evaluate,
	function::{CallLocation, HeapPreparedFuncVal, NativeFn, PreparedFuncVal},
	lir::{ExprId, HeapLir, Lir, LirExt as _},
	val::{HeapThunk, HeapVal, ThunkValue},
};

pub trait ArrayLike: Any + Debug {
	fn len32(&self) -> u32;
	fn is_empty(&self) -> bool {
		self.len32() == 0
	}
	fn get32<'s>(&self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>>;
	fn get_lazy32<'s>(
		&self,
		this: LocalArr<'s>,
		s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>>;

	fn is_cheap(&self, _s: &Scope<'_>) -> bool {
		false
	}
}

jrsonnet_gc::gc_dyn!(dyn ArrayLike);

impl dyn ArrayLike {
	pub fn as_any(&self) -> &dyn Any {
		self
	}
}

trait ArrayCheap {
	fn get32<'s>(&self, index: u32) -> Option<LocalVal<'s>>;
	fn len32(&self) -> u32;
}
impl<T> ArrayLike for T
where
	T: Any + Debug + ArrayCheap,
{
	fn len32(&self) -> u32 {
		<T as ArrayCheap>::len32(self)
	}

	fn get32<'s>(&self, _s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		Ok(<T as ArrayCheap>::get32(self, index))
	}

	fn get_lazy32<'s>(
		&self,
		_this: LocalArr<'s>,
		_s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>> {
		<T as ArrayCheap>::get32(self, index).map(Thunk::evaluated)
	}

	fn is_cheap(&self, _s: &Scope<'_>) -> bool {
		true
	}
}

impl ArrayCheap for () {
	fn len32(&self) -> u32 {
		0
	}
	fn get32<'s>(&self, _index: u32) -> Option<LocalVal<'s>> {
		None
	}
}

#[derive(Debug, Trace)]
#[gc(rooted_names(HeapArr = LocalArr))]
pub struct SliceArray {
	pub(crate) inner: HeapArr,
	pub(crate) from: u32,
	pub(crate) to: u32,
	pub(crate) step: u32,
}

impl SliceArray {
	fn map_idx(&self, index: u32) -> u32 {
		self.from + self.step * index
	}
}
impl ArrayLike for SliceArray {
	fn len32(&self) -> u32 {
		(self.to - self.from).div_ceil(self.step)
	}

	fn get32<'s>(&self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		self.inner.root(s).get32(s, self.map_idx(index))
	}

	fn get_lazy32<'s>(
		&self,
		_this: LocalArr<'s>,
		s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>> {
		self.inner.root(s).get_lazy32(s, self.map_idx(index))
	}

	fn is_cheap(&self, s: &Scope<'_>) -> bool {
		self.inner.0.get(s).is_cheap(s)
	}
}

impl ArrayCheap for IBytes {
	fn len32(&self) -> u32 {
		arridx(self.as_slice().len())
	}
	fn get32<'s>(&self, index: u32) -> Option<LocalVal<'s>> {
		self.as_slice()
			.get(index as usize)
			.map(|v| LocalVal::Num((*v).into()))
	}
}

impl ArrayCheap for HeapLir<[TrivialVal]> {
	fn get32<'s>(&self, index: u32) -> Option<LocalVal<'s>> {
		self.get()
			.get()
			.get(index as usize)
			.map(|tv| tv.clone().into())
	}

	fn len32(&self) -> u32 {
		arridx(self.get().len())
	}
}

#[derive(Debug, Leaf)]
pub struct CharArray(pub Vec<char>);
impl ArrayCheap for CharArray {
	fn get32<'s>(&self, index: u32) -> Option<LocalVal<'s>> {
		self.0
			.get(index as usize)
			.map(|c| LocalVal::string(IStr::from(*c)))
	}
	fn len32(&self) -> u32 {
		arridx(self.0.len())
	}
}

#[derive(Debug, Trace)]
#[gc(rooted_names(HeapVal = LocalVal))]
pub struct EagerArray(pub GcSlice<HeapVal>);
impl ArrayLike for EagerArray {
	fn len32(&self) -> u32 {
		arridx(self.0.len())
	}
	fn get32<'s>(&self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		Ok(self.0.get(index as usize).map(|v| v.root(s)))
	}
	fn get_lazy32<'s>(
		&self,
		_this: LocalArr<'s>,
		s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>> {
		self.0
			.get(index as usize)
			.map(|v| Thunk::evaluated(v.root(s)))
	}
	fn is_cheap(&self, _s: &Scope<'_>) -> bool {
		true
	}
}

#[derive(Debug, Trace)]
pub struct LazyArray(pub GcSlice<HeapThunk>);
impl ArrayLike for LazyArray {
	fn len32(&self) -> u32 {
		arridx(self.0.len())
	}
	fn get32<'s>(&self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		let Some(thunk) = self.0.get(index as usize) else {
			return Ok(None);
		};
		thunk.read(s).finish(s).map(Some)
	}
	fn get_lazy32<'s>(
		&self,
		_this: LocalArr<'s>,
		s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>> {
		self.0.get(index as usize).map(|v| v.root(s))
	}
}

impl Debug for HeapThunk {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("Thunk")
	}
}
impl Debug for HeapVal {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("Val")
	}
}

#[derive(Trace)]
#[gc(drop = deferred, rooted_derive(Clone), rooted_names(HeapVal = LocalVal))]
pub enum HeapArrayThunk {
	Computed(HeapVal),
	Errored(Member<ErrorBox>),
	Waiting,
	Pending,
}

impl Debug for HeapArrayThunk {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("ArrayThunk")
	}
}

#[derive(Trace, Debug)]
#[gc(drop = deferred, rooted_names(HeapArr = LocalArr))]
struct ArrElemThunk {
	arr: HeapArr,
	index: u32,
}
impl ThunkValue for ArrElemThunk {
	fn get<'s>(&self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		self.arr
			.root(s)
			.get32(s, self.index)
			.transpose()
			.expect("index checked")
	}
}

fn cached_begin<'s>(
	cached: &GcCellVec<HeapArrayThunk>,
	s: &Scope<'s>,
	index: u32,
) -> Option<Result<Option<LocalVal<'s>>>> {
	if index as usize >= cached.len() {
		return Some(Ok(None));
	}
	match cached.get(index as usize, s).expect("index checked") {
		ArrayThunk::Computed(c) => return Some(Ok(Some(c))),
		ArrayThunk::Errored(e) => return Some(Err(e.0.clone())),
		ArrayThunk::Pending => return Some(Err(InfiniteRecursionDetected.into())),
		ArrayThunk::Waiting => {}
	}
	cached.set(index as usize, ArrayThunk::Pending);
	None
}

fn cached_finish<'s>(
	cached: &GcCellVec<HeapArrayThunk>,
	s: &mut Scope<'s>,
	index: u32,
	reset_on_error: bool,
	result: Result<LocalVal<'s>>,
) -> Result<Option<LocalVal<'s>>> {
	match &result {
		Ok(v) => cached.set(index as usize, ArrayThunk::Computed(v.clone())),
		Err(e) => cached.set(
			index as usize,
			if reset_on_error {
				ArrayThunk::Waiting
			} else {
				ArrayThunk::Errored(s.alloc(ErrorBox(e.clone())))
			},
		),
	}
	result.map(Some)
}

fn cached_get_lazy<'s>(
	cached: &GcCellVec<HeapArrayThunk>,
	this: LocalArr<'s>,
	s: &mut Scope<'s>,
	index: u32,
) -> Option<Thunk<'s>> {
	if index as usize >= cached.len() {
		return None;
	}
	match cached.get(index as usize, s).expect("index checked") {
		ArrayThunk::Computed(c) => return Some(Thunk::evaluated(c)),
		ArrayThunk::Errored(e) => return Some(Thunk::Err(e)),
		ArrayThunk::Waiting | ArrayThunk::Pending => {}
	}
	Some(Thunk::lazy(s, ArrElemThunkRooted { arr: this, index }))
}

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct ExprArray {
	ctx: HeapContext,
	src: HeapLir<[ExprId]>,
	cached: GcCellVec<HeapArrayThunk>,
}
impl Debug for ExprArray {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ExprArray")
			.field("len", &self.src.get().len())
			.finish_non_exhaustive()
	}
}
impl ExprArray {
	pub fn rooted<'s>(ctx: Context<'s>, src: Lir<'s, [ExprId]>) -> ExprArrayRooted<'s> {
		ExprArrayRooted {
			ctx,
			cached: vec![ArrayThunk::Waiting; src.len()],
			src,
		}
	}
}
impl ArrayLike for ExprArray {
	fn len32(&self) -> u32 {
		arridx(self.cached.len())
	}
	fn get32<'s>(&self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		if let Some(done) = cached_begin(&self.cached, s, index) {
			return done;
		}
		let ctx = self.ctx.root(s);
		let src = self.src.root(s);
		let result = {
			scope!(let c, s, escapable);
			let r = evaluate(c, ctx, src.expr(src[index as usize]));
			c.escape::<Result<HeapVal, Error>>(r)
		};
		cached_finish(&self.cached, s, index, true, result)
	}
	fn get_lazy32<'s>(
		&self,
		this: LocalArr<'s>,
		s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>> {
		cached_get_lazy(&self.cached, this, s, index)
	}
}

#[derive(Debug, Trace)]
#[gc(rooted_names(HeapArr = LocalArr))]
pub struct ExtendedArray {
	pub a: HeapArr,
	pub b: HeapArr,
	split: u32,
	len: u32,
}
impl ExtendedArray {
	pub fn rooted<'s>(a: LocalArr<'s>, b: LocalArr<'s>) -> Option<ExtendedArrayRooted<'s>> {
		let a_len = a.len32();
		let b_len = b.len32();
		let len = a_len.checked_add(b_len)?;
		Some(ExtendedArrayRooted {
			a,
			b,
			split: a_len,
			len,
		})
	}
}

struct WithExactSize<I>(I, usize);
impl<I, T> Iterator for WithExactSize<I>
where
	I: Iterator<Item = T>,
{
	type Item = T;

	fn next(&mut self) -> Option<Self::Item> {
		self.0.next()
	}
	fn nth(&mut self, n: usize) -> Option<Self::Item> {
		self.0.nth(n)
	}
	fn size_hint(&self) -> (usize, Option<usize>) {
		(self.1, Some(self.1))
	}
}
impl<I> DoubleEndedIterator for WithExactSize<I>
where
	I: DoubleEndedIterator,
{
	fn next_back(&mut self) -> Option<Self::Item> {
		self.0.next_back()
	}
	fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
		self.0.nth_back(n)
	}
}
impl<I> ExactSizeIterator for WithExactSize<I>
where
	I: Iterator,
{
	fn len(&self) -> usize {
		self.1
	}
}
impl ArrayLike for ExtendedArray {
	fn get32<'s>(&self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		if self.split > index {
			self.a.root(s).get32(s, index)
		} else {
			self.b.root(s).get32(s, index - self.split)
		}
	}
	fn get_lazy32<'s>(
		&self,
		_this: LocalArr<'s>,
		s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>> {
		if self.split > index {
			self.a.root(s).get_lazy32(s, index)
		} else {
			self.b.root(s).get_lazy32(s, index - self.split)
		}
	}

	fn len32(&self) -> u32 {
		self.len
	}

	fn is_cheap(&self, s: &Scope<'_>) -> bool {
		self.a.0.get(s).is_cheap(s) && self.b.0.get(s).is_cheap(s)
	}
}

/// Inclusive range type
#[derive(Debug, Leaf, PartialEq, Eq)]
pub struct RangeArray {
	start: i32,
	end: i32,
}
impl RangeArray {
	pub fn empty() -> Self {
		Self::new_exclusive(0, 0)
	}
	pub fn new_exclusive(start: i32, end: i32) -> Self {
		end.checked_sub(1)
			.map_or_else(Self::empty, |end| Self { start, end })
	}
	pub fn new_inclusive(start: i32, end: i32) -> Self {
		Self { start, end }
	}
	#[expect(
		clippy::cast_sign_loss,
		reason = "the math is valid with wrapping, sign loss works as intended"
	)]
	fn size(&self) -> u32 {
		(self.end as u32)
			.wrapping_sub(self.start as u32)
			.wrapping_add(1)
	}
	fn range(&self) -> impl ExactSizeIterator<Item = i32> + DoubleEndedIterator {
		WithExactSize(self.start..=self.end, self.size() as usize)
	}
}
impl ArrayCheap for RangeArray {
	fn get32<'s>(&self, index: u32) -> Option<LocalVal<'s>> {
		self.range()
			.nth(index as usize)
			.map(|i| LocalVal::Num(i.into()))
	}
	fn len32(&self) -> u32 {
		self.size()
	}
}

#[derive(Debug, Trace)]
#[gc(rooted_names(HeapArr = LocalArr))]
pub struct ReverseArray(pub HeapArr, pub u32);
impl ReverseArray {
	pub fn rooted(inner: LocalArr<'_>) -> ReverseArrayRooted<'_> {
		ReverseArrayRooted(inner, inner.len32())
	}
}
impl ArrayLike for ReverseArray {
	fn len32(&self) -> u32 {
		self.1
	}

	fn get32<'s>(&self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		let inner = self.0.root(s);
		inner.get32(s, inner.len32() - index - 1)
	}

	fn get_lazy32<'s>(
		&self,
		_this: LocalArr<'s>,
		s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>> {
		let inner = self.0.root(s);
		inner.get_lazy32(s, inner.len32() - index - 1)
	}

	fn is_cheap(&self, s: &Scope<'_>) -> bool {
		self.0.0.get(s).is_cheap(s)
	}
}

#[derive(Trace, Debug)]
#[gc(drop = deferred)]
pub enum HeapArrayMapper {
	Plain(HeapPreparedFuncVal),
	WithIndex(HeapPreparedFuncVal),
}

impl Debug for HeapPreparedFuncVal {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("PreparedFuncVal")
	}
}

#[derive(Trace, Debug)]
#[gc(drop = deferred, rooted_names(HeapArr = LocalArr))]
pub struct MappedArray {
	inner: HeapArr,
	cached: GcCellVec<HeapArrayThunk>,
	mapper: HeapArrayMapper,
}
impl MappedArray {
	pub fn rooted<'s>(inner: LocalArr<'s>, mapper: ArrayMapper<'s>) -> MappedArrayRooted<'s> {
		let len = inner.len32();
		MappedArrayRooted {
			inner,
			cached: vec![ArrayThunk::Waiting; len as usize],
			mapper,
		}
	}
}
fn call_prepared<'s>(
	f: &PreparedFuncVal<'s>,
	s: &mut Scope<'s>,
	args: &[Thunk<'s>],
) -> Result<LocalVal<'s>> {
	f.call(s, CallLocation::native(), args, &[])
}
impl ArrayLike for MappedArray {
	fn len32(&self) -> u32 {
		arridx(self.cached.len())
	}

	fn get32<'s>(&self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		if let Some(done) = cached_begin(&self.cached, s, index) {
			return done;
		}
		let inner = self.inner.root(s);
		let mapper = self.mapper.root(s);
		let result = {
			scope!(let c, s, escapable);
			let r = inner.get32(c, index).and_then(|value| {
				let value = value.expect("index checked");
				match mapper {
					ArrayMapper::Plain(f) => call_prepared(&f, c, &[Thunk::evaluated(value)]),
					ArrayMapper::WithIndex(f) => call_prepared(
						&f,
						c,
						&[
							Thunk::evaluated(LocalVal::Num(index.into())),
							Thunk::evaluated(value),
						],
					),
				}
			});
			c.escape::<Result<HeapVal, Error>>(r)
		};
		cached_finish(&self.cached, s, index, false, result)
	}
	fn get_lazy32<'s>(
		&self,
		this: LocalArr<'s>,
		s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>> {
		cached_get_lazy(&self.cached, this, s, index)
	}
}

#[derive(Trace, Debug)]
#[gc(drop = deferred)]
pub struct MakeArray {
	cached: GcCellVec<HeapArrayThunk>,
	mapper: HeapPreparedFuncVal,
}
impl MakeArray {
	pub fn rooted<'s>(len: u32, mapper: NativeFn!((u32,) -> LocalVal<'s>)) -> MakeArrayRooted<'s> {
		MakeArrayRooted {
			cached: vec![ArrayThunk::Waiting; len as usize],
			mapper: mapper.prepared().clone(),
		}
	}
}
impl ArrayLike for MakeArray {
	fn len32(&self) -> u32 {
		arridx(self.cached.len())
	}

	fn get32<'s>(&self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		if let Some(done) = cached_begin(&self.cached, s, index) {
			return done;
		}
		let mapper = self.mapper.root(s);
		let result = {
			scope!(let c, s, escapable);
			let r = call_prepared(&mapper, c, &[Thunk::evaluated(LocalVal::Num(index.into()))]);
			c.escape::<Result<HeapVal, Error>>(r)
		};
		cached_finish(&self.cached, s, index, false, result)
	}
	fn get_lazy32<'s>(
		&self,
		this: LocalArr<'s>,
		s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>> {
		cached_get_lazy(&self.cached, this, s, index)
	}
}

#[derive(Trace, Debug)]
#[gc(rooted_names(HeapArr = LocalArr))]
pub struct RepeatedArray {
	data: HeapArr,
	repeats: u32,
	total_len: u32,
}
impl RepeatedArray {
	pub fn rooted(data: LocalArr<'_>, repeats: u32) -> Option<RepeatedArrayRooted<'_>> {
		let total_len = data.len32().checked_mul(repeats)?;
		Some(RepeatedArrayRooted {
			data,
			repeats,
			total_len,
		})
	}
	fn map_idx(&self, index: u32) -> Option<u32> {
		if index > self.total_len || self.repeats == 0 {
			return None;
		}
		Some(index % (self.total_len / self.repeats))
	}
}

impl ArrayLike for RepeatedArray {
	fn len32(&self) -> u32 {
		self.total_len
	}

	fn get32<'s>(&self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		let Some(idx) = self.map_idx(index) else {
			return Ok(None);
		};
		self.data.root(s).get32(s, idx)
	}

	fn get_lazy32<'s>(
		&self,
		_this: LocalArr<'s>,
		s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>> {
		let idx = self.map_idx(index)?;
		self.data.root(s).get_lazy32(s, idx)
	}

	fn is_cheap(&self, s: &Scope<'_>) -> bool {
		self.data.0.get(s).is_cheap(s)
	}
}

#[derive(Trace, Debug)]
#[gc(drop = deferred, rooted_names(HeapObj = LocalObj))]
pub struct PickObjectValues {
	obj: HeapObj,
	#[gc(leaf)]
	keys: Vec<IStr>,
}

impl PickObjectValues {
	pub fn rooted(obj: LocalObj<'_>, keys: Vec<IStr>) -> PickObjectValuesRooted<'_> {
		PickObjectValuesRooted { obj, keys }
	}
}

impl ArrayLike for PickObjectValues {
	fn len32(&self) -> u32 {
		arridx(self.keys.len())
	}

	fn get32<'s>(&self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		let Some(key) = self.keys.as_slice().get(index as usize) else {
			return Ok(None);
		};
		Ok(Some(self.obj.root(s).get_or_bail(s, key.clone())?))
	}

	fn get_lazy32<'s>(
		&self,
		_this: LocalArr<'s>,
		s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>> {
		let key = self.keys.as_slice().get(index as usize)?;
		Some(self.obj.root(s).get_lazy_or_bail(s, key.clone()))
	}
}

#[derive(Trace, Debug)]
#[gc(drop = deferred, rooted_names(HeapObj = LocalObj))]
pub struct PickObjectKeyValues {
	obj: HeapObj,
	#[gc(leaf)]
	keys: Vec<IStr>,
}

impl PickObjectKeyValues {
	pub fn rooted(obj: LocalObj<'_>, keys: Vec<IStr>) -> PickObjectKeyValuesRooted<'_> {
		PickObjectKeyValuesRooted { obj, keys }
	}
}

mod names {
	use crate::names;

	names! {
		key: "key",
		value: "value",
	}
}

fn key_value<'s>(s: &mut Scope<'s>, key: IStr, value: Thunk<'s>) -> LocalVal<'s> {
	let mut out = LocalObjBuilder::with_capacity(2);
	out.field(names::key()).value(LocalVal::string(key));
	out.field(names::value()).thunk(value);
	LocalVal::Obj(out.build(s))
}

impl ArrayLike for PickObjectKeyValues {
	fn len32(&self) -> u32 {
		arridx(self.keys.len())
	}

	fn get32<'s>(&self, s: &mut Scope<'s>, index: u32) -> Result<Option<LocalVal<'s>>> {
		let Some(key) = self.keys.as_slice().get(index as usize) else {
			return Ok(None);
		};
		let value = self.obj.root(s).get_or_bail(s, key.clone())?;
		Ok(Some(key_value(s, key.clone(), Thunk::evaluated(value))))
	}

	fn get_lazy32<'s>(
		&self,
		_this: LocalArr<'s>,
		s: &mut Scope<'s>,
		index: u32,
	) -> Option<Thunk<'s>> {
		let key = self.keys.as_slice().get(index as usize)?;
		// Nothing can fail in the key part, yet value is still
		// lazy-evaluated
		let value = self.obj.root(s).get_lazy_or_bail(s, key.clone());
		Some(Thunk::evaluated(key_value(s, key.clone(), value)))
	}
}

impl Debug for HeapContext {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("Context")
	}
}

#[allow(dead_code)]
fn _member_is_thin(m: &Member<dyn ArrayLike>) -> usize {
	size_of_val(m)
}
