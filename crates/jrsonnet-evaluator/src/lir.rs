use std::{
	cell::Cell,
	fmt::{self, Debug},
	num::NonZeroU32,
	ops::Deref,
	ptr::NonNull,
};

use jrsonnet_gc::{
	DropKind, IntoHeap, Leaf, Local, Member, RawGc, RootClone, Rootable, Scope, SendDrop, Trace,
	Visitor,
};
use jrsonnet_ir::{Source, SourceSpan};

use crate::analyze::LExpr;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Leaf)]
pub struct ExprId(NonZeroU32);

impl ExprId {
	fn idx(self) -> usize {
		self.0.get() as usize
	}
}

#[derive(Clone, Leaf)]
pub struct Spanned<T> {
	pub value: T,
	pub span: SourceSpan,
}

impl<T> Spanned<T> {
	pub fn new(value: T, span: SourceSpan) -> Self {
		Self { value, span }
	}
}

impl<T> Deref for Spanned<T> {
	type Target = T;
	fn deref(&self) -> &T {
		&self.value
	}
}

impl<T: Debug> Debug for Spanned<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		if f.alternate() {
			write!(f, "{:#?}", self.value)?;
		} else {
			write!(f, "{:?}", self.value)?;
		}
		write!(f, " from {:?}", self.span)
	}
}

#[derive(Leaf)]
#[leaf(non_moving)]
pub struct Code {
	source: Source,
	exprs: Box<[LExpr]>,
}

impl Code {
	pub(crate) fn new(source: Source, exprs: Vec<LExpr>) -> Self {
		Self {
			source,
			exprs: exprs.into_boxed_slice(),
		}
	}

	pub fn source(&self) -> &Source {
		&self.source
	}

	pub fn expr(&self, id: ExprId) -> &LExpr {
		&self.exprs[id.idx()]
	}

	pub fn root(&self) -> &LExpr {
		&self.exprs[0]
	}

	pub fn debug_root(&self) -> impl Debug + '_ {
		DebugExpr(self)
	}
}

impl Debug for Code {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Code")
			.field("source", &self.source)
			.field("exprs", &self.exprs.len())
			.finish()
	}
}

pub(crate) struct CodeBuilder {
	exprs: Vec<LExpr>,
}

impl Default for CodeBuilder {
	fn default() -> Self {
		Self {
			exprs: vec![LExpr::Super],
		}
	}
}

impl CodeBuilder {
	pub(crate) fn push(&mut self, expr: LExpr) -> ExprId {
		let id = ExprId(
			u32::try_from(self.exprs.len())
				.ok()
				.and_then(NonZeroU32::new)
				.expect("too many expressions"),
		);
		self.exprs.push(expr);
		id
	}

	pub(crate) fn get(&self, id: ExprId) -> &LExpr {
		&self.exprs[id.idx()]
	}

	pub(crate) fn finish(mut self, source: Source, root: ExprId) -> Code {
		if root.idx() == self.exprs.len() - 1 {
			let root = self.exprs.pop().expect("root exists");
			self.exprs[0] = root;
		} else {
			self.exprs.swap(0, root.idx());
		}
		Code::new(source, self.exprs)
	}
}

thread_local! {
	static DEBUG_CODE: Cell<Option<NonNull<Code>>> = const { Cell::new(None) };
}

struct DebugExpr<'a>(&'a Code);

impl Debug for DebugExpr<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let prev = DEBUG_CODE.replace(Some(NonNull::from(self.0)));
		let res = Debug::fmt(self.0.root(), f);
		DEBUG_CODE.set(prev);
		res
	}
}

fn with_debug_code<R>(f: impl FnOnce(Option<&Code>) -> R) -> R {
	let code = DEBUG_CODE.get();
	f(code.map(|c| unsafe { c.as_ref() }))
}

impl Debug for ExprId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		with_debug_code(|code| match code {
			Some(code) => Debug::fmt(code.expr(*self), f),
			None => write!(f, "ExprId({})", self.0),
		})
	}
}

pub struct Lir<'s, T: ?Sized + 'static = LExpr> {
	code: Local<'s, Code>,
	r: &'s T,
}

impl<T: ?Sized> Clone for Lir<'_, T> {
	fn clone(&self) -> Self {
		*self
	}
}
impl<T: ?Sized> Copy for Lir<'_, T> {}

impl<T: ?Sized> Deref for Lir<'_, T> {
	type Target = T;
	fn deref(&self) -> &T {
		self.r
	}
}

impl<T: ?Sized + Debug> Debug for Lir<'_, T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		Debug::fmt(self.r, f)
	}
}

impl<'s> Lir<'s, LExpr> {
	pub fn root(code: Local<'s, Code>) -> Self {
		Self {
			code,
			r: Local::into_ref(code).root(),
		}
	}

	pub fn new(code: Local<'s, Code>, id: ExprId) -> Self {
		Self {
			code,
			r: Local::into_ref(code).expr(id),
		}
	}
}

impl<'s, T: ?Sized> Lir<'s, T> {
	pub fn get(self) -> &'s T {
		self.r
	}

	pub fn code(self) -> &'s Code {
		Local::into_ref(self.code)
	}

	pub fn code_local(self) -> Local<'s, Code> {
		self.code
	}

	pub fn expr(self, id: ExprId) -> Lir<'s, LExpr> {
		Lir {
			code: self.code,
			r: self.code().expr(id),
		}
	}

	pub(crate) fn project<U: ?Sized>(self, r: &'s U) -> Lir<'s, U> {
		Lir { code: self.code, r }
	}

	pub fn source(self) -> &'s Source {
		self.code().source()
	}
}

pub struct HeapLir<T: ?Sized + 'static = LExpr> {
	code: Member<Code>,
	ptr: NonNull<T>,
}

impl<T: ?Sized> HeapLir<T> {
	pub fn get(&self) -> Lir<'_, T> {
		Lir {
			code: self.code.pinned(),
			r: unsafe { self.ptr.as_ref() },
		}
	}
}

impl<T: ?Sized + Debug> Debug for HeapLir<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		Debug::fmt(unsafe { self.ptr.as_ref() }, f)
	}
}

unsafe impl<T: ?Sized + 'static> Trace for HeapLir<T> {
	const DROP: DropKind = DropKind::None;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		visitor.visit(&self.code);
	}
}

unsafe impl<T: ?Sized + 'static> SendDrop for HeapLir<T> {}

unsafe impl<T: ?Sized + 'static> Rootable for HeapLir<T> {
	type Rooted<'s> = Lir<'s, T>;
	unsafe fn unroot(rooted: Lir<'_, T>) -> Self {
		Self {
			code: unsafe { Member::unroot(rooted.code) },
			ptr: NonNull::from(rooted.r),
		}
	}
	fn visit_locals(rooted: &Lir<'_, T>, f: &mut dyn FnMut(RawGc)) {
		Member::<Code>::visit_locals(&rooted.code, f);
	}
}

impl<T: ?Sized + 'static> RootClone for HeapLir<T> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Lir<'s, T> {
		Lir {
			code: self.code.root(scope),
			r: unsafe { self.ptr.as_ref() },
		}
	}
	unsafe fn copy_unrooted(&self) -> Self {
		Self {
			code: unsafe { self.code.copy_unrooted() },
			ptr: self.ptr,
		}
	}
}

impl<'r, T: ?Sized + 'static> IntoHeap<'r> for Lir<'r, T> {
	type Heap = HeapLir<T>;
	fn into_rooted(self) -> Lir<'r, T> {
		self
	}
}
