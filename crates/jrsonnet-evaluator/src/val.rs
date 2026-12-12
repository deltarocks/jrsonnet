use std::{
	cmp::Ordering,
	fmt::{self, Debug, Display},
	num::NonZeroU32,
};

use jrsonnet_gc::{
	GcCell, HeapIStr, HeapLStr, IStr, IntoHeap, LStr, Local, Member, RawGc, RootClone, Rootable,
	Rooted, Scope, Trace, scope,
};
use jrsonnet_ir::BinaryOpType;
use jrsonnet_types::ValType;

pub use crate::arr::{ArrayLike, HeapArr, LocalArr};
use crate::{
	HeapObj, LocalObj, NumValue, Result,
	analyze::TrivialVal,
	bail,
	error::{Error, ErrorBox, ErrorKind::*},
	evaluate::operator::{evaluate_compare_op, evaluate_mod_op},
	function::{FuncDesc, HeapFunc, LocalFunc, builtin::Builtin},
	manifest::{ManifestFormat, ToStringFormat},
	typed::BoundedUsize,
};

pub trait ThunkValue: Debug + 'static {
	fn get<'s>(&self, s: &mut Scope<'s>) -> Result<LocalVal<'s>>;
}

jrsonnet_gc::gc_dyn!(dyn ThunkValue);

pub type ThunkFn<E> = for<'x> fn(&mut Scope<'x>, Rooted<'x, E>) -> Result<LocalVal<'x>>;

#[derive(Trace)]
#[gc(drop = deferred, rooted_names(HeapVal = LocalVal))]
pub enum ThunkState<E: Rootable> {
	Waiting {
		env: E,
		#[gc(copy)]
		closure: ThunkFn<E>,
	},
	Pending,
	Computed(HeapVal),
	Errored(Member<ErrorBox>),
}

#[derive(Trace)]
#[gc(drop = deferred, no_root)]
pub struct MemoizedClosureThunk<E: Rootable> {
	state: GcCell<ThunkState<E>>,
}

impl<E: Rootable> Debug for MemoizedClosureThunk<E> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("MemoizedClosureThunk")
	}
}

impl<E: RootClone> ThunkValue for MemoizedClosureThunk<E> {
	fn get<'s>(&self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		if matches!(&*self.state.borrow(), ThunkState::Waiting { .. }) {
			self.force(s);
		}
		match &*self.state.borrow() {
			ThunkState::Computed(v) => Ok(v.root(s)),
			ThunkState::Errored(e) => Err(e.get(s).0.clone()),
			ThunkState::Pending => Err(InfiniteRecursionDetected.into()),
			ThunkState::Waiting { .. } => unreachable!(),
		}
	}
}

impl<E: RootClone> MemoizedClosureThunk<E> {
	fn force(&self, s: &mut Scope<'_>) {
		scope!(let c, s);
		let ThunkStateRooted::Waiting { env, closure } =
			self.state.replace(c, ThunkStateRooted::Pending)
		else {
			unreachable!();
		};
		let state = match closure(c, env) {
			Ok(v) => ThunkStateRooted::Computed(v),
			Err(e) => ThunkStateRooted::Errored(c.alloc(ErrorBox(e))),
		};
		self.state.set(state);
	}
}

#[derive(Trace)]
#[gc(drop = deferred, rooted_derive(Clone), rooted_names(HeapVal = LocalVal))]
pub enum HeapThunk {
	LocalVal(HeapVal),
	Lazy(Member<dyn ThunkValue>),
	Err(Member<ErrorBox>),
}

pub enum ThunkRead<'s> {
	Done(Result<LocalVal<'s>>),
	Force(Local<'s, dyn ThunkValue>),
}

impl<'s> ThunkRead<'s> {
	#[inline]
	pub fn finish(self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		match self {
			Self::Done(v) => v,
			Self::Force(t) => t.get(s),
		}
	}
}

impl HeapThunk {
	#[inline]
	pub fn read<'s>(&self, s: &Scope<'s>) -> ThunkRead<'s> {
		ThunkRead::Done(match self {
			Self::LocalVal(v) => Ok(v.root(s)),
			Self::Lazy(t) => return ThunkRead::Force(t.root(s)),
			Self::Err(e) => Err(e.get(s).0.clone()),
		})
	}
}

impl<'s> Thunk<'s> {
	pub const fn evaluated(val: LocalVal<'s>) -> Self {
		Self::LocalVal(val)
	}
	pub fn errored(s: &mut Scope<'s>, e: Error) -> Self {
		Self::Err(s.alloc(ErrorBox(e)))
	}
	pub fn result(s: &mut Scope<'s>, res: Result<LocalVal<'s>>) -> Self {
		match res {
			Ok(v) => Self::LocalVal(v),
			Err(e) => Self::errored(s, e),
		}
	}
	pub fn lazy<'r, R>(s: &mut Scope<'s>, value: R) -> Self
	where
		R: IntoHeap<'r>,
		dyn ThunkValue: jrsonnet_gc::DynCoerce<R::Heap>,
	{
		Self::Lazy(s.alloc_dyn::<dyn ThunkValue, R>(value))
	}
	pub fn memoized<E: IntoHeap<'s>>(s: &mut Scope<'s>, env: E, closure: ThunkFn<E::Heap>) -> Self
	where
		E::Heap: RootClone,
	{
		Self::lazy(
			s,
			MemoizedClosureThunkRooted::<E::Heap> {
				state: ThunkStateRooted::Waiting {
					env: env.into_rooted(),
					closure,
				},
			},
		)
	}

	pub fn evaluate(&self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		match self {
			Self::LocalVal(v) => Ok(v.clone()),
			Self::Lazy(t) => t.get(s),
			Self::Err(e) => Err(e.0.clone()),
		}
	}

	pub fn force(&self, s: &mut Scope<'s>) -> Result<()> {
		self.evaluate(s)?;
		Ok(())
	}

	pub fn ptr_eq(a: &Self, b: &Self) -> bool {
		match (a, b) {
			(Self::Lazy(a), Self::Lazy(b)) => Local::ptr_eq(*a, *b),
			_ => false,
		}
	}
}

impl Debug for Thunk<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Lazy")
	}
}

impl Default for Thunk<'_> {
	fn default() -> Self {
		Self::LocalVal(LocalVal::Null)
	}
}

pub struct LoopVar<'s>(Local<'s, GcCell<HeapVal>>);

impl<'s> LoopVar<'s> {
	pub fn new(s: &mut Scope<'s>, value: LocalVal<'_>) -> Self {
		Self(s.alloc_as::<GcCell<HeapVal>>(value))
	}
	pub fn get<'c>(&self, s: &Scope<'c>) -> LocalVal<'c> {
		self.0.get(s)
	}
	pub fn set(&self, value: LocalVal<'_>) {
		self.0.set(value);
	}
}

/// Represents a Jsonnet value, which can be sliced or indexed (string or array).
#[allow(clippy::module_name_repetitions)]
pub enum IndexableVal<'s> {
	/// String.
	Str(IStr),
	/// Array.
	Arr(LocalArr<'s>),
}
impl<'s> IndexableVal<'s> {
	pub fn is_empty(&self) -> bool {
		match self {
			Self::Str(s) => s.is_empty(),
			Self::Arr(s) => s.is_empty(),
		}
	}

	pub fn to_array(self, s: &mut Scope<'s>) -> LocalArr<'s> {
		match self {
			Self::Str(str) => LocalArr::chars(s, str.chars()),
			Self::Arr(arr) => arr,
		}
	}
	/// Slice the value.
	///
	/// # Implementation
	///
	/// For strings, will create a copy of specified interval.
	///
	/// For arrays, nothing will be copied on this call, instead [`LocalArr::Slice`] view will be returned.
	pub fn slice32(
		self,
		s: &mut Scope<'s>,
		index: Option<i32>,
		end: Option<i32>,
		step: Option<BoundedUsize<1, { i32::MAX as usize }>>,
	) -> Result<Self> {
		match &self {
			Self::Str(str) => {
				let mut computed_len = None;
				let mut get_len = || {
					computed_len.unwrap_or_else(|| {
						let len = str.chars().count();
						let _ = computed_len.insert(len);
						len
					})
				};
				let mut get_idx = |pos: Option<i32>, default| {
					match pos {
						#[expect(clippy::cast_sign_loss, reason = "abs value is used")]
						Some(v) if v < 0 => get_len().saturating_sub((-v as isize) as usize),
						// No need to clamp, as iterator interface is used
						#[expect(clippy::cast_sign_loss, reason = "abs value is used")]
						Some(v) => v as usize,
						None => default,
					}
				};

				let index = get_idx(index, 0);
				let end = get_idx(end, usize::MAX);
				let step = step.as_deref().copied().unwrap_or(1);

				if index >= end {
					return Ok(Self::Str("".into()));
				}

				Ok(Self::Str(
					(str.chars()
						.skip(index)
						.take(end - index)
						.step_by(step)
						.collect::<String>())
					.into(),
				))
			}
			Self::Arr(arr) => Ok(Self::Arr(arr.slice32(
				s,
				index,
				end,
				#[expect(
					clippy::cast_possible_truncation,
					reason = "overflow will result with skip too large which would be equivalent"
				)]
				step.map(|v| NonZeroU32::new(v.value() as u32).expect("bounded != 0")),
			))),
		}
	}
}

#[derive(Trace)]
#[gc(rooted_derive(Clone, Debug))]
pub enum HeapStrValue {
	Flat(HeapIStr),
	Loose(HeapLStr),
	Tree(Member<StrTree>),
}

#[derive(Trace)]
#[gc(non_moving)]
pub struct StrTree {
	a: HeapStrValue,
	b: HeapStrValue,
	len: usize,
}

impl Debug for StrTree {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("StrTree")
			.field("len", &self.len)
			.finish_non_exhaustive()
	}
}

impl HeapStrValue {
	fn chunks(&self, c: &mut impl FnMut(&str)) {
		match self {
			Self::Flat(f) => c(f),
			Self::Loose(f) => c(f),
			Self::Tree(t) => {
				let t = t.pinned();
				t.a.chunks(c);
				t.b.chunks(c);
			}
		}
	}
}

impl<'s> StrValue<'s> {
	pub fn concat(s: &mut Scope<'s>, a: Self, b: Self) -> Self {
		// TODO: benchmark for an optimal value, currently just a arbitrary choice
		const STRING_EXTEND_THRESHOLD: usize = 100;

		if a.is_empty() {
			b
		} else if b.is_empty() {
			a
		} else if a.len() + b.len() < STRING_EXTEND_THRESHOLD {
			format!("{a}{b}").into()
		} else {
			let len = a.len() + b.len();
			Self::Tree(s.alloc(StrTreeRooted { a, b, len }))
		}
	}
	pub fn chunks(&self, c: &mut impl FnMut(&str)) {
		match self {
			StrValue::Flat(f) => c(f),
			StrValue::Loose(f) => c(f),
			StrValue::Tree(t) => {
				t.a.chunks(c);
				t.b.chunks(c);
			}
		}
	}
	pub fn into_flat_in(&self, out: &mut String) {
		out.reserve(self.len());
		self.chunks(&mut |chunk| out.push_str(chunk));
	}
	pub fn into_flat(&self) -> IStr {
		match self {
			Self::Flat(f) => f.clone(),
			Self::Loose(f) => f.intern(),
			Self::Tree(_) => {
				let mut buf = String::with_capacity(self.len());
				Self::into_flat_in(self, &mut buf);
				buf.into()
			}
		}
	}
	pub fn len(&self) -> usize {
		match self {
			Self::Flat(v) => v.len(),
			Self::Loose(v) => v.len(),
			Self::Tree(t) => t.len,
		}
	}
	pub fn is_empty(&self) -> bool {
		match self {
			Self::Flat(v) => v.is_empty(),
			Self::Loose(v) => v.is_empty(),
			// Can't create non-flat empty string
			Self::Tree(_) => false,
		}
	}
}
impl From<IStr> for StrValue<'_> {
	fn from(value: IStr) -> Self {
		Self::Flat(value)
	}
}
impl From<&str> for StrValue<'_> {
	fn from(value: &str) -> Self {
		Self::Flat(IStr::from(value))
	}
}
impl From<String> for StrValue<'_> {
	fn from(value: String) -> Self {
		Self::Loose(LStr::new(&value))
	}
}
impl StrValue<'_> {
	fn flat_str(&self) -> Option<&str> {
		match self {
			Self::Flat(f) => Some(f),
			Self::Loose(f) => Some(f),
			Self::Tree(_) => None,
		}
	}
	pub fn lookup(&self) -> Option<IStr> {
		match self {
			Self::Flat(f) => Some(f.clone()),
			Self::Loose(f) => f.lookup(),
			Self::Tree(_) => jrsonnet_gc::lookup_str(&self.cow_str()),
		}
	}
	pub fn cow_str(&self) -> std::borrow::Cow<'_, str> {
		self.flat_str().map_or_else(
			|| {
				let mut buf = String::new();
				self.into_flat_in(&mut buf);
				buf.into()
			},
			Into::into,
		)
	}
}
impl Display for StrValue<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let mut result = Ok(());
		self.chunks(&mut |chunk| {
			if result.is_ok() {
				result = f.write_str(chunk);
			}
		});
		result
	}
}
impl PartialEq for StrValue<'_> {
	// False positive, into_flat returns not StrValue, but IStr, thus no infinite recursion here.
	#[allow(clippy::unconditional_recursion)]
	fn eq(&self, other: &Self) -> bool {
		if let (Self::Flat(a), Self::Flat(b)) = (self, other) {
			return a == b;
		}
		self.len() == other.len() && self.cow_str() == other.cow_str()
	}
}
impl Eq for StrValue<'_> {}
impl PartialOrd for StrValue<'_> {
	fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
		Some(self.cmp(other))
	}
}
impl Ord for StrValue<'_> {
	fn cmp(&self, other: &Self) -> Ordering {
		self.cow_str().cmp(&other.cow_str())
	}
}

/// Represents any valid Jsonnet value.
#[derive(Trace)]
#[gc(trace_only, drop = deferred)]
pub enum HeapVal {
	/// Represents a Jsonnet boolean.
	Bool(bool),
	/// Represents a Jsonnet null value.
	Null,
	/// Represents a Jsonnet string.
	Str(HeapIStr),
	StrLoose(HeapLStr),
	StrTree(Member<StrTree>),
	/// Represents a Jsonnet number.
	/// Should be finite, and not NaN
	/// This restriction isn't enforced by enum, as enum field can't be marked as private
	Num(NumValue),
	/// Experimental bigint
	#[cfg(feature = "exp-bigint")]
	BigInt(Member<BigIntBox>),
	/// Represents a Jsonnet array.
	Arr(HeapArr),
	/// Represents a Jsonnet object.
	Obj(HeapObj),
	/// Represents a Jsonnet function.
	Func(Member<FuncDesc>),
	FuncStatic(&'static &'static dyn Builtin),
	FuncBuiltin(Member<dyn Builtin>),
}

#[derive(Clone, Debug)]
// With the default 1-byte tag the value is written to the stack in 1/4/8-byte pieces and read back with
// loads of other widths, which defeats store-to-load forwarding: every such copy stalls
#[repr(usize)]
pub enum LocalVal<'s> {
	Bool(bool),
	Null,
	Str(StrValue<'s>),
	Num(NumValue),
	#[cfg(feature = "exp-bigint")]
	BigInt(Local<'s, BigIntBox>),
	Arr(LocalArr<'s>),
	Obj(LocalObj<'s>),
	Func(LocalFunc<'s>),
}

unsafe impl Rootable for HeapVal {
	type Rooted<'s> = LocalVal<'s>;
	#[inline]
	unsafe fn unroot(rooted: LocalVal<'_>) -> Self {
		unsafe {
			match rooted {
				LocalVal::Bool(v) => Self::Bool(v),
				LocalVal::Null => Self::Null,
				LocalVal::Str(StrValue::Flat(v)) => Self::Str(HeapIStr::unroot(v)),
				LocalVal::Str(StrValue::Loose(v)) => Self::StrLoose(HeapLStr::unroot(v)),
				LocalVal::Str(StrValue::Tree(v)) => Self::StrTree(Member::unroot(v)),
				LocalVal::Num(v) => Self::Num(v),
				#[cfg(feature = "exp-bigint")]
				LocalVal::BigInt(v) => Self::BigInt(Member::unroot(v)),
				LocalVal::Arr(v) => Self::Arr(HeapArr::unroot(v)),
				LocalVal::Obj(v) => Self::Obj(HeapObj::unroot(v)),
				LocalVal::Func(LocalFunc::Normal(v)) => Self::Func(Member::unroot(v)),
				LocalVal::Func(LocalFunc::Static(v)) => Self::FuncStatic(v),
				LocalVal::Func(LocalFunc::Builtin(v)) => Self::FuncBuiltin(Member::unroot(v)),
			}
		}
	}
	#[inline]
	fn visit_locals(rooted: &LocalVal<'_>, f: &mut dyn FnMut(RawGc)) {
		match rooted {
			LocalVal::Bool(_)
			| LocalVal::Null
			| LocalVal::Num(_)
			| LocalVal::Func(LocalFunc::Static(_)) => {}
			LocalVal::Str(v) => HeapStrValue::visit_locals(v, f),
			#[cfg(feature = "exp-bigint")]
			LocalVal::BigInt(v) => Member::<BigIntBox>::visit_locals(v, f),
			LocalVal::Arr(v) => HeapArr::visit_locals(v, f),
			LocalVal::Obj(v) => HeapObj::visit_locals(v, f),
			LocalVal::Func(v) => HeapFunc::visit_locals(v, f),
		}
	}
}

impl RootClone for HeapVal {
	#[inline]
	fn root<'s>(&self, scope: &Scope<'s>) -> LocalVal<'s> {
		match self {
			Self::Bool(v) => LocalVal::Bool(*v),
			Self::Null => LocalVal::Null,
			Self::Str(v) => LocalVal::Str(StrValue::Flat(v.root(scope))),
			Self::StrLoose(v) => LocalVal::Str(StrValue::Loose(v.root(scope))),
			Self::StrTree(v) => LocalVal::Str(StrValue::Tree(v.root(scope))),
			Self::Num(v) => LocalVal::Num(*v),
			#[cfg(feature = "exp-bigint")]
			Self::BigInt(v) => LocalVal::BigInt(v.root(scope)),
			Self::Arr(v) => LocalVal::Arr(v.root(scope)),
			Self::Obj(v) => LocalVal::Obj(v.root(scope)),
			Self::Func(v) => LocalVal::Func(LocalFunc::Normal(v.root(scope))),
			Self::FuncStatic(v) => LocalVal::Func(LocalFunc::Static(v)),
			Self::FuncBuiltin(v) => LocalVal::Func(LocalFunc::Builtin(v.root(scope))),
		}
	}
	#[inline]
	unsafe fn copy_unrooted(&self) -> Self {
		unsafe {
			match self {
				Self::Bool(v) => Self::Bool(*v),
				Self::Null => Self::Null,
				Self::Str(v) => Self::Str(v.copy_unrooted()),
				Self::StrLoose(v) => Self::StrLoose(v.copy_unrooted()),
				Self::StrTree(v) => Self::StrTree(v.copy_unrooted()),
				Self::Num(v) => Self::Num(*v),
				#[cfg(feature = "exp-bigint")]
				Self::BigInt(v) => Self::BigInt(v.copy_unrooted()),
				Self::Arr(v) => Self::Arr(v.copy_unrooted()),
				Self::Obj(v) => Self::Obj(v.copy_unrooted()),
				Self::Func(v) => Self::Func(v.copy_unrooted()),
				Self::FuncStatic(v) => Self::FuncStatic(v),
				Self::FuncBuiltin(v) => Self::FuncBuiltin(v.copy_unrooted()),
			}
		}
	}
}

impl<'r> IntoHeap<'r> for LocalVal<'r> {
	type Heap = HeapVal;
	#[inline]
	fn into_rooted(self) -> LocalVal<'r> {
		self
	}
}

#[cfg(feature = "exp-bigint")]
#[derive(Trace, Debug)]
#[gc(drop = deferred)]
pub struct BigIntBox(#[gc(leaf)] pub num_bigint::BigInt);

#[cfg(target_pointer_width = "64")]
static_assertions::assert_eq_size!(LocalVal<'static>, [u8; 24]);
#[cfg(target_pointer_width = "64")]
static_assertions::assert_eq_size!(HeapVal, [u8; 16]);
#[cfg(target_pointer_width = "64")]
static_assertions::assert_eq_size!(HeapThunk, [u8; 16]);
#[cfg(target_pointer_width = "64")]
static_assertions::assert_eq_size!(crate::ctx::ContextHead, [u8; 40]);
#[cfg(target_pointer_width = "64")]
static_assertions::assert_eq_size!(crate::function::FuncDesc, [u8; 56]);
#[cfg(target_pointer_width = "64")]
static_assertions::assert_eq_size!(crate::obj::StaticShapeOopObject, [u8; 32]);
#[cfg(target_pointer_width = "64")]
static_assertions::assert_eq_size!(crate::obj::OopObject, [u8; 40]);

const _: () = assert!(
	!std::mem::needs_drop::<HeapVal>()
		&& !std::mem::needs_drop::<HeapThunk>()
		&& !std::mem::needs_drop::<crate::ctx::ContextInternal>()
		&& !std::mem::needs_drop::<crate::ObjValueInner>()
);

#[allow(dead_code)]
fn _covariant<'a, 'b: 'a>(v: LocalVal<'b>, t: Thunk<'b>) -> (LocalVal<'a>, Thunk<'a>) {
	(v, t)
}

#[allow(clippy::derivable_impls)]
impl Default for LocalVal<'_> {
	fn default() -> Self {
		Self::Null
	}
}

impl<'s> From<IndexableVal<'s>> for LocalVal<'s> {
	fn from(v: IndexableVal<'s>) -> Self {
		match v {
			IndexableVal::Str(s) => Self::string(s),
			IndexableVal::Arr(a) => Self::Arr(a),
		}
	}
}

impl<'s> LocalVal<'s> {
	pub const fn as_bool(&self) -> Option<bool> {
		match self {
			Self::Bool(v) => Some(*v),
			_ => None,
		}
	}
	pub const fn as_null(&self) -> Option<()> {
		match self {
			Self::Null => Some(()),
			_ => None,
		}
	}
	pub fn as_str(&self) -> Option<&StrValue<'s>> {
		match self {
			Self::Str(s) => Some(s),
			_ => None,
		}
	}
	pub const fn as_num(&self) -> Option<f64> {
		match self {
			Self::Num(n) => Some(n.get()),
			_ => None,
		}
	}
	#[cfg(feature = "exp-bigint")]
	pub fn as_bigint(&self) -> Option<num_bigint::BigInt> {
		match self {
			Self::BigInt(n) => Some(n.0.clone()),
			_ => None,
		}
	}
	pub fn as_arr(&self) -> Option<LocalArr<'s>> {
		match self {
			Self::Arr(a) => Some(*a),
			_ => None,
		}
	}
	pub fn as_obj(&self) -> Option<LocalObj<'s>> {
		match self {
			Self::Obj(o) => Some(*o),
			_ => None,
		}
	}
	pub fn as_func(&self) -> Option<LocalFunc<'s>> {
		match self {
			Self::Func(f) => Some(*f),
			_ => None,
		}
	}

	pub const fn value_type(&self) -> ValType {
		match self {
			Self::Str(..) => ValType::Str,
			Self::Num(..) => ValType::Num,
			#[cfg(feature = "exp-bigint")]
			Self::BigInt(..) => ValType::BigInt,
			Self::Arr(..) => ValType::Arr,
			Self::Obj(..) => ValType::Obj,
			Self::Bool(_) => ValType::Bool,
			Self::Null => ValType::Null,
			Self::Func(..) => ValType::Func,
		}
	}

	pub fn manifest(&self, s: &mut Scope<'s>, format: impl ManifestFormat) -> Result<String> {
		fn manifest_dyn<'s>(
			s: &mut Scope<'s>,
			val: &LocalVal<'s>,
			manifest: &dyn ManifestFormat,
		) -> Result<String> {
			manifest.manifest(s, val)
		}
		manifest_dyn(s, self, &format)
	}

	pub fn to_string(&self, s: &mut Scope<'s>) -> Result<IStr> {
		Ok(match self {
			Self::Bool(true) => "true".into(),
			Self::Bool(false) => "false".into(),
			Self::Null => "null".into(),
			Self::Str(s) => s.clone().into_flat(),
			_ => self.manifest(s, ToStringFormat).map(IStr::from)?,
		})
	}

	pub fn into_indexable(self) -> Result<IndexableVal<'s>> {
		Ok(match self {
			Self::Str(s) => IndexableVal::Str(s.into_flat()),
			Self::Arr(arr) => IndexableVal::Arr(arr),
			_ => bail!(ValueIsNotIndexable(self.value_type())),
		})
	}

	pub fn function(function: impl Into<LocalFunc<'s>>) -> Self {
		Self::Func(function.into())
	}
	pub fn string(string: impl Into<StrValue<'s>>) -> Self {
		Self::Str(string.into())
	}
	pub fn num(num: impl Into<NumValue>) -> Self {
		Self::Num(num.into())
	}
	pub fn try_num<V, E>(num: V) -> Result<Self, E>
	where
		NumValue: TryFrom<V, Error = E>,
	{
		Ok(Self::Num(num.try_into()?))
	}

	pub fn try_cmp(s: &mut Scope<'s>, a: &Self, b: &Self) -> Result<Ordering> {
		evaluate_compare_op(s, a, b, BinaryOpType::Lt)
	}
	pub fn try_mod(s: &mut Scope<'s>, a: &Self, b: &Self) -> Result<Self> {
		evaluate_mod_op(s, a, b)
	}
}

impl From<IStr> for LocalVal<'_> {
	fn from(value: IStr) -> Self {
		Self::string(value)
	}
}
impl From<String> for LocalVal<'_> {
	fn from(value: String) -> Self {
		Self::string(value)
	}
}
impl From<&str> for LocalVal<'_> {
	fn from(value: &str) -> Self {
		Self::string(value)
	}
}
impl<'s> From<LocalObj<'s>> for LocalVal<'s> {
	fn from(value: LocalObj<'s>) -> Self {
		Self::Obj(value)
	}
}
impl From<bool> for LocalVal<'_> {
	fn from(value: bool) -> Self {
		Self::Bool(value)
	}
}
impl From<TrivialVal> for LocalVal<'_> {
	fn from(tv: TrivialVal) -> Self {
		match tv {
			TrivialVal::Null => Self::Null,
			TrivialVal::Bool(b) => Self::Bool(b),
			TrivialVal::Num(n) => Self::Num(n),
			TrivialVal::Str(s) => Self::string(s),
		}
	}
}

const fn is_function_like(val: &LocalVal<'_>) -> bool {
	matches!(val, LocalVal::Func(_))
}

/// Native implementation of `std.primitiveEquals`
pub fn primitive_equals(val_a: &LocalVal<'_>, val_b: &LocalVal<'_>) -> Result<bool> {
	Ok(match (val_a, val_b) {
		(LocalVal::Bool(a), LocalVal::Bool(b)) => a == b,
		(LocalVal::Null, LocalVal::Null) => true,
		(LocalVal::Str(a), LocalVal::Str(b)) => a == b,
		(LocalVal::Num(a), LocalVal::Num(b)) => (a.get() - b.get()).abs() <= f64::EPSILON,
		#[cfg(feature = "exp-bigint")]
		(LocalVal::BigInt(a), LocalVal::BigInt(b)) => a.0 == b.0,
		(LocalVal::Arr(_), LocalVal::Arr(_)) => {
			bail!("primitiveEquals operates on primitive types, got array")
		}
		(LocalVal::Obj(_), LocalVal::Obj(_)) => {
			bail!("primitiveEquals operates on primitive types, got object")
		}
		(a, b) if is_function_like(a) && is_function_like(b) => {
			bail!("cannot test equality of functions")
		}
		(_, _) => false,
	})
}

/// Native implementation of `std.equals`
pub fn equals<'s>(s: &mut Scope<'s>, val_a: &LocalVal<'s>, val_b: &LocalVal<'s>) -> Result<bool> {
	if val_a.value_type() != val_b.value_type() {
		return Ok(false);
	}
	match (val_a, val_b) {
		(LocalVal::Arr(a), LocalVal::Arr(b)) => {
			if LocalArr::ptr_eq(*a, *b) {
				return Ok(true);
			}
			if a.len32() != b.len32() {
				return Ok(false);
			}
			for i in 0..a.len32() {
				scope!(let c, s);
				let a = a.get32(c, i)?.expect("length checked");
				let b = b.get32(c, i)?.expect("length checked");
				if !equals(c, &a, &b)? {
					return Ok(false);
				}
			}
			Ok(true)
		}
		(LocalVal::Obj(a), LocalVal::Obj(b)) => {
			if LocalObj::ptr_eq(*a, *b) {
				return Ok(true);
			}
			let fields = a.fields(
				s,
				#[cfg(feature = "exp-preserve-order")]
				false,
			);
			if fields
				!= b.fields(
					s,
					#[cfg(feature = "exp-preserve-order")]
					false,
				) {
				return Ok(false);
			}
			for field in fields {
				scope!(let c, s);
				let av = a.get(c, field.clone())?.expect("field exists");
				let bv = b.get(c, field)?.expect("field exists");
				if !equals(c, &av, &bv)? {
					return Ok(false);
				}
			}
			Ok(true)
		}
		(a, b) => Ok(primitive_equals(a, b)?),
	}
}
impl From<char> for StrValue<'_> {
	fn from(value: char) -> Self {
		Self::Flat(IStr::from(value))
	}
}
