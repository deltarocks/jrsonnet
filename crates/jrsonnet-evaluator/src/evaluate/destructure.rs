use std::{
	fmt,
	sync::atomic::{AtomicU64, Ordering},
};

use jrsonnet_gc::{Local, RootClone as _, Scope, Trace};

use crate::{
	Context, LocalVal, LocalsFrame, PackedContext, Result, SupThis, Thunk,
	analyze::{ClosureShape, LBind, LDestruct, LDestructField, LDestructRest, LocalSlot},
	arr::LocalArr,
	bail,
	ctx::HeapPackedContext,
	evaluate::expr_thunk,
	lir::{HeapLir, Lir},
};

#[allow(dead_code, reason = "not dead in exp-destruct")]
fn full_arr<'s>(s: &mut Scope<'s>, full: &Thunk<'s>) -> Result<LocalArr<'s>> {
	let LocalVal::Arr(arr) = full.evaluate(s)? else {
		unreachable!("checked by destructure thunk")
	};
	Ok(arr)
}

#[allow(dead_code, reason = "not dead in exp-destruct")]
fn destruct_array<'s>(
	s: &mut Scope<'s>,
	start: Lir<'s, [LDestruct]>,
	rest: Option<&LDestructRest>,
	end: Lir<'s, [LDestruct]>,

	fill: &LocalsFrame,
	value: Thunk<'s>,
	ctx: Context<'s>,
) {
	let min_len = start.len() + end.len();
	let has_rest = rest.is_some();
	let full = Thunk::memoized(
		s,
		(value, min_len, has_rest),
		|s, (value, min_len, has_rest)| {
			let v = value.evaluate(s)?;
			let LocalVal::Arr(arr) = v else {
				bail!("expected array");
			};
			if !has_rest {
				if arr.len() != min_len {
					bail!("expected {} elements, got {}", min_len, arr.len32())
				}
			} else if arr.len() < min_len {
				bail!(
					"expected at least {} elements, but array was only {}",
					min_len,
					arr.len32()
				)
			}
			Ok(LocalVal::Arr(arr))
		},
	);

	for (i, d) in start.get().iter().enumerate() {
		let thunk = Thunk::memoized(s, (full.clone(), i), |s, (full, i)| {
			let full = full_arr(s, &full)?;
			Ok(full.get(s, i)?.expect("length is checked"))
		});
		destruct(s, start.project(d), fill, thunk, ctx);
	}

	let start_len = start.len();
	let end_len = end.len();

	if let Some(LDestructRest::Keep(slot)) = rest {
		let thunk = Thunk::memoized(
			s,
			(full.clone(), start_len, end_len),
			|s, (full, start_len, end_len)| {
				let full = full_arr(s, &full)?;
				let to = full.len() - end_len;
				Ok(LocalVal::Arr(full.slice(s, start_len..to)))
			},
		);
		fill.set(*slot, thunk);
	}

	for (i, d) in end.get().iter().enumerate() {
		let thunk = Thunk::memoized(s, (full.clone(), end_len, i), |s, (full, end_len, i)| {
			let full = full_arr(s, &full)?;
			Ok(full
				.get(s, full.len() - end_len + i)?
				.expect("length is checked"))
		});
		destruct(s, end.project(d), fill, thunk, ctx);
	}
}

#[allow(dead_code, reason = "not dead in exp-destruct")]
fn destruct_object<'s>(
	s: &mut Scope<'s>,
	fields: Lir<'s, [LDestructField]>,
	rest: Option<&LDestructRest>,

	fill: &LocalsFrame,
	value: Thunk<'s>,
	ctx: Context<'s>,
) {
	use jrsonnet_gc::IStr;
	use rustc_hash::FxHashSet;

	use crate::{LocalObj, LocalObjBuilder};

	fn full_obj<'s>(s: &mut Scope<'s>, full: &Thunk<'s>) -> Result<LocalObj<'s>> {
		let LocalVal::Obj(obj) = full.evaluate(s)? else {
			unreachable!("checked by destructure thunk")
		};
		Ok(obj)
	}

	let captured_fields: FxHashSet<IStr> = fields.iter().map(|f| f.name.clone()).collect();
	let field_names: Vec<(IStr, bool)> = fields
		.iter()
		.map(|f| (f.name.clone(), f.default.is_some()))
		.collect();
	let has_rest = rest.is_some();
	let full = Thunk::memoized(
		s,
		(value, field_names, has_rest),
		|s, (value, field_names, has_rest)| {
			let v = value.evaluate(s)?;
			let LocalVal::Obj(obj) = v else {
				bail!("expected object");
			};
			for (field, has_default) in &field_names {
				if !has_default && !obj.has_field_ex(s, field.clone(), true) {
					bail!("missing field: {field}");
				}
			}
			if !has_rest {
				let len = obj.len32(s);
				if len as usize > field_names.len() {
					bail!("too many fields, and rest not found");
				}
			}
			Ok(LocalVal::Obj(obj))
		},
	);

	if let Some(LDestructRest::Keep(slot)) = rest {
		let thunk = Thunk::memoized(
			s,
			(full.clone(), captured_fields),
			|s, (full, captured_fields)| {
				let full = full_obj(s, &full)?;
				let mut out = LocalObjBuilder::new();
				let core = full.as_standalone(s);
				out.extend_with_core(s, core);
				out.with_fields_omitted(s, captured_fields);
				Ok(LocalVal::Obj(out.build(s)))
			},
		);
		fill.set(*slot, thunk);
	}

	for field in fields.get() {
		let default_thunk: Option<Thunk<'s>> = field.default.as_ref().map(|(shape, expr)| {
			let env = ctx.enter_using(s, shape);
			expr_thunk(s, env, fields, *expr)
		});

		let value_thunk = Thunk::memoized(
			s,
			(full.clone(), field.name.clone(), default_thunk),
			|s, (full, field_name, default_thunk)| {
				let obj = full_obj(s, &full)?;
				obj.get(s, field_name)?.map_or_else(
					|| {
						default_thunk
							.as_ref()
							.expect("shape is checked")
							.evaluate(s)
					},
					Ok,
				)
			},
		);

		if let Some(into) = &field.into {
			destruct(s, fields.project(into), fill, value_thunk, ctx);
		} else {
			unreachable!("analyzer lowers object-destruct shorthands into `into`");
		}
	}
}

#[allow(unused_variables)]
#[cfg_attr(not(feature = "exp-destruct"), allow(clippy::needless_pass_by_ref_mut))]
pub fn destruct<'s>(
	s: &mut Scope<'s>,
	d: Lir<'s, LDestruct>,
	fill: &LocalsFrame,
	value: Thunk<'s>,
	a_ctx: Context<'s>,
) {
	match d.get() {
		LDestruct::Full(slot) => fill.set(*slot, value),
		#[cfg(feature = "exp-destruct")]
		LDestruct::Skip => {}
		#[cfg(feature = "exp-destruct")]
		LDestruct::Array { start, rest, end } => {
			destruct_array(
				s,
				d.project(start.as_slice()),
				rest.as_ref(),
				d.project(end.as_slice()),
				fill,
				value,
				a_ctx,
			);
		}
		#[cfg(feature = "exp-destruct")]
		LDestruct::Object { fields, rest } => {
			destruct_object(
				s,
				d.project(fields.as_slice()),
				rest.as_ref(),
				fill,
				value,
				a_ctx,
			);
		}
	}
}

pub fn fill_letrec_binds<'s>(
	s: &mut Scope<'s>,
	fill: &LocalsFrame,
	ctx: Context<'s>,
	binds: Lir<'s, [LBind]>,
) {
	for bind in binds.get() {
		let env = ctx.enter_using(s, &bind.value_shape);
		let thunk = expr_thunk(s, env, binds, bind.value);
		destruct(s, binds.project(&bind.destruct), fill, thunk, ctx);
	}
}

#[derive(Trace)]
#[gc(leaves(LocalSlot))]
pub struct UnboundLocals {
	captures: HeapPackedContext,
	this_slot: Option<LocalSlot>,
	locals: HeapLir<[LBind]>,
	id: u64,
	cache: bool,
}

static NEXT_BINDER: AtomicU64 = AtomicU64::new(0);

impl fmt::Debug for UnboundLocals {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("UnboundLocals")
			.field("this_slot", &self.this_slot)
			.field("cache", &self.cache)
			.finish_non_exhaustive()
	}
}

impl UnboundLocals {
	pub fn alloc<'s>(
		s: &mut Scope<'s>,
		outer: Context<'s>,
		frame_shape: &ClosureShape,
		this_slot: Option<LocalSlot>,
		locals: Lir<'s, [LBind]>,
		cache: bool,
	) -> Local<'s, Self> {
		let captures = outer.pack_captures(s, frame_shape);
		s.alloc(UnboundLocalsRooted {
			captures,
			this_slot,
			locals,
			id: NEXT_BINDER.fetch_add(1, Ordering::Relaxed),
			cache,
		})
	}

	pub fn bind<'s>(&self, s: &mut Scope<'s>, sup_this: SupThis<'s>) -> Result<Context<'s>> {
		if !self.cache {
			return Ok(self.make(s, sup_this));
		}
		sup_this
			.this()
			.bound_locals(s, sup_this.sup(), self.id, |s| Ok(self.make(s, sup_this)))
	}

	fn make<'s>(&self, s: &mut Scope<'s>, sup_this: SupThis<'s>) -> Context<'s> {
		let locals = self.locals.root(s);
		self.captures.root(s).enter(s, sup_this, |s, fill, ctx| {
			if let Some(slot) = self.this_slot {
				fill.set(slot, Thunk::evaluated(LocalVal::Obj(sup_this.this())));
			}
			fill_letrec_binds(s, fill, ctx, locals);
		})
	}
}
