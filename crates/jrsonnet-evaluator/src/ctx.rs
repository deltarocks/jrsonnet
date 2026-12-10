use std::{
	cell::Cell,
	fmt::{self, Debug},
};

use jrsonnet_gc::{
	Builder, Fresh, IStr, InlineSlots, Local, Member, OptMember, RootClone as _, Scope, Trace,
	fresh,
};

use crate::{
	HeapOptSupThis, LocalVal, OptSupThis, Result, SupThis, Thunk,
	analyze::{CaptureSlot, ClosureShape, LSlot, LocalId, LocalSlot},
	error,
	error::ErrorKind::*,
	val::HeapThunk,
};

#[derive(Trace)]
#[gc(rooted_derive(Clone, Copy), unsafe_on_unroot = mark_escaped)]
pub struct HeapContext(Member<ContextInternal>);

#[inline]
#[allow(clippy::trivially_copy_pass_by_ref)]
fn mark_escaped(ctx: &Context<'_>) {
	let head = ctx.0.head();
	head.escaped.set(true);
	if let Some(owner) = unsafe { head.locals.get_unscoped() } {
		owner.head().escaped.set(true);
	}
}

impl Debug for Context<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let head = self.0.head();
		f.debug_struct("Context")
			.field("packed", &head.captures.is_some())
			.field("sup_this", &head.sup_this.is_some())
			.finish_non_exhaustive()
	}
}

impl PartialEq for Context<'_> {
	fn eq(&self, other: &Self) -> bool {
		Local::ptr_eq(self.0, other.0)
	}
}

pub type ContextInternal = InlineSlots<ContextHead, HeapThunk>;

pub type Captures = InlineSlots<(), HeapThunk>;

#[derive(Trace)]
pub struct ContextHead {
	captures: OptMember<Captures>,
	locals: OptMember<ContextInternal>,
	sup_this: HeapOptSupThis,
	n_captures: u32,
	#[gc(leaf)]
	escaped: Cell<bool>,
}

/// Letrec/function/object/for frames - slots are filled during frame setup
pub struct LocalsFrame<'a> {
	ctx: &'a ContextInternal,
}

impl LocalsFrame<'_> {
	pub fn set(&self, slot: LocalSlot, value: Thunk<'_>) {
		let base = self.ctx.head().n_captures as usize;
		self.ctx
			.set(base + slot.0 as usize, value)
			.map_err(|_| ())
			.expect("slot already filled");
	}
}

#[derive(Trace)]
#[gc(rooted_derive(Clone, Copy))]
pub struct HeapPackedContext {
	captures: Member<Captures>,
	n_locals: u16,
}

impl<'s> PackedContext<'s> {
	pub fn enter(
		self,
		s: &mut Scope<'s>,
		sup_this: SupThis<'s>,
		build: impl FnOnce(&mut Scope<'s>, &LocalsFrame, Context<'s>),
	) -> Context<'s> {
		enter_frame(
			s,
			self.captures,
			self.n_locals,
			OptSupThis::new(Some(sup_this)),
			build,
		)
	}
}

#[derive(Trace)]
#[gc(rooted_derive(Clone, Copy))]
pub struct HeapPackedContextSupThis {
	captures: Member<Captures>,
	n_locals: u16,
	sup_this: HeapOptSupThis,
}

impl PartialEq for PackedContextSupThis<'_> {
	fn eq(&self, other: &Self) -> bool {
		Local::ptr_eq(self.captures, other.captures)
	}
}

impl<'s> PackedContextSupThis<'s> {
	pub fn enter(
		self,
		s: &mut Scope<'s>,
		build: impl FnOnce(&mut Scope<'s>, &LocalsFrame, Context<'s>),
	) -> Context<'s> {
		enter_frame(s, self.captures, self.n_locals, self.sup_this, build)
	}
}

fn alloc_context<'s>(
	s: &mut Scope<'s>,
	n_captures: u32,
	n_locals: usize,
	head: impl for<'w> FnOnce(&Builder<'w, 's>) -> Fresh<'w, ContextHead>,
	mut capture: impl for<'w> FnMut(&Builder<'w, 's>, usize) -> Fresh<'w, HeapThunk>,
) -> Context<'s> {
	let n_captures = n_captures as usize;
	Context(s.build_slots(n_captures + n_locals, head, |b, i| {
		(i < n_captures).then(|| capture(b, i))
	}))
}

fn enter_frame<'s>(
	s: &mut Scope<'s>,
	captures: Local<'s, Captures>,
	n_locals: u16,
	sup_this: OptSupThis<'s>,
	build: impl FnOnce(&mut Scope<'s>, &LocalsFrame, Context<'s>),
) -> Context<'s> {
	let ctx = alloc_context(
		s,
		0,
		usize::from(n_locals),
		|b| {
			fresh!(
				b,
				ContextHead {
					captures: b.unroot::<OptMember<Captures>>(Some(captures)),
					locals: b.unroot::<OptMember<ContextInternal>>(None),
					sup_this: b.unroot::<HeapOptSupThis>(sup_this),
					n_captures: b.value(0),
					escaped: b.value(Cell::new(false)),
				}
			)
		},
		|_, _| unreachable!("packed contexts have no inline captures"),
	);
	build(
		s,
		&LocalsFrame {
			ctx: Local::into_ref(ctx.0),
		},
		ctx,
	);
	ctx
}

impl<'s> Context<'s> {
	pub(crate) fn escaped(self) -> bool {
		self.0.head().escaped.get()
	}
	pub(crate) fn replace_local(self, slot: LocalSlot, value: Thunk<'_>) {
		let base = self.0.head().n_captures as usize;
		unsafe { self.0.replace(base + slot.0 as usize, value) };
	}
	#[inline]
	pub fn slot(self, s: &Scope<'s>, slot: LSlot) -> Thunk<'s> {
		match slot {
			LSlot::Local(i) => self.local(s, i),
			LSlot::Capture(i) => self.capture(s, i),
		}
	}

	fn heap_slot<'a>(self, s: &'a Scope<'s>, slot: LSlot) -> &'a HeapThunk {
		let inner: &'a ContextInternal = Local::into_ref(self.0);
		let head = inner.head();
		match slot {
			LSlot::Local(i) => {
				let owner = head.locals.get(s).unwrap_or(inner);
				owner
					.get(owner.head().n_captures as usize + i.0 as usize)
					.expect("local read before letrec init")
			}
			LSlot::Capture(i) => head
				.captures
				.get(s)
				.map_or_else(|| inner.get(i.0 as usize), |pack| pack.get(i.0 as usize))
				.expect("captures are filled on creation"),
		}
	}

	/// Evaluate a slot, without rooting the thunk itself.
	#[inline]
	pub fn slot_value(self, s: &mut Scope<'s>, slot: LSlot) -> Result<LocalVal<'s>> {
		self.heap_slot(s, slot).read(s).finish(s)
	}

	/// Read a local slot from the shared locals frame.
	///
	/// # Panics
	/// If the slot has not yet been filled. The analyzer guarantees
	/// that slot indices are in range and that letrec setup completes
	/// before the first read. A panic indicates an analyzer/runtime
	/// invariant violation, not a user error.
	#[inline]
	pub fn local(self, s: &Scope<'s>, slot: LocalSlot) -> Thunk<'s> {
		self.heap_slot(s, LSlot::Local(slot)).root(s)
	}

	/// Read a captured slot from this closure's capture pack.
	#[inline]
	pub fn capture(self, s: &Scope<'s>, slot: CaptureSlot) -> Thunk<'s> {
		self.heap_slot(s, LSlot::Capture(slot)).root(s)
	}

	pub fn sup_this(self, s: &Scope<'s>) -> Option<SupThis<'s>> {
		self.0.head().sup_this.root(s).get()
	}

	pub fn try_sup_this(self, s: &Scope<'s>) -> Result<SupThis<'s>> {
		self.sup_this(s)
			.ok_or_else(|| error!(CantUseSelfSupOutsideOfObject))
	}

	/// Build a root context: empty captures, externals filled into a
	/// fresh Once locals frame in declaration order. Used once at
	/// program entry to construct the context the analyzed root LIR
	/// runs against.
	pub(crate) fn root(s: &mut Scope<'s>, externals: Vec<Thunk<'s>>) -> Self {
		let mut externals = externals.into_iter();
		Self(s.build_slots(
			externals.len(),
			|b| {
				fresh!(
					b,
					ContextHead {
						captures: b.unroot::<OptMember<Captures>>(None),
						locals: b.unroot::<OptMember<ContextInternal>>(None),
						sup_this: b.unroot::<HeapOptSupThis>(OptSupThis::new(None)),
						n_captures: b.value(0),
						escaped: b.value(Cell::new(false)),
					}
				)
			},
			|b, _| externals.next().map(|t| b.unroot::<HeapThunk>(t)),
		))
	}

	pub(crate) fn enter_frame(
		self,
		s: &mut Scope<'s>,
		shape: &ClosureShape,
		build: impl FnOnce(&mut Scope<'s>, &LocalsFrame, Self),
	) -> Self {
		let ctx = alloc_context(
			s,
			capture_count(&shape.captures),
			usize::from(shape.n_locals),
			|b| {
				fresh!(
					b,
					ContextHead {
						captures: b.unroot::<OptMember<Captures>>(None),
						locals: b.unroot::<OptMember<ContextInternal>>(None),
						sup_this: self.copy_sup_this(b),
						n_captures: b.value(capture_count(&shape.captures)),
						escaped: b.value(Cell::new(false)),
					}
				)
			},
			|b, i| self.copy_slot(b, shape.captures[i]),
		);
		build(
			s,
			&LocalsFrame {
				ctx: Local::into_ref(ctx.0),
			},
			ctx,
		);
		ctx
	}

	pub(crate) fn pack_captures(
		self,
		s: &mut Scope<'s>,
		shape: &ClosureShape,
	) -> PackedContext<'s> {
		PackedContext {
			captures: self.pack(s, &shape.captures),
			n_locals: shape.n_locals,
		}
	}
	pub(crate) fn pack_captures_sup_this(
		self,
		s: &mut Scope<'s>,
		shape: &ClosureShape,
	) -> PackedContextSupThis<'s> {
		PackedContextSupThis {
			captures: self.pack(s, &shape.captures),
			n_locals: shape.n_locals,
			sup_this: OptSupThis::new(self.sup_this(s)),
		}
	}

	fn copy_slot<'w>(self, b: &Builder<'w, 's>, src: LSlot) -> Fresh<'w, HeapThunk> {
		b.copy(self.heap_slot(b.scope(), src))
	}

	fn copy_sup_this<'w>(self, b: &Builder<'w, 's>) -> Fresh<'w, HeapOptSupThis> {
		b.copy(&self.0.head().sup_this)
	}

	fn pack(self, s: &mut Scope<'s>, sources: &[LSlot]) -> Local<'s, Captures> {
		s.build_slots(
			sources.len(),
			|b| b.value(()),
			|b, i| Some(self.copy_slot(b, sources[i])),
		)
	}

	pub(crate) fn enter_using(self, s: &mut Scope<'s>, shape: &ClosureShape) -> Self {
		debug_assert_eq!(shape.n_locals, 0);
		if shape.captures.is_empty() {
			// Value never uses captures, thus evaluating it against the parent gives the same result
			return self;
		}
		alloc_context(
			s,
			capture_count(&shape.captures),
			0,
			|b| {
				fresh!(
					b,
					ContextHead {
						captures: b.unroot::<OptMember<Captures>>(None),
						locals: if self.0.head().locals.is_some() {
							b.copy(&self.0.head().locals)
						} else {
							b.unroot::<OptMember<ContextInternal>>(Some(self.0))
						},
						sup_this: self.copy_sup_this(b),
						n_captures: b.value(capture_count(&shape.captures)),
						escaped: b.value(Cell::new(false)),
					}
				)
			},
			|b, i| self.copy_slot(b, shape.captures[i]),
		)
	}
}

fn capture_count(captures: &[LSlot]) -> u32 {
	u32::try_from(captures.len()).expect("capture count fits u32")
}

pub struct InitialContextBuilder<'s> {
	externals: Vec<(IStr, LocalId)>,
	values: Vec<Thunk<'s>>,
	next_id: u32,
}

impl<'s> InitialContextBuilder<'s> {
	pub(crate) fn new() -> Self {
		Self {
			externals: Vec::new(),
			values: Vec::new(),
			next_id: 0,
		}
	}

	pub fn bind(&mut self, name: impl Into<IStr>, value: Thunk<'s>) {
		let name = name.into();
		let id = LocalId(self.next_id);
		self.next_id += 1;
		self.externals.push((name, id));
		self.values.push(value);
	}

	pub(crate) fn build(self) -> (Vec<(IStr, LocalId)>, Vec<Thunk<'s>>) {
		(self.externals, self.values)
	}
}

impl Default for InitialContextBuilder<'_> {
	fn default() -> Self {
		Self::new()
	}
}
