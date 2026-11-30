use std::{cell::Cell, rc::Rc};

use jrsonnet_gc::*;

type Result<T> = std::result::Result<T, String>;

#[derive(Leaf)]
pub struct LExpr(u32);

pub trait ThunkValue: 'static {
	fn get<'s>(&self, s: &mut Scope<'s>) -> Result<Val<'s>>;
}

gc_dyn!(dyn ThunkValue);

#[derive(Trace)]
#[gc(rooted_derive(Clone, Copy))]
pub struct HeapObjValue(Member<ObjInner>);

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct ObjInner {
	pub fields: GcCellMap<HeapIStr, Member<Field>>,
}

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct Field(HeapThunk);

#[derive(Trace)]
#[gc(drop = deferred, rooted_derive(Clone))]
pub enum HeapVal {
	Null,
	Num(f64),
	Str(Rc<str>),
	Obj(HeapObjValue),
}

#[derive(Trace)]
#[gc(drop = deferred, rooted_derive(Clone))]
pub enum HeapThunk {
	Val(HeapVal),
	Lazy(Member<dyn ThunkValue>),
	Err(String),
}

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct Frame {
	pub slots: Vec<GcOnceCell<HeapThunk>>,
}

#[derive(Trace)]
pub struct ContextInternal {
	pub locals: Member<Frame>,
	pub sup_this: Option<HeapObjValue>,
	pub captured: Cell<bool>,
}

pub struct HeapContext(Member<ContextInternal>);

#[derive(Clone, Copy)]
pub struct Context<'s>(Local<'s, ContextInternal>);

unsafe impl Trace for HeapContext {
	fn trace(&self, visitor: &mut Visitor<'_>) {
		self.0.trace(visitor);
	}
}

unsafe impl Rootable for HeapContext {
	type Rooted<'s> = Context<'s>;
	unsafe fn unroot(rooted: Context<'_>) -> Self {
		rooted.0.captured.set(true);
		Self(unsafe { Member::unroot(rooted.0) })
	}
	fn visit_locals(rooted: &Context<'_>, f: &mut dyn FnMut(RawGc)) {
		Member::<ContextInternal>::visit_locals(&rooted.0, f);
	}
}

impl RootClone for HeapContext {
	fn root<'s>(&self, s: &Scope<'s>) -> Context<'s> {
		Context(self.0.root(s))
	}
	unsafe fn copy_unrooted(&self) -> Self {
		Self(unsafe { self.0.copy_unrooted() })
	}
}

impl<'s> IntoHeap<'s> for Context<'s> {
	type Heap = HeapContext;
	fn into_rooted(self) -> Self {
		self
	}
}

pub type ThunkFn<E> = for<'x> fn(&mut Scope<'x>, Rooted<'x, E>) -> Result<Val<'x>>;

#[derive(Trace)]
#[gc(drop = deferred)]
pub enum ThunkState<E: Rootable> {
	Waiting {
		env: E,
		#[gc(unsafe_skip)]
		f: ThunkFn<E>,
	},
	Pending,
	Computed(HeapVal),
	Errored(String),
}

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct MemoizedClosureThunk<E: Rootable> {
	pub state: GcCell<ThunkState<E>>,
}

impl<E: RootClone> ThunkValue for MemoizedClosureThunk<E> {
	fn get<'s>(&self, s: &mut Scope<'s>) -> Result<Val<'s>> {
		match self.state.get(s) {
			ThunkStateRooted::Computed(v) => return Ok(v),
			ThunkStateRooted::Errored(e) => return Err(e),
			ThunkStateRooted::Pending => return Err("infinite recursion".into()),
			ThunkStateRooted::Waiting { .. } => {}
		}
		let ThunkStateRooted::Waiting { env, f } = self.state.replace(s, ThunkStateRooted::Pending)
		else {
			unreachable!()
		};
		let result = {
			scope!(let c, s, escapable);
			let r = f(c, shrink::<E>(env));
			c.escape::<std::result::Result<HeapVal, String>>(r)
		};
		match &result {
			Ok(v) => self.state.set(ThunkStateRooted::Computed(v.clone())),
			Err(e) => self.state.set(ThunkStateRooted::Errored(e.clone())),
		}
		result
	}
}

impl<'s> Thunk<'s> {
	pub fn memoized<E: IntoHeap<'s>>(s: &mut Scope<'s>, env: E, f: ThunkFn<E::Heap>) -> Self
	where
		E::Heap: RootClone,
	{
		let thunk = s.alloc_dyn::<dyn ThunkValue, _>(MemoizedClosureThunkRooted::<E::Heap> {
			state: ThunkStateRooted::Waiting {
				env: env.into_rooted(),
				f,
			},
		});
		Thunk::Lazy(thunk)
	}

	pub fn evaluate(self, s: &mut Scope<'s>) -> Result<Val<'s>> {
		match self {
			Thunk::Val(v) => Ok(v),
			Thunk::Lazy(t) => t.get(s),
			Thunk::Err(e) => Err(e),
		}
	}
}

fn evaluate<'s>(s: &mut Scope<'s>, ctx: Context<'s>, expr: &LExpr) -> Result<Val<'s>> {
	let slot = ctx.0.locals.get(s).slots[0].get_rooted(s);
	match slot {
		Some(t) if expr.0 == 0 => t.evaluate(s),
		_ => Ok(Val::Num(f64::from(expr.0))),
	}
}

fn make_thunk<'s>(s: &mut Scope<'s>, ctx: Context<'s>, expr: Rc<LExpr>) -> Thunk<'s> {
	Thunk::memoized(s, (ctx, expr), |s, (ctx, expr)| evaluate(s, ctx, &expr))
}

fn _covariant<'a, 'b: 'a>(
	v: Val<'b>,
	t: Thunk<'b>,
	c: Context<'b>,
	o: ObjValue<'b>,
) -> (Val<'a>, Thunk<'a>, Context<'a>, ObjValue<'a>) {
	(v, t, c, o)
}

fn main() {
	with_scope(|s| {
		let frame = s.alloc(FrameRooted { slots: vec![None] });
		let ctx = Context(s.alloc(ContextInternalRooted {
			locals: frame,
			sup_this: None,
			captured: Cell::new(false),
		}));
		let t = make_thunk(s, ctx, Rc::new(LExpr(7)));
		assert!(ctx.0.captured.get());
		let _ = frame.slots[0].set(t.clone());
		let obj = s.alloc(ObjInnerRooted {
			fields: std::collections::HashMap::new(),
		});
		obj.fields
			.insert(intern_str("a"), s.alloc(FieldRooted(t.clone())));
		let v = {
			scope!(let c, s, escapable);
			let r = make_thunk(c, ctx, Rc::new(LExpr(0)));
			let v = r.evaluate(c).expect("evaluates");
			c.escape::<HeapVal>(v)
		};
		collect();
		assert!(matches!(v, Val::Num(n) if n == 7.0));
		assert!(matches!(t.evaluate(s), Ok(Val::Num(n)) if n == 7.0));
		let _ = Val::Obj(ObjValue(obj));
		let _ = Val::Str("x".into());
		let _ = Val::Null;
	});
}
