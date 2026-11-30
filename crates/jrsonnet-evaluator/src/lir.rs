use std::{
	cell::Cell,
	fmt::{self, Debug},
	num::NonZeroU32,
	ops::Deref,
	ptr::NonNull,
};

use jrsonnet_gc::{HeapProj, Leaf, Local, Proj};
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

pub type Lir<'s, T = LExpr> = Proj<'s, Code, T>;
pub type HeapLir<T = LExpr> = HeapProj<Code, T>;

pub trait LirExt<'s> {
	fn code(self) -> &'s Code;
	fn expr(self, id: ExprId) -> Lir<'s>;
	fn source(self) -> &'s Source;
}

impl<'s, T: ?Sized> LirExt<'s> for Lir<'s, T> {
	fn code(self) -> &'s Code {
		Local::into_ref(self.owner())
	}

	fn expr(self, id: ExprId) -> Lir<'s> {
		Proj::new(self.owner()).project(|c| c.expr(id))
	}

	fn source(self) -> &'s Source {
		self.code().source()
	}
}

macro_rules! project_variant {
	($lir:expr, $pat:pat => $out:expr) => {
		$lir.project(|__v| match __v {
			$pat => $out,
			_ => unreachable!(),
		})
	};
}
pub(crate) use project_variant;
