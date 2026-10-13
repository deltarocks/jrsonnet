//! Static analysis of jsonnet IR.
//!
//! Walks the IR tree and produces a lowered IR (`LExpr`) with named locals resolved to numeric [`LocalId`] and
//! dependency analysis markers for every expression describing which objects and locals the expression depends on
//!
//! ```jsonnet
//! {
//!     a: $, // `a` is top-object-dependent.
//!     b: {
//!         // `b` is NOT object-dependent for the top object: it only references
//!         // things inside itself. `b` is built once per top-level object.
//!         a: $,
//!     },
//! }
//! ```

use drop_bomb::DropBomb;
use jrsonnet_interner::IStr;
use jrsonnet_ir::{
	ArgsDesc, AssertExpr, AssertStmt, BinaryOp, BinaryOpType, BindSpec, CompSpec, Destruct, Expr,
	ExprParams, FieldName, ForSpecData, IdentityKind, IfElse, IfSpecData, ImportKind, NumValue,
	ObjBody, ObjComp, ObjMembers, Slice, SliceDesc, Source, SourceSpan, Span, UnaryOpType,
	Visibility,
	function::{FunctionSignature, ParamDefault, ParamParse},
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::{
	arr::arridx,
	error::{format_found, suggest_names},
	gc::WithCapacityExt as _,
	lir::{Code, CodeBuilder, ExprId, Spanned},
	obj::{ObjFieldFlags, ObjShape, ShapeField, ordering::FieldIndex},
};

#[derive(Debug, Clone, Copy)]
#[must_use]
pub struct AnalysisResult {
	/// Highest object, on which identity the value is dependent. `u32::MAX` = not dependent at all
	pub object_dependent_depth: u32,
	/// Highest (outermost) local frame, on which this value depends.
	/// `u32::MAX` = not dependent at all.
	pub local_dependent_depth: u32,
	/// Deepest (innermost) local frame, on which this value depends.
	/// `<local_dependent_depth` = not dependent at all.
	pub local_dependent_depth_max: u32,
}

impl Default for AnalysisResult {
	fn default() -> Self {
		Self {
			object_dependent_depth: u32::MAX,
			local_dependent_depth: u32::MAX,
			local_dependent_depth_max: 0,
		}
	}
}

impl AnalysisResult {
	fn depend_on_object(&mut self, depth: u32) {
		if depth < self.object_dependent_depth {
			self.object_dependent_depth = depth;
		}
	}
	fn depend_on_local(&mut self, depth: u32) {
		self.local_dependent_depth = self.local_dependent_depth.min(depth);
		self.local_dependent_depth_max = self.local_dependent_depth_max.max(depth);
	}
	fn taint_by(&mut self, other: AnalysisResult) {
		self.depend_on_object(other.object_dependent_depth);
		self.local_dependent_depth = self.local_dependent_depth.min(other.local_dependent_depth);
		self.local_dependent_depth_max = self
			.local_dependent_depth_max
			.max(other.local_dependent_depth_max);
	}
	/// True if any local was depended on. False for the default (no-deps) state.
	fn has_local_deps(&self) -> bool {
		self.local_dependent_depth_max >= self.local_dependent_depth
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Acyclic)]
pub struct LocalId(pub u32);

impl LocalId {
	fn idx(self) -> usize {
		self.0 as usize
	}
	fn defined_before(self, other: Self) -> bool {
		self.0 < other.0
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Acyclic)]
pub enum LSlot {
	/// Enclosing frame locals (sibling letrec, params, etc.).
	Local(LocalSlot),
	/// Enclosing closure's capture pack.
	Capture(CaptureSlot),
}

#[derive(Debug, Acyclic)]
pub struct ClosureShape {
	pub captures: Box<[LSlot]>,
	pub n_locals: u16,
}

struct LocalDefinition {
	name: IStr,
	span: Option<Span>,
	/// At which frame depth this local was defined
	defined_at_depth: u32,
	/// Min frame depth, at which this local was used. `u32::MAX` = not used at all.
	/// This check won't catch unused argument closures, i.e:
	/// ```jsonnet
	/// local
	///     a = b,
	///     b = a,
	/// ; 2 + 2
	///
	/// ```
	/// Both `a` and `b` here are "used", but the whole closure was not used here.
	used_at_depth: u32,
	/// Used as part of the current frame closure
	used_by_sibling: bool,
	/// Analysys result for value of this local
	analysis: AnalysisResult,
	/// Has `analysis` been filled in?
	/// For sanity checking, locals are initialized in batchs, use `first_uninitialized_local`
	analyzed: bool,
	/// During walk over uninitialized vars, we can't refer to analysis results of other locals,
	/// but we need to. To make that work, for each variable in variable frame we capture its closure,
	/// by looking at referenced variables.
	scratch_referenced: bool,
}

impl LocalDefinition {
	fn use_at(&mut self, depth: u32) {
		if depth == self.defined_at_depth {
			self.used_by_sibling = true;
			return;
		}
		if depth < self.used_at_depth {
			self.used_at_depth = depth;
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq, Leaf)]
pub enum TrivialVal {
	Null,
	Bool(bool),
	Num(NumValue),
	Str(IStr),
}

impl From<jrsonnet_ir::TrivialVal<'_>> for TrivialVal {
	fn from(value: jrsonnet_ir::TrivialVal<'_>) -> Self {
		match value {
			jrsonnet_ir::TrivialVal::Null => Self::Null,
			jrsonnet_ir::TrivialVal::Bool(v) => Self::Bool(v),
			jrsonnet_ir::TrivialVal::Num(v) => Self::Num(v),
			jrsonnet_ir::TrivialVal::Str(v) => Self::Str(v.into()),
		}
	}
}

#[derive(Debug, Leaf)]
pub enum LExpr {
	Slot(LSlot),
	Trivial(TrivialVal),
	Arr {
		shape: ClosureShape,
		items: Box<[ExprId]>,
	},
	ArrConst(Vec<TrivialVal>),
	ArrComp(Box<LArrComp>),
	Obj(LObjBody),
	ObjExtend(ExprId, LObjBody),
	UnaryOp(UnaryOpType, ExprId),
	BinaryOp {
		lhs: ExprId,
		op: BinaryOpType,
		rhs: ExprId,
	},
	AssertExpr {
		assert: LAssertStmt,
		rest: ExprId,
	},
	Error(SourceSpan, ExprId),
	LocalExpr(Box<LLocalExpr>),
	Import {
		kind: Spanned<ImportKind>,
		path: IStr,
	},
	Apply {
		applicable: ExprId,
		args: Box<Spanned<LArgsDesc>>,
		tailstrict: bool,
	},
	Index {
		indexable: ExprId,
		parts: Vec<LIndexPart>,
	},
	Function(Box<LFunction>),
	IdentityFunction,
	IfElse {
		cond: ExprId,
		cond_then: ExprId,
		cond_else: Option<ExprId>,
	},
	Slice(LSliceExpr),
	Super,

	/// Allows partial evaluation of broken expression tree,
	/// expressions with failed static analysis end up here
	BadLocal(&'static str),
}

#[derive(Debug, Acyclic)]
pub struct LLocalExpr {
	pub frame_shape: ClosureShape,
	pub binds: Vec<LBind>,
	pub body: ExprId,
}

#[derive(Debug, Acyclic)]
pub struct LFunction {
	pub name: Option<IStr>,
	pub params: Vec<LParam>,
	pub signature: FunctionSignature,

	pub body_shape: ClosureShape,
	pub body: ExprId,
}

#[derive(Debug, Acyclic)]
pub struct LParam {
	pub name: Option<IStr>,
	pub destruct: LDestruct,

	pub default: Option<(ClosureShape, ExprId)>,
}

#[derive(Debug, Acyclic)]
pub struct LBind {
	pub destruct: LDestruct,
	pub value_shape: ClosureShape,
	pub value: ExprId,
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Acyclic)]
pub struct CaptureSlot(pub(crate) u16);
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Acyclic)]
pub struct LocalSlot(pub(crate) u16);

#[derive(Debug, Acyclic)]
pub enum LDestruct {
	Full(LocalSlot),
	#[cfg(feature = "exp-destruct")]
	Skip,
	#[cfg(feature = "exp-destruct")]
	Array {
		start: Vec<LDestruct>,
		rest: Option<LDestructRest>,
		end: Vec<LDestruct>,
	},
	#[cfg(feature = "exp-destruct")]
	Object {
		fields: Vec<LDestructField>,
		rest: Option<LDestructRest>,
	},
}

#[derive(Debug, Clone, Copy, Acyclic)]
pub enum LDestructRest {
	Keep(LocalSlot),
	Drop,
}

#[derive(Debug, Acyclic)]
pub struct LDestructField {
	pub name: IStr,
	pub into: Option<LDestruct>,
	pub default: Option<(ClosureShape, ExprId)>,
}

impl LDestruct {
	pub fn each_slot<F: FnMut(LocalSlot)>(&self, f: &mut F) {
		match self {
			Self::Full(s) => f(*s),
			#[cfg(feature = "exp-destruct")]
			Self::Skip => {}
			#[cfg(feature = "exp-destruct")]
			Self::Array { start, rest, end } => {
				for d in start {
					d.each_slot(f);
				}
				if let Some(LDestructRest::Keep(s)) = rest {
					f(*s);
				}
				for d in end {
					d.each_slot(f);
				}
			}
			#[cfg(feature = "exp-destruct")]
			Self::Object { fields, rest } => {
				for field in fields {
					if let Some(into) = &field.into {
						into.each_slot(f);
					} else {
						unreachable!("shorthand object destruct must store `into`");
					}
				}
				if let Some(LDestructRest::Keep(s)) = rest {
					f(*s);
				}
			}
		}
	}

	pub fn slots(&self) -> SmallVec<[LocalSlot; 1]> {
		let mut out = SmallVec::new();
		self.each_slot(&mut |s| out.push(s));
		out
	}
}

#[derive(Debug, Acyclic)]
pub struct LSliceExpr {
	pub value: ExprId,
	pub start: Option<ExprId>,
	pub end: Option<ExprId>,
	pub step: Option<ExprId>,
}

#[derive(Debug, Acyclic)]
pub struct LArgsDesc {
	pub unnamed: Vec<ExprId>,
	pub names: Vec<IStr>,
	pub values: Vec<ExprId>,
}

#[derive(Debug, Acyclic)]
pub struct LAssertStmt {
	pub cond: Spanned<ExprId>,
	pub message: Option<ExprId>,
}

#[derive(Debug, Acyclic)]
pub struct LIndexPart {
	pub span: SourceSpan,
	pub value: ExprId,
	#[cfg(feature = "exp-null-coaelse")]
	pub null_coaelse: bool,
}

#[derive(Debug, Acyclic)]
pub enum LObjBody {
	MemberList(LObjMembers),
	StaticMembers(Box<LObjStaticMembers>),
	ObjComp(Box<LObjComp>),
}

#[derive(Debug, Acyclic)]
pub struct LObjMembers {
	pub frame_shape: ClosureShape,
	/// If current object identity (`super`/`this`/`$`) is used, `this` should
	/// be saved to the specified local slot.
	pub this: Option<LocalSlot>,
	/// Set if dollar should also be assigned to object identity, `this` should also be set (TODO: proper type-level validation)
	pub set_dollar: bool,
	/// True iff `super` is referenced by this object's members.
	pub uses_super: bool,

	pub locals: Vec<LBind>,
	pub asserts: Option<Box<LObjAsserts>>,
	pub fields: Vec<LFieldMember>,
}

#[derive(Debug, Acyclic)]
pub struct LObjStaticMembers {
	pub frame_shape: ClosureShape,
	pub this: Option<LocalSlot>,
	pub set_dollar: bool,
	pub uses_super: bool,

	pub locals: Vec<LBind>,
	pub asserts: Option<Box<LObjAsserts>>,

	pub shape: ObjShape,
	pub bindings: Vec<(ClosureShape, ExprId)>,
}

#[derive(Debug, Acyclic)]
pub struct LObjComp {
	pub frame_shape: ClosureShape,
	pub this: Option<LocalSlot>,
	pub set_dollar: bool,
	pub uses_super: bool,

	pub locals: Vec<LBind>,
	pub field: LFieldMember,
	pub compspecs: Vec<LCompSpec>,
}

#[derive(Debug, Acyclic)]
pub struct LFieldMember {
	pub name: LFieldName,
	pub plus: bool,
	pub visibility: Visibility,
	pub value: Rc<(ClosureShape, LExpr)>,
}

#[derive(Debug, Acyclic)]
pub struct LClosure<T: Acyclic> {
	pub shape: ClosureShape,
	pub value: T,
}

#[derive(Debug, Acyclic)]
pub struct LObjAsserts {
	pub shape: ClosureShape,
	pub asserts: Vec<LAssertStmt>,
}

#[derive(Debug, Acyclic)]
pub enum LFieldName {
	Fixed(IStr),
	Dyn(LExpr),
}
impl LFieldName {
	fn function_name(&self) -> Option<IStr> {
		match self {
			LFieldName::Fixed(istr) => Some(istr.clone()),
			LFieldName::Dyn(_) => None,
		}
	}
}

#[derive(Debug, Acyclic)]
pub struct LArrComp {
	pub value_shape: ClosureShape,
	pub value: Rc<LExpr>,
	pub compspecs: Vec<LCompSpec>,
}

#[derive(Debug, Acyclic)]
pub enum LCompSpec {
	If(ExprId),
	For {
		frame_shape: ClosureShape,
		destruct: LDestruct,
		over: ExprId,
		/// Is `over` does not depend on any variable introduced by an earlier for-spec in this comprehension chain
		/// Note: If true, then the `over` expression should be evaluated OUTSIDE of the compspec closure, using the
		/// outer arraycomp/objcomp context.
		loop_invariant: bool,
	},
	#[cfg(feature = "exp-object-iteration")]
	ForObj {
		frame_shape: ClosureShape,
		key: LocalSlot,
		visibility: jrsonnet_ir::Visibility,
		value: LDestruct,
		over: ExprId,
		/// Note: If true, then the `over` expression should be evaluated OUTSIDE of the compspec closure, using the
		/// outer arraycomp/objcomp context.
		loop_invariant: bool,
	},
}

struct FrameAlloc<'s> {
	first_in_frame: LocalId,
	stack: &'s mut AnalysisStack,
	bomb: DropBomb,
}
impl<'s> FrameAlloc<'s> {
	fn new(stack: &'s mut AnalysisStack) -> Self {
		FrameAlloc {
			first_in_frame: stack.next_local_id(),
			stack,
			bomb: DropBomb::new("binding frame state"),
		}
	}

	fn push_locals_closure(&mut self) -> ClosureOnStack {
		self.stack.push_closure_a(self.first_in_frame)
	}

	fn define_local(&mut self, name: IStr, span: Option<Span>) -> Option<(LocalId, LocalSlot)> {
		let id = self.stack.next_local_id();
		let stack = self.stack.local_by_name.entry(name.clone()).or_default();
		if let Some(&existing) = stack.last()
			&& !existing.defined_before(self.first_in_frame)
		{
			self.stack.report_error(
				format!("local is already defined in the current frame: {name}"),
				span,
			);
			return None;
		}
		stack.push(id);
		self.stack.local_defs.push(LocalDefinition {
			name,
			span,
			defined_at_depth: self.stack.depth,
			used_at_depth: u32::MAX,
			used_by_sibling: false,
			analysis: AnalysisResult::default(),
			analyzed: false,
			scratch_referenced: false,
		});
		let def = self.stack.defining_closure_mut();
		Some((id, def.define_local(id)))
	}
	fn alloc_bind(&mut self, bind: &BindSpec) -> Option<LDestruct> {
		match bind {
			BindSpec::Field { into, .. } => self.alloc_destruct(into),
			BindSpec::Function { name, .. } => {
				let (_, id) = self.define_local(name.value.into(), Some(name.span))?;
				Some(LDestruct::Full(id))
			}
		}
	}
	fn alloc_destruct(&mut self, destruct: &Destruct) -> Option<LDestruct> {
		Some(match destruct {
			Destruct::Full(name) => {
				let (_, id) = self.define_local(name.value.into(), Some(name.span))?;
				LDestruct::Full(id)
			}
			#[cfg(feature = "exp-destruct")]
			Destruct::Skip => LDestruct::Skip,
			#[cfg(feature = "exp-destruct")]
			Destruct::Array { start, rest, end } => {
				let start = start
					.iter()
					.map(|d| self.alloc_destruct(d))
					.collect::<Option<Vec<_>>>()?;
				let rest = match rest {
					Some(jrsonnet_ir::DestructRest::Keep(name)) => {
						let (_, id) = self.define_local((*name).into(), None)?;
						Some(LDestructRest::Keep(id))
					}
					Some(jrsonnet_ir::DestructRest::Drop) => Some(LDestructRest::Drop),
					None => None,
				};
				let end = end
					.iter()
					.map(|d| self.alloc_destruct(d))
					.collect::<Option<Vec<_>>>()?;
				LDestruct::Array { start, rest, end }
			}
			#[cfg(feature = "exp-destruct")]
			Destruct::Object { fields, rest } => {
				let mut l_fields: Vec<(IStr, LDestruct)> = Vec::with_capacity(fields.len());
				// Allocate destruct LocalIds, then analyse defaults
				for (name, into, _default) in *fields {
					let into = if let Some(inner) = into {
						self.alloc_destruct(inner)?
					} else {
						let (_, id) = self.define_local((*name).into(), None)?;
						LDestruct::Full(id)
					};
					l_fields.push((IStr::from(*name), into));
				}
				// All locals exist, so defaults can reference any sibling.
				let l_fields: Vec<LDestructField> = l_fields
					.into_iter()
					.zip(fields.iter())
					.map(|((name, into), (_n, _i, default))| {
						let default = match default {
							Some(e) => {
								let mut default_taint = AnalysisResult::default();
								Some(self.stack.in_using_closure(|stack| {
									analyze(&e.value, stack, &mut default_taint)
								}))
							}
							None => None,
						};
						LDestructField {
							name,
							into: Some(into),
							default,
						}
					})
					.collect();
				let rest = match rest {
					Some(jrsonnet_ir::DestructRest::Keep(name)) => {
						let (_, id) = self.define_local((*name).into(), None)?;
						Some(LDestructRest::Keep(id))
					}
					Some(jrsonnet_ir::DestructRest::Drop) => Some(LDestructRest::Drop),
					None => None,
				};
				LDestruct::Object {
					fields: l_fields,
					rest,
				}
			}
		})
	}

	fn finish(self) -> PendingInit<'s> {
		let Self {
			first_in_frame,
			stack,
			bomb,
		} = self;
		let first_after_frame = stack.next_local_id();
		PendingInit {
			first_after_frame,
			stack,
			closures: Closures {
				referenced: vec![],
				spec_shapes: vec![],
				first_in_frame,
			},
			bomb,
		}
	}
}

/// Frame state: `LocalIds` allocated, values not yet analysed.
struct PendingInit<'s> {
	first_after_frame: LocalId,
	stack: &'s mut AnalysisStack,
	closures: Closures,
	bomb: DropBomb,
}

impl<'s> PendingInit<'s> {
	/// Record the analysis of a spec's value: stamp every id bound by the
	/// spec with `analysis`, collect the spec's same-frame references, and
	/// append them to `closures`.
	fn record_spec_init(&mut self, destruct: &LDestruct, analysis: AnalysisResult) {
		let mut refs: SmallVec<[LocalId; 4]> = SmallVec::new();
		for i in self.closures.first_in_frame.0..self.first_after_frame.0 {
			let def = &mut self.stack.local_defs[i as usize];
			if def.scratch_referenced {
				refs.push(LocalId(i));
				def.scratch_referenced = false;
			}
		}

		let mut ids_count = 0;
		let first_local = self.stack.top_defining_local();
		destruct.each_slot(&mut |slot| {
			ids_count += 1;
			let id = LocalId(first_local.0 + u32::from(slot.0));
			let def = &mut self.stack.local_defs[id.idx()];
			debug_assert!(!def.analyzed, "sanity: local {:?} analysed twice", def.name);
			def.analysis = analysis;
			def.analyzed = true;
		});
		self.closures.push_spec(ids_count, &refs);
	}
	/// After all specs are analysed, propagate dependency information between
	/// siblings to a fix-point, then switch to "body" mode.
	fn finish(self) -> PendingBody<'s> {
		let Self {
			first_after_frame,
			closures,
			stack,
			bomb,
		} = self;

		debug_assert_eq!(
			first_after_frame,
			stack.next_local_id(),
			"frame initialisation left unfinished locals"
		);

		debug_assert_eq!(
			closures.spec_shapes.iter().map(|(_, d)| *d).sum::<usize>(),
			(first_after_frame.0 - closures.first_in_frame.0) as usize,
			"closures destruct-id counts must match frame local count"
		);

		let mut changed = true;
		while changed {
			changed = false;
			for spec in closures.iter_specs() {
				for id_raw in spec.ids.clone() {
					let user = LocalId(id_raw);
					for &used in spec.references {
						changed |= stack.propagate_analysis(user, used);
					}
				}
			}
		}

		stack.depth += 1;
		PendingBody {
			first_after_frame,
			closures,
			stack,
			bomb,
		}
	}
}

/// Frame state: values analysed, body not yet walked.
struct PendingBody<'s> {
	first_after_frame: LocalId,
	closures: Closures,
	stack: &'s mut AnalysisStack,
	bomb: DropBomb,
}
impl PendingBody<'_> {
	/// After the body is processed, drop the frame's locals and emit any
	/// "unused local" warnings.
	fn finish(self) {
		let PendingBody {
			first_after_frame,
			closures,
			stack,
			mut bomb,
		} = self;
		bomb.defuse();
		stack.depth -= 1;

		debug_assert_eq!(
			first_after_frame,
			stack.next_local_id(),
			"nested scopes must be popped before outer frames"
		);

		let mut changed = true;
		while changed {
			changed = false;
			for spec in closures.iter_specs() {
				// Effective used_at_depth for the spec = min over its ids.
				let mut min_used_at = u32::MAX;
				for id_raw in spec.ids.clone() {
					min_used_at = min_used_at.min(stack.local_defs[id_raw as usize].used_at_depth);
				}
				if min_used_at == u32::MAX {
					continue;
				}
				for &used in spec.references {
					let used_def = &mut stack.local_defs[used.idx()];
					if min_used_at < used_def.used_at_depth {
						used_def.used_at_depth = min_used_at;
						changed = true;
					}
				}
			}
		}

		let drained: Vec<LocalDefinition> = stack
			.local_defs
			.drain(closures.first_in_frame.idx()..)
			.collect();
		for (i, def) in drained.iter().enumerate().rev() {
			let id = LocalId(closures.first_in_frame.0 + arridx(i));
			let stack_locals = stack
				.local_by_name
				.get_mut(&def.name)
				.expect("local must be in name map");
			let popped = stack_locals.pop().expect("name stack should not be empty");
			debug_assert_eq!(popped, id, "name stack integrity");
			if stack_locals.is_empty() {
				stack.local_by_name.remove(&def.name);
			}

			if def.used_at_depth == u32::MAX {
				if def.used_by_sibling {
					stack.report_warning(
						format!("local is only referenced by unused siblings: {}", def.name),
						def.span,
					);
				} else {
					stack.report_warning(format!("unused local: {}", def.name), def.span);
				}
			} else if def.analysis.local_dependent_depth > def.defined_at_depth
				&& def.analysis.object_dependent_depth > def.defined_at_depth
				&& def.defined_at_depth != 0
			{
				// The value doesn't depend on anything defined at or inside
				// this local's scope - can be hoisted, unfortunately not automatically.
				stack.report_warning(
					format!("local could be hoisted to an outer scope: {}", def.name),
					def.span,
				);
			}
		}
	}
}

struct Closures {
	/// All the referenced locals, maybe repeated multiple times
	/// It is recorded as continous vec of sets, I.e we have
	/// a = 1, 2, 3
	/// b = 3, 4, 5, 6
	/// And in `referenced` we have `[ 1, 2, 3, 3, 4, 5, 6 ]`. To actually get, which closure refers to which element, see `spec_shapes`...
	/// Flat concatenation of sibling-local references across all specs.
	referenced: Vec<LocalId>,
	/// Amount of elements per closure, for the above case it is a = 3, b = 4, so here
	/// lies `[ 3, 4 ]`
	/// ~~closures: Vec<usize>,~~
	/// Finally, we have destructs.
	/// Because single destruct references single closure, but destructs to multiple locals, we have even more complicated structure.
	/// Luckly, every destruct is not interleaved with each other, so here we can have full list...
	/// Imagine having (LocalId(20), LocalId(21)), we need to save it to the Map, but we know that the numbers are sequential, so here we store number of consequent elements
	/// for each destruct starting from `first_destruct_local`
	/// ~~destructs: Vec<usize>,~~
	///
	/// => two of those fields were merged, as there is currently no per-destruct tracking of closures.
	/// For each spec in order: `(references_count, destruct_ids_count)`.
	/// `references_count` tells us how many entries of `referenced` belong
	/// to this spec; `destruct_ids_count` tells us how many `LocalIds` it
	/// binds.
	spec_shapes: Vec<(usize, usize)>,
	/// This is not a related doccomment, just a continuation of docs for previous fields.
	/// Having
	/// ```jsonnet
	/// local
	///     [a, b, c] = [d, e, f],
	///     [d, e, f] = [a, b, c, h],
	///     h = 1,
	/// ;
	/// ```
	///
	/// We have total of 7 locals
	/// First local here is `a` => `first_destruct_local` = `a`
	/// For first closure `[a, b, c] = [d, e, f]` we have 3 referenced locals = [d, e, f] => `referenced += [d, e, f]`, `closures += 3`; 3 destructs = [a, b, c] => `destructs += 3`
	/// [d, e, f] = [a, b, c, h], => `referenced += [a, b, c, h]`, `closures += 4`, `destructs += 3` (Note that this destruct will fail at runtime,
	///                                                                                               this thing should not care about that, it only captures what the value are referencing)
	/// h = 1 => referenced += [], closures += 0, destructs += 1
	/// And the result is
	///
	/// ```rust,ignore
	/// Closures {
	///     referenced: vec![d, e, f, a, b, c, h]
	///     spec_shapes: vec![(3, 3), (4, 3), (0, 1)],
	///     first_destruct_label: a,
	/// }
	/// ```
	///
	/// Reconstruction of that:
	///
	/// We know that we start with a
	/// We get the first number from destructs: `destructs.shift() == 3` => `destructs = [3, 1]`
	/// 3 elements counting from a => [a, b, c]
	/// Then we take first number from closures: `closures.shift() == 3` => `closures = [4, 0]`
	/// Then we take 3 items from referenced: `referenced.shift()x3 == d, e, f` => `referenced = [a, b, c, h]`
	///
	/// Thus we have [a, b, c] = [d, e, f]
	first_in_frame: LocalId,
}

struct Closure<'a> {
	references: &'a [LocalId],
	ids: std::ops::Range<u32>,
}

impl Closures {
	fn push_spec(&mut self, destruct_ids_count: usize, refs: &[LocalId]) {
		self.referenced.extend_from_slice(refs);
		self.spec_shapes.push((refs.len(), destruct_ids_count));
	}

	fn iter_specs(&self) -> impl Iterator<Item = Closure<'_>> {
		let mut refs = self.referenced.as_slice();
		let mut next_id = self.first_in_frame.0;
		self.spec_shapes.iter().map(move |(refs_len, dest_count)| {
			let (this_refs, rest) = refs.split_at(*refs_len);
			refs = rest;
			let start = next_id;
			next_id += arridx(*dest_count);
			Closure {
				references: this_refs,
				ids: start..next_id,
			}
		})
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagLevel {
	Error,
	Warning,
}

#[derive(Debug, Clone, Acyclic)]
pub struct Diagnostic {
	pub level: DiagLevel,
	pub message: String,
	pub span: Option<SourceSpan>,
}

struct DefiningClosure {
	first_local: LocalId,
	n_locals: u16,
}

impl DefiningClosure {
	fn resolve(&self, target: LocalId) -> Option<LocalSlot> {
		let end = self.first_local.0 + u32::from(self.n_locals);
		if target.0 >= self.first_local.0 && target.0 < end {
			Some(LocalSlot(
				u16::try_from(target.0 - self.first_local.0).expect("local slots overflow"),
			))
		} else {
			None
		}
	}
	fn define_local(&mut self, local: LocalId) -> LocalSlot {
		let slot = self.n_locals;
		let id = self.first_local.0 + u32::from(slot);
		debug_assert_eq!(local.0, id);
		self.n_locals = self.n_locals.checked_add(1).expect("local slots overflow");
		LocalSlot(slot)
	}
}

/// Per-closure capture computation state.
struct ClosureFrame {
	/// Closure may allocate locals
	defining: Option<DefiningClosure>,
	/// `LocalId` => capture index
	captures: FxHashMap<LocalId, CaptureSlot>,
	/// Capture sources in insertion order; consumed by `pop_closure_frame`.
	capture_sources: Vec<LSlot>,
}

#[allow(clippy::struct_excessive_bools)]
pub struct AnalysisStack {
	local_defs: Vec<LocalDefinition>,
	/// Shadowing isn't used in jsonnet much, 2 because `SmallVec` allows to store 2 ptr-sized without overhead.
	/// TODO: Add test for this assumption (sizeof(SmallVec<[usize; 1]>) == sizeof(SmallVec<[usize; 2]>))
	local_by_name: FxHashMap<IStr, SmallVec<[LocalId; 2]>>,

	/// Depth of the current locals frame.
	depth: u32,
	/// Last depth, at which object has appeared. `u32::MAX` = not appeared at all
	last_object_depth: u32,
	/// First depth, at which object has appeared. `u32::MAX` = not appeared at all
	/// $ refers to this object.
	first_object_depth: u32,

	/// `LocalId` bound to the innermost object's `this`
	this_local: Option<LocalId>,
	/// Outermost object `this`, aka `$`
	dollar_alias: Option<LocalId>,
	/// True iff `self` has been referenced in the current object immediate members (not nested children).
	cur_self_used: bool,
	/// True iff `super` has been referenced in the current object immediate members.
	cur_super_used: bool,
	/// True iff `$` has been referenced anywhere since the outermost object's scope was entered.
	dollar_used: bool,

	/// Stack of closure frames (innermost on top).
	closure_stack: Vec<ClosureFrame>,

	diagnostics: Vec<Diagnostic>,
	/// Whenever analysis would be broken due to static analysis error.
	errored: bool,

	code: CodeBuilder,
	source: Source,
}

#[must_use]
struct ClosureOnStack {
	bomb: DropBomb,
}

impl AnalysisStack {
	pub fn new(source: Source) -> Self {
		Self {
			local_defs: Vec::new(),
			local_by_name: FxHashMap::default(),
			depth: 0,
			last_object_depth: u32::MAX,
			first_object_depth: u32::MAX,
			this_local: None,
			dollar_alias: None,
			cur_self_used: false,
			cur_super_used: false,
			dollar_used: false,
			closure_stack: Vec::new(),
			diagnostics: Vec::new(),
			errored: false,
			code: CodeBuilder::default(),
			source,
		}
	}

	fn source_span(&self, span: Span) -> SourceSpan {
		SourceSpan(self.source.clone(), span.0, span.1)
	}

	fn push(&mut self, expr: LExpr) -> ExprId {
		self.code.push(expr)
	}

	fn push_root_closure(&mut self, externals: u16) -> ClosureOnStack {
		assert!(
			self.closure_stack.is_empty(),
			"root is only possible with empty stack"
		);

		self.closure_stack.push(ClosureFrame {
			defining: Some(DefiningClosure {
				first_local: LocalId(0),
				n_locals: externals,
			}),
			captures: FxHashMap::default(),
			capture_sources: Vec::new(),
		});

		ClosureOnStack {
			bomb: DropBomb::new("root closure"),
		}
	}

	fn push_closure_a(&mut self, first_local: LocalId) -> ClosureOnStack {
		self.closure_stack.push(ClosureFrame {
			defining: Some(DefiningClosure {
				first_local,
				n_locals: 0,
			}),
			captures: FxHashMap::default(),
			capture_sources: Vec::new(),
		});
		ClosureOnStack {
			bomb: DropBomb::new("closure with locals"),
		}
	}

	#[inline]
	fn in_using_closure<T>(
		&mut self,
		inner: impl FnOnce(&mut AnalysisStack) -> T,
	) -> (ClosureShape, T) {
		fn push_closure_b(stack: &mut AnalysisStack) -> ClosureOnStack {
			stack.closure_stack.push(ClosureFrame {
				defining: None,
				captures: FxHashMap::default(),
				capture_sources: Vec::new(),
			});
			ClosureOnStack {
				bomb: DropBomb::new("closure with locals"),
			}
		}
		let closure = push_closure_b(self);
		let v = inner(self);
		let shape = self.pop_closure(closure);
		(shape, v)
	}

	fn pop_closure(&mut self, mut closure: ClosureOnStack) -> ClosureShape {
		closure.bomb.defuse();
		let frame = self.closure_stack.pop().expect("closure frame");
		ClosureShape {
			captures: frame.capture_sources.into_boxed_slice(),
			n_locals: frame.defining.map(|d| d.n_locals).unwrap_or_default(),
		}
	}

	/// Temporarily detach closure frames above `keep_len` so an expression
	/// can be re-analyzed as if it lived in the outer closure context.
	fn reanalyze_in_outer_closure<T>(
		&mut self,
		keep_len: usize,
		inner: impl FnOnce(&mut AnalysisStack) -> T,
	) -> T {
		let saved: Vec<ClosureFrame> = self.closure_stack.split_off(keep_len);
		let diag_len = self.diagnostics.len();
		let prev_errored = self.errored;
		let v = inner(self);
		self.diagnostics.truncate(diag_len);
		self.errored = prev_errored;
		self.closure_stack.extend(saved);
		v
	}

	/// Resolve a `LocalId` reference to an `LSlot` against the innermost
	/// closure frame. May insert capture entries up the closure stack as
	/// needed.
	fn resolve_to_slot(&mut self, target: LocalId) -> LSlot {
		let top = self.closure_stack.len();
		debug_assert!(top > 0, "resolve_to_slot called with no closure frame");
		Self::resolve_at(&mut self.closure_stack, top - 1, target)
	}

	fn resolve_at(stack: &mut [ClosureFrame], idx: usize, target: LocalId) -> LSlot {
		if let Some(def) = &stack[idx].defining {
			if let Some(resolved) = def.resolve(target) {
				return LSlot::Local(resolved);
			}
		} else {
			// A sibling letrec slot must never be packed as a capture, or
			// it would read an empty `OnceCell`.
			for j in (0..idx).rev() {
				if let Some(def) = &stack[j].defining {
					if let Some(resolved) = def.resolve(target) {
						return LSlot::Local(resolved);
					}
					break;
				}
			}
		}
		if let Some(&cap_idx) = stack[idx].captures.get(&target) {
			return LSlot::Capture(cap_idx);
		}
		debug_assert!(idx > 0, "no enclosing closure frame for target {target:?}");
		let parent_slot = Self::resolve_at(stack, idx - 1, target);
		let frame = &mut stack[idx];
		let cap_idx = CaptureSlot(
			frame
				.capture_sources
				.len()
				.try_into()
				.expect("frame has more than u16::MAX captures"),
		);
		frame.capture_sources.push(parent_slot);
		frame.captures.insert(target, cap_idx);
		LSlot::Capture(cap_idx)
	}

	fn next_local_id(&self) -> LocalId {
		LocalId(arridx(self.local_defs.len()))
	}

	fn report_error(&mut self, msg: impl Into<String>, span: Option<Span>) {
		self.errored = true;
		let span = span.map(|span| self.source_span(span));
		self.diagnostics.push(Diagnostic {
			level: DiagLevel::Error,
			message: msg.into(),
			span,
		});
	}
	fn report_warning(&mut self, msg: impl Into<String>, span: Option<Span>) {
		let span = span.map(|span| self.source_span(span));
		self.diagnostics.push(Diagnostic {
			level: DiagLevel::Warning,
			message: msg.into(),
			span,
		});
	}

	fn use_local(&mut self, name: &IStr, span: Span, taint: &mut AnalysisResult) -> Option<LSlot> {
		let Some(ids) = self.local_by_name.get(name) else {
			let names = suggest_names(name, self.local_by_name.keys());
			self.report_error(
				format!("undefined local: {name}{}", format_found(&names, "local")),
				Some(span),
			);
			return None;
		};
		let id = *ids.last().expect("empty stacks should be removed");
		let depth = self.depth;
		let def = &mut self.local_defs[id.idx()];
		def.use_at(depth);
		taint.depend_on_local(def.defined_at_depth);
		if def.analyzed {
			taint.taint_by(def.analysis);
		} else {
			def.scratch_referenced = true;
		}
		Some(self.resolve_to_slot(id))
	}

	/// Assign name to the value provided externally, e.g `std`.
	pub fn define_external_local(&mut self, name: IStr, id: LocalId) {
		assert!(
			self.local_defs.iter().all(|d| d.analyzed),
			"external locals must be defined before the root expression is analysed"
		);
		assert_eq!(
			id,
			self.next_local_id(),
			"external local id mismatch for {name} (externals must be defined in allocation order)"
		);
		self.local_defs.push(LocalDefinition {
			name: name.clone(),
			span: None,
			defined_at_depth: 0,
			used_at_depth: u32::MAX,
			used_by_sibling: false,
			analysis: AnalysisResult::default(),
			analyzed: true,
			scratch_referenced: false,
		});
		self.local_by_name.entry(name).or_default().push(id);
	}

	fn defining_closure_mut(&mut self) -> &mut DefiningClosure {
		self.closure_stack
			.iter_mut()
			.rev()
			.find_map(|c| c.defining.as_mut())
			.expect("no enclosing defining closure frame")
	}
	fn defining_closure(&self) -> &DefiningClosure {
		self.closure_stack
			.iter()
			.rev()
			.find_map(|c| c.defining.as_ref())
			.expect("no enclosing defining closure frame")
	}
}

impl AnalysisStack {
	fn top_defining_local(&self) -> LocalId {
		self.defining_closure().first_local
	}

	/// Merge `used`'s analysis into `user`'s analysis and record that `user`
	/// transitively depends on `used` (same-frame sibling reference).
	/// Returns `true` if `user`'s analysis changed.
	fn propagate_analysis(&mut self, user: LocalId, used: LocalId) -> bool {
		let (used_analysis, used_defined_at_depth) = {
			let u = &self.local_defs[used.idx()];
			(u.analysis, u.defined_at_depth)
		};
		let user_def = &mut self.local_defs[user.idx()];
		let before_obj = user_def.analysis.object_dependent_depth;
		let before_loc = user_def.analysis.local_dependent_depth;
		let before_loc_max = user_def.analysis.local_dependent_depth_max;
		user_def.analysis.taint_by(used_analysis);
		user_def.analysis.depend_on_local(used_defined_at_depth);
		before_obj != user_def.analysis.object_dependent_depth
			|| before_loc != user_def.analysis.local_dependent_depth
			|| before_loc_max != user_def.analysis.local_dependent_depth_max
	}
}

mod names {
	use crate::names;

	names! {
		this: "this",
	}
}

// Object scope helpers
impl AnalysisStack {
	#[inline]
	fn in_object_scope<T>(
		&mut self,
		inner: impl FnOnce(&mut AnalysisStack) -> T,
	) -> (ObjectUsage, ClosureShape, T) {
		fn enter_object_scope(stack: &mut AnalysisStack) -> ObjectScope {
			let is_outermost = stack.first_object_depth == u32::MAX;
			let this_id = stack.next_local_id();
			let closure = stack.push_closure_a(this_id);
			let pushed = stack.push_pseudo_local(names::this());
			debug_assert_eq!(pushed, this_id, "this pseudo-local id");
			let scope = ObjectScope {
				this_id,
				is_outermost,
				prev_this_local: stack.this_local,
				prev_dollar_alias: stack.dollar_alias,
				prev_cur_self_used: stack.cur_self_used,
				prev_cur_super_used: stack.cur_super_used,
				prev_dollar_used: is_outermost.then_some(stack.dollar_used),
				prev_last_object: stack.last_object_depth,
				prev_first_object: stack.first_object_depth,
				closure,
			};

			stack.this_local = Some(scope.this_id);
			if is_outermost {
				stack.dollar_alias = Some(scope.this_id);
				stack.first_object_depth = stack.depth;
				stack.dollar_used = false;
			}
			stack.last_object_depth = stack.depth;
			stack.cur_self_used = false;
			stack.cur_super_used = false;
			scope
		}

		fn leave_object_scope(
			stack: &mut AnalysisStack,
			scope: ObjectScope,
		) -> (ObjectUsage, ClosureShape) {
			let ObjectScope {
				this_id,
				is_outermost,
				prev_this_local,
				prev_dollar_alias,
				prev_cur_self_used,
				prev_cur_super_used,
				prev_dollar_used,
				prev_last_object,
				prev_first_object,
				closure,
			} = scope;
			let _ = stack.local_defs.pop().expect("this pseudo-local exists");
			debug_assert_eq!(stack.local_defs.len(), this_id.0 as usize);

			let set_dollar = is_outermost && stack.dollar_used;
			let usage = ObjectUsage {
				this_used: stack.cur_self_used || stack.cur_super_used || set_dollar,
				uses_super: stack.cur_super_used,
				set_dollar,
			};

			stack.this_local = prev_this_local;
			stack.dollar_alias = prev_dollar_alias;
			stack.cur_self_used = prev_cur_self_used;
			stack.cur_super_used = prev_cur_super_used;
			if let Some(prev) = prev_dollar_used {
				stack.dollar_used = prev;
			}
			stack.last_object_depth = prev_last_object;
			stack.first_object_depth = prev_first_object;

			let frame_shape = stack.pop_closure(closure);
			(usage, frame_shape)
		}
		let scope = enter_object_scope(self);
		let v = inner(self);
		let (usage, shape) = leave_object_scope(self, scope);
		(usage, shape, v)
	}

	fn push_pseudo_local(&mut self, name: IStr) -> LocalId {
		let id = self.next_local_id();
		self.local_defs.push(LocalDefinition {
			name,
			span: None,
			defined_at_depth: self.depth,
			used_at_depth: u32::MAX,
			used_by_sibling: false,
			analysis: AnalysisResult::default(),
			analyzed: true,
			scratch_referenced: false,
		});
		{
			let def = self.defining_closure_mut();
			let _ = def.define_local(id);
		}
		id
	}

	fn use_this(&mut self, taint: &mut AnalysisResult) -> Option<LSlot> {
		let id = self.this_local?;
		self.cur_self_used = true;
		self.use_pseudo_local(id, taint);
		Some(self.resolve_to_slot(id))
	}

	fn use_super(&mut self, taint: &mut AnalysisResult) -> Option<()> {
		let id = self.this_local?;
		self.cur_super_used = true;
		self.use_pseudo_local(id, taint);
		Some(())
	}

	fn use_dollar(&mut self, taint: &mut AnalysisResult) -> Option<LSlot> {
		let id = self.dollar_alias?;
		self.dollar_used = true;
		self.use_pseudo_local(id, taint);
		Some(self.resolve_to_slot(id))
	}

	// TODO: Dedicated type for object references instead of "pseudo local" BS, idk
	fn use_pseudo_local(&mut self, id: LocalId, taint: &mut AnalysisResult) {
		let depth = self.depth;
		let def = &mut self.local_defs[id.idx()];
		def.use_at(depth);
		taint.depend_on_local(def.defined_at_depth);
		taint.depend_on_object(def.defined_at_depth);
	}
}

#[must_use]
struct ObjectScope {
	this_id: LocalId,
	is_outermost: bool,
	prev_this_local: Option<LocalId>,
	prev_dollar_alias: Option<LocalId>,
	prev_cur_self_used: bool,
	prev_cur_super_used: bool,
	prev_dollar_used: Option<bool>,
	prev_last_object: u32,
	prev_first_object: u32,
	closure: ClosureOnStack,
}

struct ObjectUsage {
	this_used: bool,
	uses_super: bool,
	set_dollar: bool,
}

fn analyze_assert(
	stmt: &AssertStmt,
	stack: &mut AnalysisStack,
	taint: &mut AnalysisResult,
) -> LAssertStmt {
	let cond = analyze(&stmt.assertion.value, stack, taint);
	let message = stmt.message.as_ref().map(|m| analyze(m, stack, taint));
	LAssertStmt {
		cond: Spanned::new(cond, stack.source_span(stmt.assertion.span)),
		message,
	}
}

#[allow(clippy::too_many_lines)]
pub fn analyze_named(
	name: IStr,
	expr: &Expr,
	stack: &mut AnalysisStack,
	taint: &mut AnalysisResult,
) -> ExprId {
	if let Expr::Function(span, params, body) = expr {
		return analyze_function(Some(name), *span, params, body, stack, taint);
	}
	analyze(expr, stack, taint)
}
#[allow(clippy::too_many_lines)]
pub fn analyze(expr: &Expr, stack: &mut AnalysisStack, taint: &mut AnalysisResult) -> ExprId {
	let lowered = match expr {
		Expr::Identity(span, l) => match l {
			IdentityKind::This => stack.use_this(taint).map_or_else(
				|| {
					stack.report_error("`self` used outside of object", Some(*span));
					LExpr::BadLocal("self")
				},
				LExpr::Slot,
			),
			IdentityKind::Super => {
				if stack.use_super(taint).is_some() {
					LExpr::Super
				} else {
					stack.report_error("`super` used outside of object", Some(*span));
					LExpr::BadLocal("super")
				}
			}
			IdentityKind::Dollar => stack.use_dollar(taint).map_or_else(
				|| {
					stack.report_error("`$` used outside of object", Some(*span));
					LExpr::BadLocal("$")
				},
				LExpr::Slot,
			),
		},
		Expr::Trivial(tv) => LExpr::Trivial((*tv).into()),
		Expr::Var(v) => stack
			.use_local(&IStr::from(v.value), v.span, taint)
			.map_or_else(|| LExpr::BadLocal("ref"), LExpr::Slot),
		Expr::Arr(a) => {
			if a.iter().all(|i| matches!(i, Expr::Trivial(_))) {
				let trivials: Vec<_> = a
					.iter()
					.map(|i| match i {
						Expr::Trivial(tv) => (*tv).into(),
						_ => unreachable!("checked above"),
					})
					.collect();
				LExpr::ArrConst(trivials)
			} else {
				let (shape, items) = stack.in_using_closure(|stack| {
					a.iter()
						.map(|v| analyze(v, stack, taint))
						.collect::<Box<[_]>>()
				});
				LExpr::Arr { shape, items }
			}
		}
		Expr::ArrComp(inner, comp) => analyze_arr_comp(inner, comp, stack, taint),
		Expr::Obj(obj) => LExpr::Obj(analyze_obj_body(obj, stack, taint)),
		Expr::ObjExtend(base, obj) => {
			let base = analyze(base, stack, taint);
			LExpr::ObjExtend(base, analyze_obj_body(obj, stack, taint))
		}
		Expr::UnaryOp(op, value) => LExpr::UnaryOp(*op, analyze(value, stack, taint)),
		Expr::BinaryOp(op) => {
			let BinaryOp {
				lhs,
				op: optype,
				rhs,
			} = &**op;
			let lhs = analyze(lhs, stack, taint);
			let rhs = analyze(rhs, stack, taint);
			LExpr::BinaryOp {
				lhs,
				op: *optype,
				rhs,
			}
		}
		Expr::AssertExpr(assert) => {
			let AssertExpr { assert, rest } = &**assert;
			let assert = analyze_assert(assert, stack, taint);
			let rest = analyze(rest, stack, taint);
			LExpr::AssertExpr { assert, rest }
		}
		Expr::LocalExpr(binds, body) => return analyze_local_expr(binds, body, stack, taint),
		Expr::Import(kind, path_expr) => {
			if let Expr::Trivial(jrsonnet_ir::TrivialVal::Str(path)) = &**path_expr {
				LExpr::Import {
					kind: Spanned::new(kind.value, stack.source_span(kind.span)),
					path: IStr::from(*path),
				}
			} else {
				stack.report_error("import path must be a string literal", Some(kind.span));
				LExpr::BadLocal("bad import")
			}
		}
		Expr::ErrorStmt(span, inner) => {
			LExpr::Error(stack.source_span(*span), analyze(inner, stack, taint))
		}
		Expr::Apply(applicable, args, tailstrict) => {
			let applicable = analyze(applicable, stack, taint);
			let ArgsDesc {
				unnamed,
				names,
				values,
			} = &args.value;
			let unnamed = unnamed.iter().map(|a| analyze(a, stack, taint)).collect();
			let values = values.iter().map(|a| analyze(a, stack, taint)).collect();
			LExpr::Apply {
				applicable,
				args: Box::new(Spanned::new(
					LArgsDesc {
						unnamed,
						names: names.iter().map(|name| IStr::from(*name)).collect(),
						values,
					},
					stack.source_span(args.span),
				)),
				tailstrict: *tailstrict,
			}
		}
		Expr::Index { indexable, parts } => {
			let indexable = analyze(indexable, stack, taint);
			let parts = parts
				.iter()
				.map(|p| {
					let value = analyze(&p.value, stack, taint);
					LIndexPart {
						span: stack.source_span(p.span),
						value,
						#[cfg(feature = "exp-null-coaelse")]
						null_coaelse: p.null_coaelse,
					}
				})
				.collect();
			LExpr::Index { indexable, parts }
		}
		Expr::Function(span, params, body) => {
			return analyze_function(None, *span, params, body, stack, taint);
		}
		Expr::IfElse(ifelse) => {
			let IfElse {
				cond,
				cond_then,
				cond_else,
			} = &**ifelse;
			let cond = analyze(&cond.cond, stack, taint);
			let cond_then = analyze(cond_then, stack, taint);
			let cond_else = cond_else.as_ref().map(|e| analyze(e, stack, taint));
			LExpr::IfElse {
				cond,
				cond_then,
				cond_else,
			}
		}
		Expr::Slice(slice) => {
			let Slice {
				value,
				slice: SliceDesc { start, end, step },
			} = &**slice;
			let value = analyze(value, stack, taint);
			let start = start.as_ref().map(|e| analyze(&e.value, stack, taint));
			let end = end.as_ref().map(|e| analyze(&e.value, stack, taint));
			let step = step.as_ref().map(|e| analyze(&e.value, stack, taint));
			LExpr::Slice(LSliceExpr {
				value,
				start,
				end,
				step,
			})
		}
	};
	stack.push(lowered)
}

fn analyze_local_expr(
	binds: &[BindSpec],
	body: &Expr,
	stack: &mut AnalysisStack,
	taint: &mut AnalysisResult,
) -> ExprId {
	if binds.is_empty() {
		return analyze(body, stack, taint);
	}
	let frame_start = stack.next_local_id();
	let closure = stack.push_closure_a(frame_start);
	let (l_binds, body_expr) = process_local_frame(binds, stack, taint, |stack, taint| {
		analyze(body, stack, taint)
	});
	let frame_shape = stack.pop_closure(closure);
	stack.push(LExpr::LocalExpr(Box::new(LLocalExpr {
		frame_shape,
		binds: l_binds,
		body: body_expr,
	})))
}

fn analyze_bind_value(
	bind: &BindSpec,
	stack: &mut AnalysisStack,
	taint: &mut AnalysisResult,
) -> ExprId {
	match bind {
		BindSpec::Field {
			value: Expr::Function(span, params, value),
			into: Destruct::Full(name),
		} => analyze_function(Some(name.value.into()), *span, params, value, stack, taint),
		BindSpec::Field { value, .. } => analyze(value, stack, taint),
		BindSpec::Function {
			params,
			value,
			name,
		} => analyze_function(
			Some(name.value.into()),
			name.span,
			params,
			value,
			stack,
			taint,
		),
	}
}

fn process_local_frame<R>(
	binds: &[BindSpec],
	stack: &mut AnalysisStack,
	taint: &mut AnalysisResult,
	body_fn: impl FnOnce(&mut AnalysisStack, &mut AnalysisResult) -> R,
) -> (Vec<LBind>, R) {
	let mut alloc = FrameAlloc::new(stack);

	let mut destructs: Vec<Option<LDestruct>> = Vec::with_capacity(binds.len());
	for bind in binds {
		destructs.push(alloc.alloc_bind(bind));
	}
	let mut pending = alloc.finish();

	let mut l_binds: Vec<LBind> = Vec::with_capacity(binds.len());
	for (bind, destruct) in binds.iter().zip(destructs) {
		let mut value_taint = AnalysisResult::default();
		let (value_shape, value) = pending
			.stack
			.in_using_closure(|stack| analyze_bind_value(bind, stack, &mut value_taint));
		taint.taint_by(value_taint);
		if let Some(destruct) = destruct {
			pending.record_spec_init(&destruct, value_taint);
			l_binds.push(LBind {
				destruct,
				value_shape,
				value,
			});
		} else {
			pending.closures.push_spec(0, &[]);
		}
	}

	let body_frame = pending.finish();
	let result = body_fn(body_frame.stack, taint);
	body_frame.finish();

	(l_binds, result)
}

fn analyze_function(
	name: Option<IStr>,
	span: Span,
	params: &ExprParams,
	body: &Expr,
	stack: &mut AnalysisStack,
	taint: &mut AnalysisResult,
) -> ExprId {
	let mut alloc = FrameAlloc::new(stack);
	let closure = alloc.push_locals_closure();

	let mut param_destructs: Vec<Option<LDestruct>> = Vec::with_capacity(params.exprs.len());
	for p in params.exprs {
		param_destructs.push(alloc.alloc_destruct(&p.destruct));
	}

	let mut pending = alloc.finish();

	let mut l_params: Vec<LParam> = Vec::with_capacity(params.exprs.len());
	for (p, destruct) in params.exprs.iter().zip(param_destructs) {
		let mut value_taint = AnalysisResult::default();
		let default = p.default.as_ref().map_or_else(
			|| None,
			|d| {
				Some(
					pending
						.stack
						.in_using_closure(|stack| analyze(d, stack, &mut value_taint)),
				)
			},
		);
		taint.taint_by(value_taint);
		if let Some(destruct) = destruct {
			let name = match &p.destruct {
				Destruct::Full(n) => Some(IStr::from(n.value)),
				#[cfg(feature = "exp-destruct")]
				_ => None,
			};
			pending.record_spec_init(&destruct, value_taint);
			l_params.push(LParam {
				name,
				destruct,
				default,
			});
		} else {
			pending.closures.push_spec(0, &[]);
		}
	}

	let body_frame = pending.finish();
	let body_expr = analyze(body, body_frame.stack, taint);
	body_frame.finish();
	let body_shape = stack.pop_closure(closure);

	// function(x) x is an identity function
	if l_params.len() == 1 && l_params[0].default.is_none() {
		#[allow(irrefutable_let_patterns, reason = "refutable with exp-destruct")]
		if let LDestruct::Full(param_slot) = &l_params[0].destruct
			&& let LExpr::Slot(LSlot::Local(s)) = stack.code.get(body_expr)
			&& s == param_slot
		{
			stack.report_warning(
				"do not define identity functions manually, use std.id instead",
				Some(span),
			);
			return stack.push(LExpr::IdentityFunction {});
		}
	}

	stack.push(LExpr::Function(Box::new(LFunction {
		name,
		params: l_params,
		signature: FunctionSignature::new(
			params
				.exprs
				.iter()
				.map(|p| {
					ParamParse::new(p.destruct.name(), ParamDefault::exists(p.default.is_some()))
				})
				.collect(),
		),
		body_shape,
		body: body_expr,
	})))
}

fn analyze_obj_body(
	obj: &ObjBody,
	stack: &mut AnalysisStack,
	taint: &mut AnalysisResult,
) -> LObjBody {
	match obj {
		ObjBody::MemberList(members) => {
			let lowered = analyze_obj_members(members, stack, taint);
			match try_lower_static(lowered) {
				Ok(static_members) => LObjBody::StaticMembers(Box::new(static_members)),
				Err(member_list) => LObjBody::MemberList(Box::new(member_list)),
			}
		}
		ObjBody::ObjComp(comp) => LObjBody::ObjComp(Box::new(analyze_obj_comp(comp, stack, taint))),
	}
}

fn try_lower_static(members: LObjMembers) -> Result<LObjStaticMembers, LObjMembers> {
	let mut names = Vec::with_capacity(members.fields.len());
	for f in &members.fields {
		match &f.name {
			LFieldName::Fixed(name) => names.push(name),
			LFieldName::Dyn(_) => return Err(members),
		}
	}
	let unique = if names.len() <= 16 {
		names
			.iter()
			.enumerate()
			.all(|(i, name)| !names[..i].contains(name))
	} else {
		let mut seen: FxHashSet<&IStr> = FxHashSet::with_capacity(names.len());
		names.iter().all(|name| seen.insert(*name))
	};
	if !unique {
		return Err(members);
	}

	let LObjMembers {
		frame_shape,
		this,
		set_dollar,
		uses_super,
		locals,
		asserts,
		fields,
	} = members;

	let mut shape_fields = Vec::with_capacity(fields.len());
	let mut bindings = Vec::with_capacity(fields.len());
	let mut next_index = FieldIndex::default();
	for f in fields {
		let LFieldName::Fixed(name) = f.name else {
			unreachable!("checked above");
		};
		let index = next_index;
		next_index = next_index.next();
		shape_fields.push(ShapeField {
			name,
			flags: ObjFieldFlags::new(f.plus, f.visibility),
			location: None,
			index,
		});
		bindings.push(f.value);
	}

	Ok(LObjStaticMembers {
		frame_shape,
		this,
		set_dollar,
		uses_super,
		locals,
		asserts,
		shape: ObjShape::new(shape_fields),
		bindings,
	})
}

fn analyze_obj_members(
	members: &ObjMembers,
	stack: &mut AnalysisStack,
	taint: &mut AnalysisResult,
) -> LObjMembers {
	let ObjMembers {
		locals,
		asserts,
		fields,
	} = members;

	// Names are analyzed in enclosing scope, they can't depend on locals or self/super
	let field_names: Vec<LFieldName> = fields
		.iter()
		.map(|f| match &f.name.value {
			FieldName::Fixed(s) => LFieldName::Fixed(IStr::from(*s)),
			FieldName::Dyn(e) => LFieldName::Dyn(analyze(e, stack, taint)),
		})
		.collect();

	let (usage, frame_shape, (l_binds, (l_asserts_opt, l_fields))) =
		stack.in_object_scope(|stack| {
			process_local_frame(locals, stack, taint, |stack, taint| {
				let l_asserts_opt = if asserts.is_empty() {
					None
				} else {
					let (shape, l_asserts) = stack.in_using_closure(|stack| {
						let mut l_asserts = Vec::with_capacity(asserts.len());
						for a in *asserts {
							let mut assert_taint = AnalysisResult::default();
							l_asserts.push(analyze_assert(a, stack, &mut assert_taint));
							taint.taint_by(assert_taint);
						}
						l_asserts
					});
					Some(Box::new(LObjAsserts {
						shape,
						asserts: l_asserts,
					}))
				};
				let mut l_fields = Vec::with_capacity(fields.len());
				for (f, name) in fields.iter().zip(field_names) {
					let value = stack.in_using_closure(|stack| {
						if let Some(params) = &f.params {
							analyze_function(
								name.function_name(),
								f.name.span,
								params,
								&f.value,
								stack,
								taint,
							)
						} else {
							analyze(&f.value, stack, taint)
						}
					});
					l_fields.push(LFieldMember {
						name,
						plus: f.plus,
						visibility: f.visibility,
						value,
					});
				}
				(l_asserts_opt, l_fields)
			})
		});
	// `this` was allocated as the first local of the object's frame,
	// so its slot is 0 within that frame.
	let this_slot = usage.this_used.then_some(LocalSlot(0));
	LObjMembers {
		frame_shape,
		this: this_slot,
		set_dollar: usage.set_dollar,
		uses_super: usage.uses_super,
		locals: l_binds,
		asserts: l_asserts_opt,
		fields: l_fields,
	}
}

fn analyze_obj_comp(
	comp: &ObjComp,
	stack: &mut AnalysisStack,
	taint: &mut AnalysisResult,
) -> LObjComp {
	let res = analyze_comp_specs(comp.compspecs, stack, taint, |stack, taint| {
		let field_name = match &comp.field.name.value {
			FieldName::Fixed(s) => LFieldName::Fixed(IStr::from(*s)),
			FieldName::Dyn(e) => LFieldName::Dyn(analyze(e, stack, taint)),
		};

		let (usage, frame_shape, body) = stack.in_object_scope(|stack| {
			process_local_frame(comp.locals, stack, taint, |stack, taint| {
				let value = stack.in_using_closure(|stack| {
					if let Some(params) = &comp.field.params {
						analyze_function(
							None,
							comp.field.name.span,
							params,
							&comp.field.value,
							stack,
							taint,
						)
					} else {
						analyze(&comp.field.value, stack, taint)
					}
				});
				LFieldMember {
					name: field_name,
					plus: comp.field.plus,
					visibility: comp.field.visibility,
					value,
				}
			})
		});
		(usage, frame_shape, body)
	});
	let (usage, frame_shape, (locals, field)) = res.inner;
	let this_slot = usage.this_used.then_some(LocalSlot(0));
	LObjComp {
		frame_shape,
		this: this_slot,
		set_dollar: usage.set_dollar,
		uses_super: usage.uses_super,
		locals,
		field,
		compspecs: res.compspecs,
	}
}

fn analyze_arr_comp(
	inner: &Expr,
	specs: &[CompSpec],
	stack: &mut AnalysisStack,
	taint: &mut AnalysisResult,
) -> LExpr {
	let res = analyze_comp_specs(specs, stack, taint, |stack, taint| {
		stack.in_using_closure(|stack| analyze(inner, stack, taint))
	});
	let (value_shape, value) = res.inner;
	LExpr::ArrComp(Box::new(LArrComp {
		value_shape,
		value,
		compspecs: res.compspecs,
	}))
}

#[allow(clippy::too_many_lines)]
fn analyze_comp_specs<R>(
	specs: &[CompSpec],
	stack: &mut AnalysisStack,
	taint: &mut AnalysisResult,
	inside: impl FnOnce(&mut AnalysisStack, &mut AnalysisResult) -> R,
) -> CompSpecResult<R> {
	#[allow(clippy::too_many_lines)]
	fn go<R>(
		idx: usize,
		specs: &[CompSpec],
		outer_depth: u32,
		outer_closure_depth: usize,
		stack: &mut AnalysisStack,
		taint: &mut AnalysisResult,
		inside: impl FnOnce(&mut AnalysisStack, &mut AnalysisResult) -> R,
	) -> (R, Vec<LCompSpec>) {
		if idx >= specs.len() {
			return (inside(stack, taint), Vec::new());
		}
		match &specs[idx] {
			CompSpec::IfSpec(IfSpecData { cond, .. }) => {
				let cond_l = analyze(cond, stack, taint);
				let (r, mut rest) = go(
					idx + 1,
					specs,
					outer_depth,
					outer_closure_depth,
					stack,
					taint,
					inside,
				);
				rest.insert(0, LCompSpec::If(cond_l));
				(r, rest)
			}
			CompSpec::ForSpec(ForSpecData { destruct, over }) => {
				let mut over_taint = AnalysisResult::default();
				let mut over_l = analyze(over, stack, &mut over_taint);
				let loop_invariant = !over_taint.has_local_deps()
					|| over_taint.local_dependent_depth_max < outer_depth;
				taint.taint_by(over_taint);

				if loop_invariant && stack.closure_stack.len() > outer_closure_depth {
					over_l = stack.reanalyze_in_outer_closure(outer_closure_depth, |stack| {
						let mut t = AnalysisResult::default();
						analyze(over, stack, &mut t)
					});
				}

				let mut alloc = FrameAlloc::new(stack);
				let closure = alloc.push_locals_closure();
				let Some(l_destruct) = alloc.alloc_destruct(destruct) else {
					stack.pop_closure(closure);
					return go(
						idx + 1,
						specs,
						outer_depth,
						outer_closure_depth,
						stack,
						taint,
						inside,
					);
				};
				let mut pending = alloc.finish();

				let mut var_analysis = over_taint;
				var_analysis.depend_on_local(pending.stack.depth);
				pending.record_spec_init(&l_destruct, var_analysis);

				let body_frame = pending.finish();
				let (r, mut rest) = go(
					idx + 1,
					specs,
					outer_depth,
					outer_closure_depth,
					body_frame.stack,
					taint,
					inside,
				);
				body_frame.finish();
				let frame_shape = stack.pop_closure(closure);

				rest.insert(
					0,
					LCompSpec::For {
						frame_shape,
						destruct: l_destruct,
						over: over_l,
						loop_invariant,
					},
				);
				(r, rest)
			}
			#[cfg(feature = "exp-object-iteration")]
			CompSpec::ForObjSpec(data) => {
				let mut over_taint = AnalysisResult::default();
				let mut over_l = analyze(&data.over, stack, &mut over_taint);
				let loop_invariant = !over_taint.has_local_deps()
					|| over_taint.local_dependent_depth_max < outer_depth;
				taint.taint_by(over_taint);

				if loop_invariant && stack.closure_stack.len() > outer_closure_depth {
					over_l = stack.reanalyze_in_outer_closure(outer_closure_depth, |stack| {
						let mut t = AnalysisResult::default();
						analyze(&data.over, stack, &mut t)
					});
				}

				let mut alloc = FrameAlloc::new(stack);
				let closure = alloc.push_locals_closure();
				let Some((_, key_slot)) = alloc.define_local(data.key.into(), None) else {
					stack.pop_closure(closure);
					return go(
						idx + 1,
						specs,
						outer_depth,
						outer_closure_depth,
						stack,
						taint,
						inside,
					);
				};
				let Some(l_value) = alloc.alloc_destruct(&data.value) else {
					stack.pop_closure(closure);
					return go(
						idx + 1,
						specs,
						outer_depth,
						outer_closure_depth,
						stack,
						taint,
						inside,
					);
				};
				let mut pending = alloc.finish();

				let mut var_analysis = over_taint;
				var_analysis.depend_on_local(pending.stack.depth);
				pending.record_spec_init(&LDestruct::Full(key_slot), var_analysis);
				pending.record_spec_init(&l_value, var_analysis);

				let body_frame = pending.finish();
				let (r, mut rest) = go(
					idx + 1,
					specs,
					outer_depth,
					outer_closure_depth,
					body_frame.stack,
					taint,
					inside,
				);
				body_frame.finish();
				let frame_shape = stack.pop_closure(closure);

				rest.insert(
					0,
					LCompSpec::ForObj {
						frame_shape,
						key: key_slot,
						visibility: data.visibility,
						value: l_value,
						over: over_l,
						loop_invariant,
					},
				);
				(r, rest)
			}
		}
	}
	let outer_depth = stack.depth;
	let outer_closure_depth = stack.closure_stack.len();
	let (r, compspecs) = go(
		0,
		specs,
		outer_depth,
		outer_closure_depth,
		stack,
		taint,
		inside,
	);
	CompSpecResult {
		inner: r,
		compspecs,
	}
}

struct CompSpecResult<R> {
	inner: R,
	compspecs: Vec<LCompSpec>,
}

pub fn analyze_root(expr: &Expr, source: Source, ctx: Vec<(IStr, LocalId)>) -> AnalysisReport {
	let mut stack = AnalysisStack::new(source);
	for (name, id) in ctx {
		stack.define_external_local(name, id);
	}

	let externals_count: u16 = stack
		.local_defs
		.len()
		.try_into()
		.expect("more than u16::MAX externals");
	let closure = stack.push_root_closure(externals_count);

	let mut taint = AnalysisResult::default();
	let root = analyze(expr, &mut stack, &mut taint);

	let root_shape = stack.pop_closure(closure);
	debug_assert!(
		stack.closure_stack.is_empty(),
		"closure stack imbalance after analyze"
	);

	AnalysisReport {
		code: stack.code.finish(stack.source, root),
		root_shape,
		root_analysis: taint,
		diagnostics_list: stack.diagnostics,
		errored: stack.errored,
	}
}

pub struct AnalysisReport {
	pub code: Code,
	pub root_shape: ClosureShape,
	pub root_analysis: AnalysisResult,
	pub diagnostics_list: Vec<Diagnostic>,
	pub errored: bool,
}

/// Only useful for slot reference analysis
pub trait LVisitor: Sized {
	fn visit_lexpr(&mut self, code: &Code, e: ExprId) {
		visit_lexpr(self, code, e);
	}
	fn visit_lslot(&mut self, _slot: LSlot) {}
	fn visit_closure(&mut self, shape: &ClosureShape) {
		for &s in &*shape.captures {
			self.visit_lslot(s);
		}
	}
}

pub fn visit_lexpr<V: LVisitor>(v: &mut V, code: &Code, e: ExprId) {
	match code.expr(e) {
		LExpr::Slot(s) => v.visit_lslot(*s),
		LExpr::Trivial(_)
		| LExpr::ArrConst(_)
		| LExpr::BadLocal(_)
		| LExpr::Import { .. }
		| LExpr::IdentityFunction
		| LExpr::Super => {}
		LExpr::Arr { shape, items: _ } => v.visit_closure(shape),
		LExpr::ArrComp(c) => {
			v.visit_closure(&c.value_shape);
			for s in &c.compspecs {
				match s {
					// Outer-scope references reach closure over frame_shape
					LCompSpec::If(_e) => {}
					LCompSpec::For { frame_shape, .. } => v.visit_closure(frame_shape),
					#[cfg(feature = "exp-object-iteration")]
					LCompSpec::ForObj { frame_shape, .. } => v.visit_closure(frame_shape),
				}
			}
		}
		LExpr::Obj(b) => visit_l_obj_body(v, b),
		LExpr::ObjExtend(base, b) => {
			v.visit_lexpr(code, *base);
			visit_l_obj_body(v, b);
		}
		LExpr::UnaryOp(_op, e) => v.visit_lexpr(code, *e),
		LExpr::BinaryOp { lhs, rhs, .. } => {
			v.visit_lexpr(code, *lhs);
			v.visit_lexpr(code, *rhs);
		}
		LExpr::AssertExpr { assert, rest } => {
			v.visit_lexpr(code, assert.cond.value);
			if let Some(m) = assert.message {
				v.visit_lexpr(code, m);
			}
			v.visit_lexpr(code, *rest);
		}
		LExpr::Error(_, e) => v.visit_lexpr(code, *e),
		LExpr::LocalExpr(l) => v.visit_closure(&l.frame_shape),
		LExpr::Apply {
			applicable, args, ..
		} => {
			v.visit_lexpr(code, *applicable);
			for u in &args.value.unnamed {
				v.visit_lexpr(code, *u);
			}
			for n in &args.value.values {
				v.visit_lexpr(code, *n);
			}
		}
		LExpr::Index { indexable, parts } => {
			v.visit_lexpr(code, *indexable);
			for p in parts {
				v.visit_lexpr(code, p.value);
			}
		}
		LExpr::Function(f) => v.visit_closure(&f.body_shape),
		LExpr::IfElse {
			cond,
			cond_then,
			cond_else,
		} => {
			v.visit_lexpr(code, *cond);
			v.visit_lexpr(code, *cond_then);
			if let Some(e) = cond_else {
				v.visit_lexpr(code, *e);
			}
		}
		LExpr::Slice(s) => {
			v.visit_lexpr(code, s.value);
			if let Some(e) = s.start {
				v.visit_lexpr(code, e);
			}
			if let Some(e) = s.end {
				v.visit_lexpr(code, e);
			}
			if let Some(e) = s.step {
				v.visit_lexpr(code, e);
			}
		}
	}
}

fn visit_l_obj_body<V: LVisitor>(v: &mut V, b: &LObjBody) {
	match b {
		LObjBody::MemberList(m) => v.visit_closure(&m.frame_shape),
		LObjBody::StaticMembers(m) => v.visit_closure(&m.frame_shape),
		LObjBody::ObjComp(c) => v.visit_closure(&c.frame_shape),
	}
}

#[cfg(test)]
mod tests {
	#[test]
	#[cfg(not(feature = "exp-null-coaelse"))]
	fn snapshots() {
		use std::fs;

		use insta::{assert_snapshot, glob};
		use jrsonnet_ir::Source;

		use super::*;

		fn render_diagnostics(src: &str, diags: &[Diagnostic]) -> String {
			use std::fmt::Write;

			use hi_doc::{Formatting, SnippetBuilder, Text};

			let mut out = String::new();
			let mut unspanned = Vec::new();
			let mut spanned: Vec<&Diagnostic> = Vec::new();
			for d in diags {
				if d.span.is_some() {
					spanned.push(d);
				} else {
					unspanned.push(d);
				}
			}
			if !spanned.is_empty() {
				let mut builder = SnippetBuilder::new(src);
				for d in spanned {
					let span = d.span.as_ref().expect("spanned");
					let ab = match d.level {
						DiagLevel::Error => {
							builder.error(Text::fragment(d.message.clone(), Formatting::default()))
						}
						DiagLevel::Warning => builder
							.warning(Text::fragment(d.message.clone(), Formatting::default())),
					};
					ab.range(span.range()).build();
				}
				out.push_str(&hi_doc::source_to_ansi(&builder.build()));
			}
			for d in unspanned {
				let prefix = match d.level {
					DiagLevel::Error => "error",
					DiagLevel::Warning => "warning",
				};
				writeln!(out, "{prefix}: {}", d.message).expect("fmt");
			}
			out
		}
		fn fmt_depth(d: u32) -> String {
			if d == u32::MAX {
				"none".into()
			} else {
				d.to_string()
			}
		}

		glob!("analysis_tests/*.jsonnet", |path| {
			let code = fs::read_to_string(path).expect("read test file");
			let src = Source::new_virtual("<test>".into(), code.clone().into());
			let arena = bumpalo::Bump::new();
			let expr = crate::parse_jsonnet(&code, &src, &arena).expect("parse");
			let report = analyze_root(&expr, src.clone(), Vec::new());

			let diagnostics = render_diagnostics(src.code(), &report.diagnostics_list);
			// Strip ANSI escapes from diagnostics so snapshots are readable.
			let diagnostics = strip_ansi_escapes::strip_str(&diagnostics);
			let rendered = format!(
				"--- source ---\n{}\n--- root analysis ---\nobject_dependent_depth: {}\nlocal_dependent_depth: {}\nerrored: {}\n--- diagnostics ---\n{}--- lir ---\n{:#?}\n",
				code.trim_end(),
				fmt_depth(report.root_analysis.object_dependent_depth),
				fmt_depth(report.root_analysis.local_dependent_depth),
				report.errored,
				diagnostics,
				report.code.debug_root(),
			);
			assert_snapshot!(rendered);
		});
	}
}
