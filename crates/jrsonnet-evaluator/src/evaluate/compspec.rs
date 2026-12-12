#[cfg(feature = "exp-object-iteration")]
use jrsonnet_gc::IStr;
use jrsonnet_gc::{GcCellVec, Local, Scope, scope};
use jrsonnet_types::ValType;

use super::{
	destructure::{UnboundLocals, destruct, fill_letrec_binds},
	evaluate_field_member_static, evaluate_field_member_unbound,
};
use crate::{
	Context, LocalObj, LocalObjBuilder, LocalVal, Result, Thunk,
	analyze::{
		ClosureShape, LArrComp, LBind, LCompSpec, LDestruct, LExpr, LFieldMember, LObjComp, LSlot,
		LocalSlot,
	},
	arr::LocalArr,
	bail,
	error::ErrorKind::*,
	evaluate::{evaluate, evaluate_trivial, expr_thunk},
	lir::{Lir, LirExt as _, project_variant},
	val::HeapVal,
};

#[derive(Clone, Copy)]
enum CachedOver<'s> {
	Arr(LocalArr<'s>),
	#[cfg(feature = "exp-object-iteration")]
	Obj(LocalObj<'s>),
}

trait CompCollector<'s> {
	fn reserve(&mut self, _guaranteed: usize) {}
	fn collect(&mut self, s: &mut Scope<'s>, ctx: Context<'s>) -> Result<()>;
}

struct LazyArrCollector<'a, 's> {
	out: &'a mut Vec<Thunk<'s>>,
	value_shape: &'a ClosureShape,
	comp: Lir<'s, LArrComp>,
}
impl<'s> CompCollector<'s> for LazyArrCollector<'_, 's> {
	fn reserve(&mut self, size_hint: usize) {
		self.out.reserve(size_hint);
	}
	fn collect(&mut self, s: &mut Scope<'s>, ctx: Context<'s>) -> Result<()> {
		let value = self.comp.code().expr(self.comp.value);
		if let Some(v) = evaluate_trivial(value) {
			self.out.push(Thunk::evaluated(v));
			return Ok(());
		}
		if let LExpr::Slot(slot) = value {
			self.out.push(ctx.slot(s, *slot));
			return Ok(());
		}
		let env = ctx.enter_using(s, self.value_shape);
		self.out
			.push(expr_thunk(s, env, self.comp, self.comp.value));
		Ok(())
	}
}

struct ObjCompCollectorStatic<'a, 's> {
	builder: &'a mut LocalObjBuilder<'s>,
	frame_shape: &'a ClosureShape,
	locals: Lir<'s, [LBind]>,
	field: Lir<'s, LFieldMember>,
}
impl<'s> CompCollector<'s> for ObjCompCollectorStatic<'_, 's> {
	fn reserve(&mut self, guaranteed: usize) {
		self.builder.reserve_fields(guaranteed);
	}
	fn collect(&mut self, s: &mut Scope<'s>, inner_ctx: Context<'s>) -> Result<()> {
		// Build the object's A-frame fresh per iteration: captures from
		// the comp's iter ctx, locals = `this` (slot 0, unfilled in the
		// static path) + member-locals via letrec.
		let locals = self.locals;
		let value_ctx = inner_ctx.enter_frame(s, self.frame_shape, |s, fill, ctx| {
			fill_letrec_binds(s, fill, ctx, locals);
		});
		evaluate_field_member_static(s, self.builder, inner_ctx, value_ctx, self.field)
	}
}

struct ObjCompCollectorUnbound<'a, 's> {
	builder: &'a mut LocalObjBuilder<'s>,
	frame_shape: &'a ClosureShape,
	locals: Lir<'s, [LBind]>,
	this_slot: Option<LocalSlot>,
	field: Lir<'s, LFieldMember>,
}
impl<'s> CompCollector<'s> for ObjCompCollectorUnbound<'_, 's> {
	fn reserve(&mut self, guaranteed: usize) {
		self.builder.reserve_fields(guaranteed);
	}
	fn collect(&mut self, s: &mut Scope<'s>, inner_ctx: Context<'s>) -> Result<()> {
		let uctx = UnboundLocals::alloc(
			s,
			inner_ctx,
			self.frame_shape,
			self.this_slot,
			self.locals,
			false,
		);
		evaluate_field_member_unbound(s, self.builder, inner_ctx, uctx, self.field)
	}
}

pub fn evaluate_obj_comp<'s>(
	s: &mut Scope<'s>,
	super_obj: Option<LocalObj<'s>>,
	ctx: Context<'s>,
	comp: Lir<'s, LObjComp>,
) -> Result<LocalVal<'s>> {
	let mut builder = LocalObjBuilder::new();
	if let Some(super_obj) = super_obj {
		builder.with_super(super_obj);
	}

	let specs = comp.project(|c| c.compspecs.as_slice());
	let cached_overs = cache_overs(s, ctx, specs)?;
	if comp.this.is_some() || comp.uses_super {
		evaluate_compspecs(
			s,
			ctx,
			specs,
			&cached_overs,
			0,
			0,
			&mut ObjCompCollectorUnbound {
				builder: &mut builder,
				frame_shape: &comp.get().frame_shape,
				locals: comp.project(|c| c.locals.as_slice()),
				this_slot: comp.this,
				field: comp.project(|c| &c.field),
			},
		)?;
	} else {
		evaluate_compspecs(
			s,
			ctx,
			specs,
			&cached_overs,
			0,
			0,
			&mut ObjCompCollectorStatic {
				builder: &mut builder,
				frame_shape: &comp.get().frame_shape,
				locals: comp.project(|c| c.locals.as_slice()),
				field: comp.project(|c| &c.field),
			},
		)?;
	}

	Ok(LocalVal::Obj(builder.build(s)))
}

#[inline(never)]
pub fn evaluate_arr_comp<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	comp: Lir<'s, LArrComp>,
) -> Result<LocalVal<'s>> {
	let specs = comp.project(|c| c.compspecs.as_slice());
	let cached_overs = cache_overs(s, ctx, specs)?;

	// Eager fast-path: when the comp has only `if` and `for { destruct: Full(_) }`
	// specs, allocate one iter frame per for-spec and re-set the slot
	// per iteration as long as the frame's refcount stays at 1.
	'eager: {
		if !comp.compspecs.iter().all(|c| {
			matches!(
				c,
				LCompSpec::If(_)
					| LCompSpec::For {
						destruct: LDestruct::Full(_),
						..
					}
			)
		}) {
			break 'eager;
		}
		let out = s.alloc_as::<GcCellVec<HeapVal>>(Vec::new());
		if evaluate_compspecs_eager(
			s,
			ctx,
			specs,
			&cached_overs,
			0,
			0,
			out,
			(&comp.get().value_shape, comp.expr(comp.value)),
			None,
		)
		.is_err()
		{
			break 'eager;
		}
		return Ok(LocalVal::Arr(LocalArr::eager_from_cell_vec(s, out)));
	}

	let mut items: Vec<Thunk<'s>> = Vec::new();
	evaluate_compspecs(
		s,
		ctx,
		specs,
		&cached_overs,
		0,
		0,
		&mut LazyArrCollector {
			out: &mut items,
			value_shape: &comp.get().value_shape,
			comp,
		},
	)?;
	Ok(LocalVal::Arr(LocalArr::lazy(s, items)))
}

fn cache_overs<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	specs: Lir<'s, [LCompSpec]>,
) -> Result<Vec<Option<CachedOver<'s>>>> {
	specs
		.get()
		.iter()
		.map(|spec| {
			Ok(match spec {
				LCompSpec::For {
					over,
					loop_invariant: true,
					..
				} => {
					let val = evaluate(s, ctx, specs.expr(*over))?;
					let LocalVal::Arr(arr) = val else {
						bail!(InComprehensionCanOnlyIterateOverArray)
					};
					Some(CachedOver::Arr(arr))
				}
				#[cfg(feature = "exp-object-iteration")]
				LCompSpec::ForObj {
					over,
					loop_invariant: true,
					..
				} => {
					let val = evaluate(s, ctx, specs.expr(*over))?;
					let LocalVal::Obj(obj) = val else {
						bail!(TypeMismatch(
							"object iteration over",
							vec![jrsonnet_types::ValType::Obj],
							val.value_type(),
						))
					};
					Some(CachedOver::Obj(obj))
				}
				_ => None,
			})
		})
		.collect::<Result<_>>()
}

fn comp_array<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	cached: Option<CachedOver<'s>>,
	over: Lir<'s>,
) -> Result<LocalArr<'s>> {
	if let Some(CachedOver::Arr(cached)) = cached {
		return Ok(cached);
	}
	let arr_val = evaluate(s, ctx, over)?;
	let LocalVal::Arr(arr) = arr_val else {
		bail!(InComprehensionCanOnlyIterateOverArray)
	};
	Ok(arr)
}

fn comp_condition<'s>(s: &mut Scope<'s>, ctx: Context<'s>, cond: Lir<'s>) -> Result<bool> {
	let val = evaluate(s, ctx, cond)?;
	let LocalVal::Bool(b) = val else {
		bail!(TypeMismatch(
			"if spec condition",
			vec![ValType::Bool],
			val.value_type()
		))
	};
	Ok(b)
}

#[allow(clippy::too_many_arguments)]
fn evaluate_compspecs_eager<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	specs: Lir<'s, [LCompSpec]>,
	cached_overs: &[Option<CachedOver<'s>>],
	idx: usize,
	guaranteed_reserve: usize,
	out: Local<'s, GcCellVec<HeapVal>>,
	value: (&ClosureShape, Lir<'s>),
	env: Option<Context<'s>>,
) -> Result<()> {
	if idx >= specs.len() {
		out.reserve(guaranteed_reserve);
		let (value_shape, value) = value;
		let v = if let Some(v) = evaluate_trivial(value.get()) {
			v
		} else if let LExpr::Slot(slot) = value.get() {
			ctx.slot_value(s, *slot)?
		} else {
			let env = env.unwrap_or_else(|| ctx.enter_using(s, value_shape));
			evaluate(s, env, value)?
		};
		out.push(v);
		return Ok(());
	}
	match &specs.get()[idx] {
		LCompSpec::If(cond) => {
			if comp_condition(s, ctx, specs.expr(*cond))? {
				evaluate_compspecs_eager(s, ctx, specs, cached_overs, idx + 1, 0, out, value, env)?;
			}
		}
		LCompSpec::For {
			frame_shape,
			destruct,
			over,
			..
		} => {
			let arr = comp_array(s, ctx, cached_overs[idx], specs.expr(*over))?;
			let inner_reserve = guaranteed_reserve.max(1) * arr.len();
			match destruct {
				LDestruct::Full(slot) => {
					let packed = ctx.pack_captures_sup_this(s, frame_shape);
					let mut reuse = true;
					let shared = packed.enter(s, |_, _, _| {});
					let shared_env = (idx + 1 == specs.len()
						&& !value.0.captures.is_empty()
						&& value
							.0
							.captures
							.iter()
							.all(|c| matches!(c, LSlot::Capture(_))))
					.then(|| shared.enter_using(s, value.0));
					for i in 0..arr.len32() {
						scope!(let c, s);
						let item = arr.get32(c, i)?.expect("in bounds");
						reuse = reuse && !shared.escaped();
						let (inner, env) = if reuse {
							shared.replace_local(*slot, Thunk::evaluated(item));
							(shared, shared_env)
						} else {
							let inner = packed.enter(c, |_, f, _| {
								f.set(*slot, Thunk::evaluated(item));
							});
							(inner, None)
						};
						evaluate_compspecs_eager(
							c,
							inner,
							specs,
							cached_overs,
							idx + 1,
							if i == 0 { inner_reserve } else { 0 },
							out,
							value,
							env,
						)?;
					}
				}
				// TODO: Should not be eager? CoW won't work here
				#[cfg(feature = "exp-destruct")]
				_ => unreachable!("eager compspecs are not possible with non-full patterns"),
			}
		}
		#[cfg(feature = "exp-object-iteration")]
		LCompSpec::ForObj { .. } => {
			unreachable!("eager compspecs filter rejects ForObj");
		}
	}
	Ok(())
}

#[allow(clippy::too_many_lines)]
fn evaluate_compspecs<'s>(
	s: &mut Scope<'s>,
	ctx: Context<'s>,
	specs: Lir<'s, [LCompSpec]>,
	cached_overs: &[Option<CachedOver<'s>>],
	idx: usize,
	guaranteed_reserve: usize,
	collector: &mut dyn CompCollector<'s>,
) -> Result<()> {
	if idx >= specs.len() {
		collector.reserve(guaranteed_reserve);
		return collector.collect(s, ctx);
	}
	let spec = specs.project(|v| &v[idx]);
	match spec.get() {
		LCompSpec::If(cond) => {
			if comp_condition(s, ctx, specs.expr(*cond))? {
				evaluate_compspecs(s, ctx, specs, cached_overs, idx + 1, 0, collector)?;
			}
		}
		LCompSpec::For {
			frame_shape, over, ..
		} => {
			let dst = project_variant!(spec, LCompSpec::For { destruct, .. } => destruct);
			let arr = comp_array(s, ctx, cached_overs[idx], specs.expr(*over))?;
			let inner_reserve = guaranteed_reserve.max(1) * arr.len();
			let packed = ctx.pack_captures_sup_this(s, frame_shape);
			for i in 0..arr.len32() {
				let item = arr.get_lazy32(s, i).expect("in bounds");
				let inner_ctx = packed.enter(s, |s, fill, ctx| {
					destruct(s, dst, fill, item, ctx);
				});
				evaluate_compspecs(
					s,
					inner_ctx,
					specs,
					cached_overs,
					idx + 1,
					if i == 0 { inner_reserve } else { 0 },
					collector,
				)?;
			}
		}
		#[cfg(feature = "exp-object-iteration")]
		LCompSpec::ForObj {
			frame_shape,
			key,
			visibility,
			over,
			..
		} => {
			use jrsonnet_ir::Visibility;
			let value = project_variant!(spec, LCompSpec::ForObj { value, .. } => value);
			let obj = if let Some(CachedOver::Obj(cached)) = cached_overs[idx] {
				cached
			} else {
				let val = evaluate(s, ctx, specs.expr(*over))?;
				let LocalVal::Obj(obj) = val else {
					bail!(TypeMismatch(
						"object iteration over",
						vec![ValType::Obj],
						val.value_type(),
					))
				};
				obj
			};
			let fields = obj.fields_with_visibility(
				s,
				#[cfg(feature = "exp-preserve-order")]
				false,
			);
			let pairs: Vec<(IStr, Visibility)> = fields
				.into_iter()
				.filter(|(_, v)| match visibility {
					Visibility::Normal => v.is_visible(),
					Visibility::Hidden => !v.is_visible(),
					Visibility::Unhide => true,
				})
				.collect();
			let inner_reserve = guaranteed_reserve.max(1) * pairs.len();
			let packed = ctx.pack_captures_sup_this(s, frame_shape);
			for (i, (field_name, _)) in pairs.into_iter().enumerate() {
				let key_val = LocalVal::string(field_name.clone());
				let value_thunk = obj
					.get_lazy(s, field_name.clone())
					.expect("field exists, just enumerated");
				let inner_ctx = packed.enter(s, |s, fill, ctx| {
					fill.set(*key, Thunk::evaluated(key_val));
					destruct(s, value, fill, value_thunk, ctx);
				});
				evaluate_compspecs(
					s,
					inner_ctx,
					specs,
					cached_overs,
					idx + 1,
					if i == 0 { inner_reserve } else { 0 },
					collector,
				)?;
			}
		}
	}
	Ok(())
}
