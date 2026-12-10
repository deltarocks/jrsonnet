use std::{fmt, sync::Once};

use jrsonnet_gc::{GcCell, IStr, Local, Member, RootClone as _, Scope, Trace, scope};
use jrsonnet_ir::ImportKind;
use jrsonnet_types::ValType;

use self::{
	compspec::{evaluate_arr_comp, evaluate_obj_comp},
	destructure::{UnboundLocals, fill_letrec_binds},
	operator::{evaluate_add_op, evaluate_binary_op, evaluate_unary_op},
};
use crate::{
	Context, Error, HeapContext, LocalObj, LocalObjBuilder, LocalVal, MaybeUnbound,
	ObjectAssertion, ObjectCore, Result, ResultExt as _, StaticShapeOopObject, SupThis, Unbound,
	analyze::{
		ClosureShape, LArgsDesc, LAssertStmt, LExpr, LFieldMember, LFieldName, LIndexPart,
		LLocalExpr, LObjAsserts, LObjBody, LObjMembers, LObjStaticMembers, LSlot,
	},
	arr::LocalArr,
	bail,
	error::{ErrorBox, ErrorKind::*, suggest_object_fields},
	function::{
		CallLocation, LocalFunc, evaluate_method,
		prepared::{PreparedCall, PreparedFuncVal},
	},
	in_frame,
	lir::{Code, ExprId, HeapLir, Lir, LirExt as _, project_variant},
	typed::{BoundedUsize, FromUntyped as _},
	val::{HeapVal, StrValue, Thunk, ThunkValue},
	with_state,
};

pub mod compspec;
pub mod destructure;
pub mod operator;

// This is the amount of bytes that need to be left on the stack before increasing the size.
// It must be at least as large as the stack required by any code that does not call
// `ensure_sufficient_stack`.
const RED_ZONE: usize = 100 * 1024;

// Only the first stack that is pushed, grows exponentially (2^n * STACK_PER_RECURSION) from then
// on. This flag has performance relevant characteristics. Don't set it too high.
const STACK_PER_RECURSION: usize = 1024 * 1024;

/// Grows the stack on demand to prevent stack overflow. Call this in strategic locations
/// to "break up" recursive calls. E.g. almost any call to `visit_expr` or equivalent can benefit
/// from this.
///
/// Should not be sprinkled around carelessly, as it causes a little bit of overhead.
#[inline]
pub fn ensure_sufficient_stack<R>(f: impl FnOnce() -> R) -> R {
	if stacker::remaining_stack().is_some_and(|r| r >= RED_ZONE) {
		f()
	} else {
		grow_stack(f)
	}
}

#[cold]
#[inline(never)]
fn grow_stack<R>(f: impl FnOnce() -> R) -> R {
	static CONFIGURE: Once = Once::new();
	CONFIGURE.call_once(|| {
		stacker::set_huge_pages(true);
		stacker::set_cached_stacks(2);
	});
	stacker::grow(STACK_PER_RECURSION, f)
}

pub fn evaluate_trivial<'s>(expr: &LExpr) -> Option<LocalVal<'s>> {
	if let LExpr::Trivial(tv) = expr {
		Some(tv.clone().into())
	} else {
		None
	}
}

pub fn evaluate_field_name<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	field_name: Lir<'s, LFieldName>,
) -> Result<Option<IStr>> {
	Ok(match field_name.get() {
		LFieldName::Fixed(n) => Some(n.clone()),
		LFieldName::Dyn(expr) => in_frame(
			// TODO: Spanned<LFieldName>
			CallLocation::native(),
			|| "evaluating field name".to_string(),
			|| {
				let v = evaluate(s, ctx, field_name.expr(*expr))?;
				Ok(if matches!(v, LocalVal::Null) {
					None
				} else {
					Some(IStr::from_untyped(s, v)?)
				})
			},
		)?,
	})
}

#[derive(Trace)]
#[gc(drop = deferred, leaves(ExprId), rooted_names(HeapVal = LocalVal))]
enum ExprThunkState {
	Waiting {
		ctx: HeapContext,
		code: Member<Code>,
		id: ExprId,
	},
	Pending,
	Computed(HeapVal),
	Errored(Member<ErrorBox>),
}

#[derive(Trace)]
#[gc(drop = deferred, no_root)]
struct ExprThunk {
	state: GcCell<ExprThunkState>,
}

impl fmt::Debug for ExprThunk {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("ExprThunk")
	}
}

impl ThunkValue for ExprThunk {
	fn get<'s>(&self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		if matches!(&*self.state.borrow(), ExprThunkState::Waiting { .. }) {
			self.force(s);
		}
		match &*self.state.borrow() {
			ExprThunkState::Computed(v) => Ok(v.root(s)),
			ExprThunkState::Errored(e) => Err(e.get(s).0.clone()),
			ExprThunkState::Pending => Err(InfiniteRecursionDetected.into()),
			ExprThunkState::Waiting { .. } => unreachable!(),
		}
	}
}

impl ExprThunk {
	fn force(&self, s: &mut Scope<'_>) {
		scope!(let c, s);
		let ExprThunkStateRooted::Waiting { ctx, code, id } =
			self.state.replace(c, ExprThunkStateRooted::Pending)
		else {
			unreachable!();
		};
		let state = match evaluate(c, ctx, Lir::new(code).expr(id)) {
			Ok(v) => ExprThunkStateRooted::Computed(v),
			Err(e) => ExprThunkStateRooted::Errored(c.alloc(ErrorBox(e))),
		};
		self.state.set(state);
	}
}

pub(crate) fn expr_thunk<'s, T: ?Sized>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	at: Lir<'s, T>,
	id: ExprId,
) -> Thunk<'s> {
	Thunk::lazy(
		s,
		ExprThunkRooted {
			state: ExprThunkStateRooted::Waiting {
				ctx,
				code: at.owner(),
				id,
			},
		},
	)
}

pub fn evaluate_thunk<'s, T: ?Sized>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	at: Lir<'s, T>,
	id: ExprId,
	tailstrict: bool,
) -> Result<Thunk<'s>> {
	let expr = at.expr(id);
	match expr.get() {
		LExpr::Slot(LSlot::Local(i)) => return Ok(ctx.local(s, *i)),
		LExpr::Slot(LSlot::Capture(i)) => return Ok(ctx.capture(s, *i)),
		e => {
			if let Some(v) = evaluate_trivial(e) {
				return Ok(Thunk::evaluated(v));
			}
		}
	}
	Ok(if tailstrict {
		Thunk::evaluated(evaluate(s, ctx, expr)?)
	} else {
		expr_thunk(s, ctx, at, id)
	})
}

mod names {
	use crate::names;

	names! {
		anonymous: "anonymous",
	}
}

#[allow(clippy::too_many_lines)]
pub fn evaluate<'s>(
	s: &mut Scope<'s>,
	mut ctx: Context<'s>,
	mut expr: Lir<'s>,
) -> Result<LocalVal<'s>> {
	loop {
		return Ok(match expr.get() {
			LExpr::Trivial(tv) => tv.clone().into(),
			LExpr::Slot(slot) => ctx.slot_value(s, *slot)?,
			LExpr::BadLocal(name) => panic!("unresolvable reference: {name}"),
			LExpr::ArrConst(..) => evaluate_arr_const(s, expr),
			LExpr::Arr { .. } => evaluate_arr(s, ctx, expr),
			LExpr::UnaryOp(op, value) => {
				let value = evaluate(s, ctx, expr.expr(*value))?;
				evaluate_unary_op(*op, &value)?
			}
			LExpr::BinaryOp { lhs, op, rhs } => {
				evaluate_binary_op(s, ctx, expr.expr(*lhs), *op, expr.expr(*rhs))?
			}
			LExpr::LocalExpr(l) => {
				ctx = enter_local(s, ctx, project_variant!(expr, LExpr::LocalExpr(l) => &**l));
				expr = expr.expr(l.body);
				continue;
			}
			LExpr::IfElse {
				cond,
				cond_then,
				cond_else,
			} => {
				let cond_val = evaluate(s, ctx, expr.expr(*cond))?;
				let LocalVal::Bool(b) = cond_val else {
					bail!(TypeMismatch(
						"if condition",
						vec![ValType::Bool],
						cond_val.value_type()
					))
				};
				if b {
					expr = expr.expr(*cond_then);
					continue;
				} else if let Some(e) = cond_else {
					expr = expr.expr(*e);
					continue;
				}
				LocalVal::Null
			}
			LExpr::Error(..) => evaluate_error(s, ctx, expr)?,
			LExpr::AssertExpr { rest, .. } => {
				evaluate_assert(
					s,
					ctx,
					project_variant!(expr, LExpr::AssertExpr { assert, .. } => assert),
				)?;
				expr = expr.expr(*rest);
				continue;
			}

			LExpr::Function(func) => evaluate_method(
				s,
				ctx,
				func.name.clone().unwrap_or_else(names::anonymous),
				project_variant!(expr, LExpr::Function(func) => &**func),
			),
			LExpr::IdentityFunction => LocalVal::Func(LocalFunc::identity()),
			LExpr::Apply {
				applicable,
				args,
				tailstrict,
			} => evaluate_apply(
				s,
				ctx,
				expr.expr(*applicable),
				project_variant!(expr, LExpr::Apply { args, .. } => &args.value),
				CallLocation::new(&args.span),
				*tailstrict,
			)?,
			LExpr::Index { indexable, .. } => evaluate_index(
				s,
				ctx,
				expr.expr(*indexable),
				project_variant!(expr, LExpr::Index { parts, .. } => parts.as_slice()),
			)?,
			LExpr::Obj(_) => evaluate_obj_body(
				s,
				None,
				ctx,
				project_variant!(expr, LExpr::Obj(body) => body),
			)?,
			LExpr::ObjExtend(lhs, _) => {
				let lhs_val = evaluate(s, ctx, expr.expr(*lhs))?;
				let body = project_variant!(expr, LExpr::ObjExtend(_, body) => body);
				let LocalVal::Obj(lhs_obj) = lhs_val else {
					let rhs = evaluate_obj_body(s, None, ctx, body)?;
					return evaluate_add_op(s, &lhs_val, &rhs);
				};
				evaluate_obj_body(s, Some(lhs_obj), ctx, body)?
			}
			LExpr::ArrComp(_) => evaluate_arr_comp(
				s,
				ctx,
				project_variant!(expr, LExpr::ArrComp(comp) => &**comp),
			)?,
			LExpr::Slice(..) => evaluate_slice(s, ctx, expr)?,
			LExpr::Super => LocalVal::Obj(
				ctx.try_sup_this(s)?
					.standalone_super(s)
					.ok_or(NoSuperFound)?,
			),
			LExpr::Import { .. } => evaluate_import(s, expr)?,
		});
	}
}

#[inline(never)]
fn enter_local<'s>(s: &mut Scope<'s>, ctx: Context<'s>, l: Lir<'s, LLocalExpr>) -> Context<'s> {
	ctx.enter_frame(s, &l.frame_shape, |s, fill, ctx| {
		fill_letrec_binds(s, fill, ctx, l.project(|l| l.binds.as_slice()));
	})
}

#[inline(never)]
fn evaluate_arr_const<'s>(s: &mut Scope<'s>, expr: Lir<'s>) -> LocalVal<'s> {
	LocalVal::Arr(LocalArr::new(
		s,
		project_variant!(expr, LExpr::ArrConst(items) => items.as_slice()),
	))
}

#[inline(never)]
fn evaluate_arr<'s>(s: &mut Scope<'s>, ctx: Context<'s>, expr: Lir<'s>) -> LocalVal<'s> {
	let LExpr::Arr { shape, items } = expr.get() else {
		unreachable!()
	};
	let inner = ctx.enter_using(s, shape);
	'eager: {
		let mut out: Vec<LocalVal<'s>> = Vec::with_capacity(items.len());
		for item in items {
			let Ok(r) = evaluate(s, inner, expr.expr(*item)) else {
				break 'eager;
			};
			out.push(r);
		}
		return LocalVal::Arr(LocalArr::eager(s, out));
	}
	LocalVal::Arr(LocalArr::expr(
		s,
		inner,
		project_variant!(expr, LExpr::Arr { items, .. } => &**items),
	))
}

#[inline(never)]
fn evaluate_error<'s>(s: &mut Scope<'s>, ctx: Context<'s>, expr: Lir<'s>) -> Result<LocalVal<'s>> {
	let LExpr::Error(span, e) = expr.get() else {
		unreachable!()
	};
	in_frame(
		CallLocation::new(span),
		|| "error statement".to_owned(),
		|| bail!(RuntimeError(evaluate(s, ctx, expr.expr(*e))?.to_string(s)?,)),
	)
}

#[inline(never)]
fn evaluate_slice<'s>(s: &mut Scope<'s>, ctx: Context<'s>, expr: Lir<'s>) -> Result<LocalVal<'s>> {
	let LExpr::Slice(slice) = expr.get() else {
		unreachable!()
	};
	let val = evaluate(s, ctx, expr.expr(slice.value))?;
	let indexable = val.into_indexable()?;
	let start = slice
		.start
		.map(|e| evaluate(s, ctx, expr.expr(e)))
		.transpose()?
		.map(|v| -> Result<i32> { i32::from_untyped(s, v).description("slice start value") })
		.transpose()?;
	let end = slice
		.end
		.map(|e| evaluate(s, ctx, expr.expr(e)))
		.transpose()?
		.map(|v| -> Result<i32> { i32::from_untyped(s, v).description("slice end value") })
		.transpose()?;
	let step = slice
		.step
		.map(|e| evaluate(s, ctx, expr.expr(e)))
		.transpose()?
		.map(|v| -> Result<BoundedUsize<1, { i32::MAX as usize }>> {
			BoundedUsize::from_untyped(s, v).description("slice step value")
		})
		.transpose()?;
	Ok(LocalVal::from(indexable.slice32(s, start, end, step)?))
}

#[inline(never)]
fn evaluate_import<'s>(s: &mut Scope<'s>, expr: Lir<'s>) -> Result<LocalVal<'s>> {
	let LExpr::Import { kind, path, .. } = expr.get() else {
		unreachable!()
	};
	with_state(|state| {
		let resolved = state.resolve_from(expr.source().source_path(), &path.clone())?;
		Ok::<_, Error>(match kind.value {
			ImportKind::Normal => in_frame(
				CallLocation::new(&kind.span),
				|| "import".to_string(),
				|| state.import_resolved_in(s, resolved),
			)?,
			ImportKind::Str => LocalVal::string(state.import_resolved_str(resolved)?),
			ImportKind::Bin => {
				LocalVal::Arr(LocalArr::new(s, state.import_resolved_bin(resolved)?))
			}
		})
	})
}

fn evaluate_apply<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	applicable: Lir<'s>,
	args: Lir<'s, LArgsDesc>,
	loc: CallLocation<'_>,
	tailstrict: bool,
) -> Result<LocalVal<'s>> {
	let func_val = evaluate(s, ctx, applicable)?;
	let LocalVal::Func(func) = func_val else {
		bail!(OnlyFunctionsCanBeCalledGot(func_val.value_type()))
	};

	if func.is_identity() && args.names.is_empty() && args.unnamed.len() == 1 {
		return evaluate_thunk(s, ctx, args, args.unnamed[0], tailstrict)?.evaluate(s);
	}

	if args.names.is_empty() && args.unnamed.len() == 1 && func.params().len() == 1 {
		let arg = evaluate_thunk(s, ctx, args, args.unnamed[0], tailstrict)?;
		return evaluate_call(s, func, loc, std::slice::from_ref(&arg));
	}

	evaluate_apply_args(s, ctx, func, args, loc, tailstrict)
}

#[inline(never)]
fn evaluate_apply_args<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	func: LocalFunc<'s>,
	args: Lir<'s, LArgsDesc>,
	loc: CallLocation<'_>,
	tailstrict: bool,
) -> Result<LocalVal<'s>> {
	let unnamed = args
		.unnamed
		.iter()
		.map(|e| evaluate_thunk(s, ctx, args, *e, tailstrict))
		.collect::<Result<Vec<_>>>()?;

	// Fast path: positional-only multi-arg call fully covering the
	// params, no defaults.
	if args.names.is_empty() && unnamed.len() == func.params().len() {
		return evaluate_call(s, func, loc, &unnamed);
	}

	let named = args
		.values
		.iter()
		.map(|e| evaluate_thunk(s, ctx, args, *e, tailstrict))
		.collect::<Result<Vec<_>>>()?;
	let prepare = PreparedFuncVal::new(func, unnamed.len(), &args.names)
		.with_description_src(loc, || format!("function <{}> preparation", func.name()))?;
	in_frame(
		loc,
		|| format!("function <{}> call", func.name()),
		|| prepare.call(s, CallLocation::native(), &unnamed, &named),
	)
}

#[inline(never)]
fn evaluate_call<'s>(
	s: &mut Scope<'s>,
	func: LocalFunc<'s>,
	loc: CallLocation<'_>,
	unnamed: &[Thunk<'s>],
) -> Result<LocalVal<'s>> {
	in_frame(
		loc,
		|| format!("function <{}> call", func.name()),
		|| {
			func.evaluate_prepared(
				s,
				PreparedCall::EMPTY,
				CallLocation::native(),
				unnamed,
				&[],
				false,
			)
		},
	)
}

#[allow(clippy::too_many_lines)]
fn evaluate_index<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	indexable: Lir<'s>,
	parts: Lir<'s, [LIndexPart]>,
) -> Result<LocalVal<'s>> {
	let mut iter = parts.iter();
	let mut indexable = if matches!(indexable.get(), LExpr::Super) {
		let part = iter.next().expect("at least part should exist");
		match evaluate_super_index(s, ctx, part)? {
			Some(v) => v,
			None => return Ok(LocalVal::Null),
		}
	} else {
		evaluate(s, ctx, indexable)?
	};

	for part in iter {
		let loc = CallLocation::new(&part.span);
		let value = indexable;
		let key_val = evaluate(s, ctx, parts.expr(part.value))?;
		indexable = match (&value, &key_val) {
			(LocalVal::Obj(obj), LocalVal::Str(key)) => {
				let key = key.lookup().unwrap_or_else(|| key.clone().into_flat());
				match obj
					.get(s, key.clone())
					.with_description_src(loc, || format!("field <{key}> access"))?
				{
					Some(v) => v,
					#[cfg(feature = "exp-null-coaelse")]
					None if part.null_coaelse => return Ok(LocalVal::Null),
					None => return no_such_field(s, *obj, key, loc),
				}
			}
			(LocalVal::Arr(arr), LocalVal::Num(idx)) => {
				let n = idx.get();
				if n.fract() > f64::EPSILON {
					bail!(FractionalIndex)
				}
				let len = arr.len32();
				if n < 0.0 || n > f64::from(len) {
					bail!(ArrayBoundsError(n, len));
				}
				#[expect(
					clippy::cast_possible_truncation,
					clippy::cast_sign_loss,
					reason = "n is checked range"
				)]
				let i = n as u32;
				arr.get32(s, i)
					.with_description_src(loc, || format!("element <{i}> access"))?
					.ok_or_else(|| ArrayBoundsError(n, len))?
			}
			(LocalVal::Str(str), LocalVal::Num(idx)) => index_str(str, idx.get())?,
			#[cfg(feature = "exp-null-coaelse")]
			(LocalVal::Null, _) if part.null_coaelse => return Ok(LocalVal::Null),
			_ => bail!(ValueIndexMustBeTypeGot(
				value.value_type(),
				ValType::Str,
				key_val.value_type()
			)),
		};
	}
	Ok(indexable)
}

#[inline(never)]
fn evaluate_super_index<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	part: Lir<'s, LIndexPart>,
) -> Result<Option<LocalVal<'s>>> {
	// sup_this existence check might also be skipped here for null-coalesce...
	// But I believe this might cause errors.
	let sup_this = ctx.try_sup_this(s)?;

	if !sup_this.has_super() {
		#[cfg(feature = "exp-null-coaelse")]
		if part.null_coaelse {
			return Ok(None);
		}
		bail!(NoSuperFound);
	}
	let name = evaluate(s, ctx, part.expr(part.value))?;

	let LocalVal::Str(name) = name else {
		bail!(ValueIndexMustBeTypeGot(
			ValType::Obj,
			ValType::Str,
			name.value_type(),
		))
	};

	let name = name.into_flat();
	match sup_this
		.get_super(s, name.clone())
		.with_description_src(CallLocation::new(&part.get().span), || {
			format!("super field <{name}> access")
		})? {
		Some(v) => Ok(Some(v)),
		#[cfg(feature = "exp-null-coaelse")]
		None if part.null_coaelse => Ok(None),
		None => {
			let sup = sup_this.standalone_super(s).expect("super exists");
			let suggestions = suggest_object_fields(s, sup, name.clone());
			bail!(NoSuchField(name, suggestions))
		}
	}
}

#[cold]
#[inline(never)]
fn no_such_field<'s>(
	s: &Scope<'s>,
	obj: LocalObj<'s>,
	key: IStr,
	loc: CallLocation<'_>,
) -> Result<LocalVal<'s>> {
	Err(Error::from(NoSuchField(
		key.clone(),
		suggest_object_fields(s, obj, key.clone()),
	)))
	.with_description_src(loc, || format!("field <{key}> access"))
}

#[inline(never)]
fn index_str<'s>(str: &StrValue<'s>, n: f64) -> Result<LocalVal<'s>> {
	if n.fract() > f64::EPSILON {
		bail!(FractionalIndex)
	}
	#[expect(
		clippy::cast_possible_truncation,
		clippy::cast_sign_loss,
		reason = "n is checked positive, overflow will truncate as expected"
	)]
	let i = n as usize;
	let flat = str.cow_str();
	#[allow(clippy::cast_possible_truncation, reason = "string is max 4g")]
	if n >= 0.0
		&& n <= f64::from(u32::MAX)
		&& let Some(char) = flat.chars().nth(i)
	{
		Ok(LocalVal::string(char))
	} else {
		let len = flat.chars().count();
		bail!(StringBoundsError(n, len as u32))
	}
}

#[inline(never)]
fn evaluate_obj_body<'s>(
	s: &mut Scope<'s>,
	super_obj: Option<LocalObj<'s>>,
	ctx: Context<'s>,
	body: Lir<'s, LObjBody>,
) -> Result<LocalVal<'s>> {
	match body.get() {
		LObjBody::MemberList(_) => evaluate_obj_members(
			s,
			super_obj,
			ctx,
			project_variant!(body, LObjBody::MemberList(members) => &**members),
		),
		LObjBody::StaticMembers(_) => Ok(evaluate_static_obj_members(
			s,
			super_obj,
			ctx,
			project_variant!(body, LObjBody::StaticMembers(members) => &**members),
		)),
		LObjBody::ObjComp(_) => evaluate_obj_comp(
			s,
			super_obj,
			ctx,
			project_variant!(body, LObjBody::ObjComp(comp) => &**comp),
		),
	}
}

#[derive(Trace, Debug)]
struct UnboundValue {
	uctx: Member<UnboundLocals>,
	value: HeapLir<(ClosureShape, ExprId)>,
}
impl Unbound for UnboundValue {
	fn bind<'s>(&self, s: &mut Scope<'s>, sup_this: SupThis<'s>) -> Result<LocalVal<'s>> {
		let value = self.value.root(s);
		let a_ctx = self.uctx.root(s).bind(s, sup_this)?;
		let b_ctx = a_ctx.enter_using(s, &value.0);
		evaluate(s, b_ctx, value.expr(value.1))
	}
}

pub fn evaluate_field_member_unbound<'s>(
	s: &mut Scope<'s>,
	builder: &mut LocalObjBuilder<'s>,
	ctx: Context<'s>,
	uctx: Local<'s, UnboundLocals>,
	field: Lir<'s, LFieldMember>,
) -> Result<()> {
	let LFieldMember {
		plus, visibility, ..
	} = field.get();
	let Some(name) = evaluate_field_name(s, ctx, field.project(|f| &f.name))? else {
		return Ok(());
	};

	builder
		.field(name)
		.with_add(*plus)
		.with_visibility(*visibility)
		.binding(MaybeUnbound::unbound(
			s,
			UnboundValueRooted {
				uctx,
				value: field.project(|f| &f.value),
			},
		))
}
pub fn evaluate_field_member_static<'s>(
	s: &mut Scope<'s>,
	builder: &mut LocalObjBuilder<'s>,
	field_ctx: Context<'s>,
	value_ctx: Context<'s>,
	field: Lir<'s, LFieldMember>,
) -> Result<()> {
	let LFieldMember {
		plus,
		visibility,
		value,
		..
	} = field.get();
	let Some(name) = evaluate_field_name(s, field_ctx, field.project(|f| &f.name))? else {
		return Ok(());
	};

	let env = value_ctx.enter_using(s, &value.0);
	builder
		.field(name)
		.with_add(*plus)
		.with_visibility(*visibility)
		.try_thunk(expr_thunk(s, env, field, value.1))?;
	Ok(())
}

fn evaluate_static_obj_members<'s>(
	s: &mut Scope<'s>,
	super_obj: Option<LocalObj<'s>>,
	ctx: Context<'s>,
	members: Lir<'s, LObjStaticMembers>,
) -> LocalVal<'s> {
	if members.bindings.is_empty() && members.asserts.is_none() {
		return LocalVal::Obj(super_obj.unwrap_or_else(|| LocalObj::empty(s)));
	}
	let needs_unbound = members.this.is_some() || members.uses_super;

	let mut bindings: Vec<MaybeUnbound<'s>> = Vec::with_capacity(members.bindings.len());

	let assertion = if needs_unbound {
		let uctx = UnboundLocals::alloc(
			s,
			ctx,
			&members.frame_shape,
			members.this,
			members.project(|m| m.locals.as_slice()),
			true,
		);
		for binding in members.project(|m| m.bindings.as_slice()).iter() {
			if let Some(v) = evaluate_trivial(members.code().expr(binding.1)) {
				bindings.push(MaybeUnbound::value(v));
				continue;
			}
			bindings.push(MaybeUnbound::unbound(
				s,
				UnboundValueRooted {
					uctx,
					value: binding,
				},
			));
		}
		members
			.try_project(|m| m.asserts.as_deref())
			.map(|asserts| {
				s.alloc_dyn::<dyn ObjectAssertion, _>(ObjectAssertUnboundRooted { uctx, asserts })
			})
	} else {
		let a_ctx = ctx.enter_frame(s, &members.frame_shape, |s, fill, ctx| {
			fill_letrec_binds(s, fill, ctx, members.project(|m| m.locals.as_slice()));
		});
		for binding in &members.get().bindings {
			let value = members.expr(binding.1);
			if let Some(v) = evaluate_trivial(value.get()) {
				bindings.push(MaybeUnbound::value(v));
				continue;
			}
			let env = a_ctx.enter_using(s, &binding.0);
			bindings.push(MaybeUnbound::Bound(expr_thunk(s, env, members, binding.1)));
		}
		members
			.try_project(|m| m.asserts.as_deref())
			.map(|a| evaluate_object_assertions_static(s, a_ctx, a))
	};

	let mut builder = LocalObjBuilder::with_capacity(0);
	if let Some(sup) = super_obj {
		builder.with_super(sup);
	}
	let core = s.alloc_dyn::<dyn ObjectCore, _>(StaticShapeOopObject::rooted(
		members.project(|m| &m.shape),
		bindings,
		assertion,
	));
	builder.extend_with_core(s, core);
	LocalVal::Obj(builder.build(s))
}

fn evaluate_obj_members<'s>(
	s: &mut Scope<'s>,
	super_obj: Option<LocalObj<'s>>,
	ctx: Context<'s>,
	members: Lir<'s, LObjMembers>,
) -> Result<LocalVal<'s>> {
	let mut builder = LocalObjBuilder::with_capacity(members.fields.len());
	if let Some(sup) = super_obj {
		builder.with_super(sup);
	}

	let needs_unbound = members.this.is_some() || members.uses_super;

	if needs_unbound {
		let uctx = UnboundLocals::alloc(
			s,
			ctx,
			&members.frame_shape,
			members.this,
			members.project(|m| m.locals.as_slice()),
			true,
		);
		for field in members.project(|m| m.fields.as_slice()).iter() {
			evaluate_field_member_unbound(s, &mut builder, ctx, uctx, field)?;
		}
		if let Some(asserts) = members.try_project(|m| m.asserts.as_deref()) {
			builder.assert_with(s, ObjectAssertUnboundRooted { uctx, asserts });
		}
	} else {
		let a_ctx = ctx.enter_frame(s, &members.frame_shape, |s, fill, ctx| {
			fill_letrec_binds(s, fill, ctx, members.project(|m| m.locals.as_slice()));
		});
		for field in members.project(|m| m.fields.as_slice()).iter() {
			evaluate_field_member_static(s, &mut builder, ctx, a_ctx, field)?;
		}
		if let Some(asserts) = members.try_project(|m| m.asserts.as_deref()) {
			let assertion = evaluate_object_assertions_static(s, a_ctx, asserts);
			builder.assert(assertion);
		}
	}

	Ok(LocalVal::Obj(builder.build(s)))
}

pub fn evaluate_assert<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	assertion: Lir<'s, LAssertStmt>,
) -> Result<()> {
	let LAssertStmt { cond, message } = assertion.get();
	let assertion_result = in_frame(
		CallLocation::new(&cond.span),
		|| "assertion condition".to_owned(),
		|| {
			let v = evaluate(s, ctx, assertion.expr(cond.value))?;
			bool::from_untyped(s, v)
		},
	)?;
	if !assertion_result {
		in_frame(
			CallLocation::new(&cond.span),
			|| "assertion failure".to_owned(),
			|| {
				if let Some(msg) = message {
					bail!(AssertionFailed(
						evaluate(s, ctx, assertion.expr(*msg))?.to_string(s)?
					));
				}
				bail!(AssertionFailed(LocalVal::Null.to_string(s)?));
			},
		)?;
	}
	Ok(())
}

fn evaluate_asserts<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	asserts: Lir<'s, LObjAsserts>,
) -> Result<()> {
	for assert in asserts.project(|a| a.asserts.as_slice()).iter() {
		evaluate_assert(s, ctx, assert)?;
	}
	Ok(())
}

#[derive(Trace, Debug)]
struct ObjectAssertUnbound {
	uctx: Member<UnboundLocals>,
	asserts: HeapLir<LObjAsserts>,
}
impl ObjectAssertion for ObjectAssertUnbound {
	fn run<'s>(&self, s: &mut Scope<'s>, sup_this: SupThis<'s>) -> Result<()> {
		let asserts = self.asserts.root(s);
		let a_ctx = self.uctx.root(s).bind(s, sup_this)?;
		let assert_env = a_ctx.enter_using(s, &asserts.shape);
		evaluate_asserts(s, assert_env, asserts)
	}
}

#[derive(Trace)]
struct ObjectAssertStatic {
	assert_env: HeapContext,
	asserts: HeapLir<LObjAsserts>,
}
impl fmt::Debug for ObjectAssertStatic {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ObjectAssertStatic")
			.field("asserts", &self.asserts)
			.finish_non_exhaustive()
	}
}
impl ObjectAssertion for ObjectAssertStatic {
	fn run<'s>(&self, s: &mut Scope<'s>, _sup_this: SupThis<'s>) -> Result<()> {
		let assert_env = self.assert_env.root(s);
		let asserts = self.asserts.root(s);
		evaluate_asserts(s, assert_env, asserts)
	}
}

fn evaluate_object_assertions_static<'s>(
	s: &mut Scope<'s>,
	a_ctx: Context<'s>,
	asserts: Lir<'s, LObjAsserts>,
) -> Local<'s, dyn ObjectAssertion> {
	let assert_env = a_ctx.enter_using(s, &asserts.shape);
	s.alloc_dyn::<dyn ObjectAssertion, _>(ObjectAssertStaticRooted {
		assert_env,
		asserts,
	})
}
