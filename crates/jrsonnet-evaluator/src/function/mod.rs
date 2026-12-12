use std::fmt::Debug;

use jrsonnet_gc::{IStr, IntoHeap, Local, Member, RootClone as _, Scope, Trace, scope};
use jrsonnet_ir::{BinaryOpType, SourceSpan};
pub use jrsonnet_macros::builtin;

use self::{
	builtin::{Builtin, StaticBuiltin},
	prepared::{PreparedCall, parse_prepared_builtin_call},
};
use crate::{
	LocalVal, Result, Thunk,
	analyze::{LDestruct, LExpr, LFunction, LSlot, LVisitor, LocalSlot, visit_lexpr},
	arr::arridx,
	ctx::{Context, HeapPackedContextSupThis, PackedContextSupThis},
	ensure_sufficient_stack,
	error::Error,
	evaluate::{destructure::destruct, evaluate, evaluate_trivial, expr_thunk},
	lir::{Code, ExprId, HeapLir, Lir, LirExt as _},
	val::HeapVal,
};

pub mod builtin;
mod native;
pub(crate) mod prepared;

pub use jrsonnet_ir::function::*;
pub use native::NativeFn;
pub use prepared::{HeapPreparedFuncVal, PreparedFuncVal};

/// Function callsite location.
/// Either from other jsonnet code, specified by expression location, or from native (without location).
#[derive(Clone, Copy)]
pub struct CallLocation<'l>(pub Option<&'l SourceSpan>);
impl<'l> CallLocation<'l> {
	/// Construct new location for calls coming from specified jsonnet expression location.
	pub const fn new(loc: &'l SourceSpan) -> Self {
		Self(Some(loc))
	}
}
impl CallLocation<'static> {
	/// Construct new location for calls coming from native code.
	pub const fn native() -> Self {
		Self(None)
	}
}

/// Represents Jsonnet function defined in code.
#[derive(Trace)]
#[gc(drop = deferred, no_root)]
pub struct FuncDesc {
	/// # Example
	///
	/// In expressions like this, deducted to `a`, unspecified otherwise.
	/// ```jsonnet
	/// local a = function() ...
	/// local a() ...
	/// { a: function() ... }
	/// { a() = ... }
	/// ```
	#[gc(leaf)]
	pub name: IStr,
	pub(crate) body_captures: HeapPackedContextSupThis,

	pub func: HeapLir<LFunction>,
}

impl Debug for FuncDesc {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("FuncDesc")
			.field("name", &self.name)
			.finish_non_exhaustive()
	}
}

impl FuncDesc {
	pub fn signature(&self) -> FunctionSignature {
		self.func.get().signature.clone()
	}

	#[inline]
	fn call<'s>(
		&'s self,
		s: &mut Scope<'s>,
		unnamed: &[Thunk<'s>],
		named: &[Thunk<'s>],
		prepared: &PreparedCall,
	) -> Result<LocalVal<'s>> {
		let body_ctx = self.body_ctx(s, unnamed, named, prepared);
		let func = self.func.get();
		let body = func.expr(func.body);
		ensure_sufficient_stack(|| evaluate(s, body_ctx, body))
	}

	#[inline(never)]
	fn body_ctx<'s>(
		&'s self,
		s: &mut Scope<'s>,
		unnamed: &[Thunk<'s>],
		named: &[Thunk<'s>],
		prepared: &PreparedCall,
	) -> Context<'s> {
		let func = self.func.get();
		let params = func.project(|f| f.params.as_slice());
		self.body_captures.root(s).enter(s, |s, fill, ctx| {
			// Place each provided arg-thunk into its destructured slots.
			for (param_idx, thunk) in unnamed.iter().enumerate() {
				destruct(
					s,
					params.project(|p| &p[param_idx].destruct),
					fill,
					thunk.clone(),
					ctx,
				);
			}
			for &(param_idx, arg_idx) in prepared.named() {
				destruct(
					s,
					params.project(|p| &p[param_idx].destruct),
					fill,
					named[arg_idx].clone(),
					ctx,
				);
			}

			for &param_idx in prepared.defaults() {
				let param = params.project(|p| &p[param_idx]);
				let (shape, expr) = param.default.as_ref().expect("default exists");
				let env = ctx.enter_using(s, shape);
				let thunk = expr_thunk(s, env, func, *expr);
				destruct(s, param.project(|p| &p.destruct), fill, thunk, ctx);
			}
		})
	}

	pub fn evaluate_trivial<'s>(&self) -> Option<LocalVal<'s>> {
		let func = self.func.get();
		evaluate_trivial(func.code().expr(func.body))
	}
}

/// Represents a Jsonnet function value, including plain functions and user-provided builtins.
#[allow(clippy::module_name_repetitions)]
#[derive(Trace)]
#[gc(rooted = LocalFunc, rooted_derive(Clone, Copy))]
pub enum HeapFunc {
	/// Plain function implemented in jsonnet.
	Normal(Member<FuncDesc>),
	/// Builtin without captured state.
	Static(&'static &'static dyn Builtin),
	/// User-provided function.
	Builtin(Member<dyn Builtin>),
}

impl Debug for LocalFunc<'_> {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::Normal(arg0) => f.debug_tuple("Normal").field(&**arg0).finish(),
			Self::Static(arg0) => f.debug_tuple("Builtin").field(&arg0.name()).finish(),
			Self::Builtin(arg0) => f.debug_tuple("Builtin").field(&arg0.name()).finish(),
		}
	}
}

#[allow(clippy::unnecessary_wraps)]
#[builtin]
pub const fn builtin_id(x: Thunk<'_>) -> Thunk<'_> {
	x
}

impl<'s> LocalFunc<'s> {
	pub fn builtin<'r, R>(s: &mut Scope<'s>, builtin: R) -> Self
	where
		R: IntoHeap<'r>,
		dyn Builtin: jrsonnet_gc::DynCoerce<R::Heap>,
	{
		Self::Builtin(s.alloc_dyn::<dyn Builtin, R>(builtin))
	}

	pub const fn static_builtin<B: StaticBuiltin>() -> Self {
		Self::Static(B::INSTANCE)
	}

	pub fn identity() -> Self {
		Self::static_builtin::<builtin_id>()
	}

	fn builtin_ref(&self) -> Option<&dyn Builtin> {
		match self {
			Self::Normal(_) => None,
			Self::Static(b) => Some(**b),
			Self::Builtin(b) => Some(&**b),
		}
	}

	pub fn params(&self) -> FunctionSignature {
		match self {
			Self::Normal(p) => p.signature(),
			Self::Static(b) => b.params(),
			Self::Builtin(b) => b.params(),
		}
	}
	/// Amount of non-default required arguments
	pub fn params_len32(&self) -> u32 {
		arridx(self.params().iter().filter(|p| !p.has_default()).count())
	}
	/// Function name, as defined in code.
	pub fn name(&self) -> IStr {
		match self {
			Self::Normal(normal) => normal.name.clone(),
			Self::Static(b) => b.name().into(),
			Self::Builtin(b) => b.name().into(),
		}
	}

	#[expect(
		clippy::inline_always,
		reason = "separate frame on the recursive call path"
	)]
	#[inline(always)]
	pub(crate) fn evaluate_prepared(
		self,
		s: &mut Scope<'s>,
		prepared: &PreparedCall,
		loc: CallLocation<'_>,
		unnamed: &[Thunk<'s>],
		named: &[Thunk<'s>],
		_tailstrict: bool,
	) -> Result<LocalVal<'s>> {
		scope!(let c, s, escapable);
		let r = match self {
			LocalFunc::Normal(func) => Local::into_ref(func).call(c, unnamed, named, prepared),
			LocalFunc::Static(b) => call_builtin(c, *b, loc, prepared, unnamed, named),
			LocalFunc::Builtin(b) => {
				call_builtin(c, Local::into_ref(b), loc, prepared, unnamed, named)
			}
		};
		c.escape::<Result<HeapVal, Error>>(r)
	}

	/// Is this function an identity function.
	///
	/// This function should only be used for optimization, not for the conditional logic, i.e code should work with syntetic identity function too
	pub fn is_identity(&self) -> bool {
		self.builtin_ref()
			.is_some_and(|b| b.as_any().downcast_ref::<builtin_id>().is_some())
	}

	pub fn evaluate_trivial(&self) -> Option<LocalVal<'s>> {
		match self {
			Self::Normal(n) => n.evaluate_trivial(),
			Self::Static(_) | Self::Builtin(_) => None,
		}
	}

	pub fn ptr_eq(a: Self, b: Self) -> bool {
		match (a, b) {
			(Self::Normal(a), Self::Normal(b)) => Local::ptr_eq(a, b),
			(Self::Builtin(a), Self::Builtin(b)) => Local::ptr_eq(a, b),
			(Self::Static(a), Self::Static(b)) => std::ptr::eq(a, b),
			_ => false,
		}
	}
}

impl<B: StaticBuiltin> From<B> for LocalFunc<'_> {
	fn from(_: B) -> Self {
		Self::Static(B::INSTANCE)
	}
}

#[derive(Clone, Copy, Debug)]
pub enum FoldKind {
	/// `function(acc, x) acc + <expr>`
	Left,
	/// `function(x, acc) <expr> + acc`
	Right,
}

/// A folding lambda specialised to `acc + <expr>` (or `<expr> + acc`)
///
///  `<expr>` does not reference `acc`. Lets the caller skip building an
/// intermediate accumulator value per step and instead append each
/// per-element result directly to an output buffer.
pub struct Folder<'f> {
	func: &'f FuncDesc,
	value_destruct: Lir<'f, LDestruct>,
	expr: Lir<'f>,
}

impl<'f> Folder<'f> {
	/// Evaluate `<expr>` with the current element bound to the non-acc param.
	pub fn eval<'s>(&self, s: &mut Scope<'s>, x: Thunk<'s>) -> Result<LocalVal<'s>>
	where
		'f: 's,
	{
		let body_ctx = self.func.body_captures.root(s).enter(s, |s, fill, ctx| {
			destruct(s, self.value_destruct, fill, x, ctx);
		});
		ensure_sufficient_stack(|| evaluate(s, body_ctx, self.expr))
	}
}

struct ReferencesLocal {
	slot: LocalSlot,
	found: bool,
}

impl LVisitor for ReferencesLocal {
	fn visit_lslot(&mut self, slot: LSlot) {
		if let LSlot::Local(s) = slot
			&& s.0 == self.slot.0
		{
			self.found = true;
		}
	}
	fn visit_lexpr(&mut self, code: &Code, e: ExprId) {
		if self.found {
			return;
		}
		visit_lexpr(self, code, e);
	}
}

fn references_local(code: &Code, expr: ExprId, slot: LocalSlot) -> bool {
	let mut v = ReferencesLocal { slot, found: false };
	v.visit_lexpr(code, expr);
	v.found
}

impl<'s> LocalFunc<'s> {
	pub fn as_folder(self, kind: FoldKind) -> Option<Folder<'s>> {
		let Self::Normal(desc) = self else {
			return None;
		};
		let desc = Local::into_ref(desc);
		let func = desc.func.get();
		if func.params.len() != 2 {
			return None;
		}
		if func.params.iter().any(|p| p.default.is_some()) {
			return None;
		}

		let (acc_idx, value_idx) = match kind {
			FoldKind::Left => (0, 1),
			FoldKind::Right => (1, 0),
		};

		let acc_slot = match &func.params[acc_idx].destruct {
			LDestruct::Full(s) => *s,
			#[cfg(feature = "exp-destruct")]
			_ => return None,
		};

		let LExpr::BinaryOp { lhs, op, rhs } = func.code().expr(func.body) else {
			return None;
		};
		if *op != BinaryOpType::Add {
			return None;
		}
		let (acc_side, expr_side) = match kind {
			FoldKind::Left => (lhs, rhs),
			FoldKind::Right => (rhs, lhs),
		};
		let LExpr::Slot(LSlot::Local(s)) = func.code().expr(*acc_side) else {
			return None;
		};
		if s.0 != acc_slot.0 {
			return None;
		}
		if references_local(func.code(), *expr_side, acc_slot) {
			return None;
		}

		Some(Folder {
			func: desc,
			value_destruct: func.project(|f| &f.params[value_idx].destruct),
			expr: func.expr(*expr_side),
		})
	}
}

pub(crate) fn evaluate_method<'s>(
	s: &mut Scope<'s>,
	ctx: crate::Context<'s>,
	name: IStr,
	func: Lir<'s, LFunction>,
) -> LocalVal<'s> {
	let body_captures = ctx.pack_captures_sup_this(s, &func.body_shape);
	let desc = s.alloc(FuncDescRooted {
		name,
		body_captures,
		func,
	});
	LocalVal::Func(LocalFunc::Normal(desc))
}

#[inline(never)]
fn call_builtin<'s>(
	s: &mut Scope<'s>,
	b: &dyn Builtin,
	loc: CallLocation<'_>,
	prepared: &PreparedCall,
	unnamed: &[Thunk<'s>],
	named: &[Thunk<'s>],
) -> Result<LocalVal<'s>> {
	let args = parse_prepared_builtin_call(prepared, b.params(), unnamed, named);
	b.call(s, loc, &args)
}
