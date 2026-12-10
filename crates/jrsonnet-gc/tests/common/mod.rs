#![allow(
	clippy::float_cmp,
	clippy::cast_precision_loss,
	clippy::many_single_char_names,
	clippy::borrow_as_ptr
)]

use std::{
	cell::Cell,
	rc::Rc,
	sync::{
		Arc, Mutex,
		atomic::{AtomicUsize, Ordering},
	},
};

use jrsonnet_gc::{
	GcCell, GcCellMap, GcCellVec, GcMap, GcOnceCell, GcSlice, Global, Heap, HeapError, HeapIStr,
	HeapLStr, HeapProj, IStr, LStr, Leaf, Local, Member, Proj, RootClone, Scope, Trace, fresh, scope,
};

#[derive(Trace)]
#[gc(leaf, no_root, drop = deferred)]
pub struct DropCounter(pub Rc<Cell<usize>>);

impl Drop for DropCounter {
	fn drop(&mut self) {
		self.0.set(self.0.get() + 1);
	}
}

#[derive(Trace)]
#[gc(no_root, drop = deferred)]
pub struct Node {
	pub id: u32,
	pub next: GcCell<Option<Member<Node>>>,
	pub counter: DropCounter,
}

#[derive(Trace)]
#[gc(rooted_derive(Clone), drop = deferred)]
pub enum StackVal {
	Null,
	Num(f64),
	Str(HeapIStr),
	Arr(Member<Arr>),
	Obj(Member<Obj>),
}

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct Arr {
	pub items: GcCellVec<StackVal>,
}

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct Obj {
	pub fields: GcCellVec<(HeapIStr, StackVal)>,
}

#[derive(Trace)]
#[gc(drop = send)]
pub struct Env {
	pub parent: Option<Member<Env>>,
	pub slots: GcCellVec<Option<Member<Thunk>>>,
}

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct Thunk {
	pub env: Member<Env>,
	pub code: u32,
	pub value: GcOnceCell<StackVal>,
}

#[derive(Trace)]
pub struct Pair<A, B> {
	pub a: A,
	pub b: B,
}

#[derive(Trace)]
pub struct Wrap(pub Member<Arr>, pub u32);

#[derive(Trace)]
pub struct Unit;

#[derive(Trace)]
#[gc(no_root, drop = deferred)]
pub struct WithSkip {
	#[gc(unsafe_skip)]
	pub f: Box<dyn Fn() -> u32>,
	pub arr: Member<Arr>,
}

#[derive(Clone, Default)]
pub struct DropLog {
	pub count: Arc<AtomicUsize>,
	pub threads: Arc<Mutex<Vec<String>>>,
}

impl DropLog {
	fn record(&self) {
		self.count.fetch_add(1, Ordering::SeqCst);
		let name = std::thread::current()
			.name()
			.unwrap_or("<unnamed>")
			.to_owned();
		self.threads.lock().expect("log").push(name);
	}

	pub fn count(&self) -> usize {
		self.count.load(Ordering::SeqCst)
	}

	pub fn threads(&self) -> Vec<String> {
		self.threads.lock().expect("log").clone()
	}
}

#[derive(Trace)]
#[gc(leaf, no_root, drop = send)]
pub struct SendCounter(pub DropLog);

unsafe impl jrsonnet_gc::NoGc for DropLog {}
unsafe impl jrsonnet_gc::Trace for DropLog {
	const NEEDS_TRACE: bool = false;
	fn trace(&self, _: &mut jrsonnet_gc::Visitor<'_>) {}
}
unsafe impl jrsonnet_gc::SendDrop for DropLog {}

impl Drop for SendCounter {
	fn drop(&mut self) {
		self.0.record();
	}
}

#[derive(Trace)]
#[gc(leaf, no_root, drop = deferred)]
pub struct LocalCounter(pub DropLog);

impl Drop for LocalCounter {
	fn drop(&mut self) {
		self.0.record();
	}
}

#[derive(Trace)]
#[gc(no_root, drop = send)]
pub struct SendNode {
	pub next: GcCell<Option<Member<SendNode>>>,
	pub payload: Vec<u64>,
	pub counter: SendCounter,
}

#[derive(Trace)]
#[gc(no_root, drop = deferred)]
pub struct Mixed {
	pub target: Member<SendNode>,
	pub counter: LocalCounter,
}

pub fn node<'s>(s: &mut Scope<'s>, id: u32, counter: &Rc<Cell<usize>>) -> Local<'s, Node> {
	s.alloc(NodeRooted {
		id,
		next: None,
		counter: DropCounter(counter.clone()),
	})
}

pub fn assert_empty(heap: &Heap) {
	let stats = heap.stats();
	if let Some(live) = stats.live_objects {
		assert_eq!(live, 0, "heap is expected to be empty: {stats:?}");
	}
	assert_eq!(
		stats.drop_tracked, 0,
		"no tracked drops expected: {stats:?}"
	);
}

pub fn alloc_and_read(heap: &mut Heap) {
	heap.scope(|s| {
		let arr = s.alloc(ArrRooted {
			items: vec![StackValRooted::Num(1.0), StackValRooted::Str("x".into())],
		});
		let obj = s.alloc(ObjRooted {
			fields: vec![
				("a".into(), StackValRooted::Arr(arr)),
				("b".into(), StackValRooted::Null),
			],
		});
		for i in 0..1000 {
			s.alloc(ArrRooted {
				items: vec![StackValRooted::Num(f64::from(i))],
			});
		}
		let fields = obj.fields.borrow();
		assert_eq!(fields.len(), 2);
		let StackVal::Arr(a) = &fields[0].1 else {
			panic!("expected array");
		};
		for i in 0..100 {
			s.alloc(ArrRooted {
				items: vec![StackValRooted::Num(f64::from(i))],
			});
		}
		let items = a.get(s).items.borrow();
		assert!(matches!(items[0], StackVal::Num(n) if n == 1.0));
		assert!(matches!(&items[1], StackVal::Str(s) if &**s == "x"));
		assert!(matches!(fields[1].1, StackVal::Null));
	});
	heap.collect();
	assert_empty(heap);
}

pub fn cycle_collected(heap: &mut Heap) {
	let counter = Rc::new(Cell::new(0));
	heap.scope(|s| {
		let a = node(s, 1, &counter);
		let b = s.alloc(NodeRooted {
			id: 2,
			next: Some(a),
			counter: DropCounter(counter.clone()),
		});
		a.next.set(Some(b));
		let self_loop = node(s, 3, &counter);
		self_loop.next.set(Some(self_loop));
		s.collect();
		assert_eq!(counter.get(), 0);
		let next = a.next.get(s).expect("linked");
		assert_eq!(next.id, 2);
		assert_eq!(b.next.get(s).expect("linked").id, 1);
	});
	heap.collect();
	assert_eq!(counter.get(), 3);
	assert_empty(heap);
}

pub fn env_chain(heap: &mut Heap) {
	let depth = 500;
	heap.scope(|s| {
		let root = s.alloc(EnvRooted {
			parent: None,
			slots: vec![],
		});
		let base = s.roots_len();
		let head = s.alloc_as::<GcCell<Member<Env>>>(root);
		for i in 0..depth {
			scope!(let c, s);
			let parent = head.get(c);
			let next = c.alloc(EnvRooted {
				parent: Some(parent),
				slots: vec![],
			});
			let thunk = c.alloc(ThunkRooted {
				env: next,
				code: i,
				value: None,
			});
			next.slots.push(Some(thunk));
			head.set(next);
		}
		assert_eq!(s.roots_len(), base + 1, "loop state lives in a heap cell");
		let env = head.get(s);
		let mut cur: &Env = &env;
		let mut seen = 0;
		while let Some(parent) = &cur.parent {
			let slots = cur.slots.borrow();
			let thunk = slots[0].as_ref().expect("thunk").get(s);
			assert_eq!(thunk.code, depth - 1 - seen);
			assert!(std::ptr::eq::<Env>(thunk.env.get(s), cur));
			drop(slots);
			cur = parent.get(s);
			seen += 1;
		}
		assert_eq!(seen, depth);
	});
	heap.collect();
	assert_empty(heap);
}

pub fn cell_overwrite(heap: &mut Heap) {
	let counter = Rc::new(Cell::new(0));
	heap.scope(|s| {
		let head = node(s, 0, &counter);
		for i in 1..=300 {
			scope!(let c, s);
			let n = node(c, i, &counter);
			head.next.set(Some(n));
		}
		s.collect();
		assert_eq!(counter.get(), 299);
		assert_eq!(head.next.get(s).expect("set").id, 300);
	});
	heap.collect();
	assert_eq!(counter.get(), 301);
	assert_empty(heap);
}

pub fn vec_growth(heap: &mut Heap) {
	heap.scope(|s| {
		let arr = s.alloc(ArrRooted { items: vec![] });
		for i in 0..2000 {
			scope!(let c, s);
			let inner = c.alloc(ArrRooted {
				items: vec![StackValRooted::Num(f64::from(i))],
			});
			arr.items.push(StackValRooted::Arr(inner));
		}
		assert_eq!(arr.items.len(), 2000);
		for (i, v) in arr.items.borrow().iter().enumerate() {
			let StackVal::Arr(inner) = v else {
				panic!("expected array")
			};
			let items = inner.get(s).items.borrow();
			assert!(matches!(items[0], StackVal::Num(n) if n == i as f64));
		}
		let popped = arr.items.pop(s).expect("nonempty");
		assert!(matches!(popped, StackValRooted::Arr(_)));
		arr.items.set(0, StackValRooted::Null);
		assert!(matches!(arr.items.get(0, s), Some(StackValRooted::Null)));
	});
	heap.collect();
	assert_empty(heap);
}

pub fn escape_levels(heap: &mut Heap) {
	let counter = Rc::new(Cell::new(0));
	heap.scope(|s| {
		let base = s.roots_len();
		let v = {
			scope!(let c1, s, escapable);
			let inner = {
				scope!(let c2, c1, escapable);
				let inner = {
					scope!(let c3, c2, escapable);
					let n = node(c3, 3, &counter);
					c3.escape::<Member<Node>>(n)
				};
				for i in 0..100 {
					node(c2, 100 + i, &counter);
				}
				c2.escape::<Member<Node>>(inner)
			};
			c1.escape::<Member<Node>>(inner)
		};
		assert_eq!(s.roots_len(), base + 1);
		let val = {
			scope!(let c, s, escapable);
			let arr = c.alloc(ArrRooted {
				items: vec![StackValRooted::Num(5.0)],
			});
			for _ in 0..50 {
				c.alloc(ArrRooted { items: vec![] });
			}
			c.escape::<StackVal>(StackValRooted::Arr(arr))
		};
		assert_eq!(s.roots_len(), base + 2);
		let pair = {
			scope!(let c, s, escapable);
			c.escape::<(Member<Node>, Option<StackVal>)>((v, Some(StackValRooted::Num(1.0))))
		};
		s.collect();
		assert_eq!(counter.get(), 100);
		assert_eq!(v.id, 3);
		assert_eq!(pair.0.id, 3);
		let StackValRooted::Arr(arr) = val else {
			panic!("expected array")
		};
		assert!(matches!(arr.items.borrow()[0], StackVal::Num(n) if n == 5.0));
	});
	heap.collect();
	assert_eq!(counter.get(), 101);
	assert_empty(heap);
}

pub fn once_cell(heap: &mut Heap) {
	heap.scope(|s| {
		let env = s.alloc(EnvRooted {
			parent: None,
			slots: vec![],
		});
		let t = s.alloc(ThunkRooted {
			env,
			code: 0,
			value: None,
		});
		assert!(t.value.get().is_none());
		let arr = s.alloc(ArrRooted { items: vec![] });
		assert!(t.value.set(StackValRooted::Arr(arr)).is_ok());
		assert!(t.value.set(StackValRooted::Null).is_err());
		s.collect();
		assert!(matches!(t.value.get(), Some(StackVal::Arr(_))));
		assert!(
			matches!(t.value.get_rooted(s), Some(StackValRooted::Arr(a)) if Local::ptr_eq(a, arr))
		);
	});
	heap.collect();
	assert_empty(heap);
}

pub fn globals(heap: &mut Heap) {
	let counter = Rc::new(Cell::new(0));
	let g = heap.scope(|s| {
		let n = node(s, 7, &counter);
		Global::new(s, n)
	});
	heap.collect();
	assert_eq!(counter.get(), 0);
	let g2 = g.clone();
	drop(g);
	heap.collect();
	assert_eq!(counter.get(), 0);
	heap.scope(|s| {
		assert_eq!(g2.root(s).id, 7);
		assert_eq!(g2.get(s).id, 7);
	});
	drop(g2);
	heap.collect();
	assert_eq!(counter.get(), 1);
	assert_empty(heap);
}

pub fn self_cycle_object(heap: &mut Heap) {
	heap.scope(|s| {
		let env = s.alloc(EnvRooted {
			parent: None,
			slots: vec![],
		});
		let obj = s.alloc(ObjRooted { fields: vec![] });
		for i in 0..100 {
			scope!(let c, s);
			let t = c.alloc(ThunkRooted {
				env,
				code: i,
				value: None,
			});
			env.slots.push(Some(t));
			let _ = t.value.set(StackValRooted::Obj(obj));
			obj.fields
				.push((format!("f{i}").into(), StackValRooted::Num(f64::from(i))));
		}
		s.collect();
		assert_eq!(env.slots.len(), 100);
	});
	assert!(heap.stats().live_objects.is_none_or(|n| n > 0));
	heap.collect();
	assert_empty(heap);
}

pub fn generics_and_shapes(heap: &mut Heap) {
	let counter = Rc::new(Cell::new(0));
	heap.scope(|s| {
		let n = node(s, 9, &counter);
		let p = s.alloc_as::<Pair<Member<Node>, u32>>(PairRooted { a: n, b: 5 });
		let arr = s.alloc(ArrRooted { items: vec![] });
		let w = s.alloc(WrapRooted(arr, 4));
		let u = s.alloc(Unit);
		let k = s.alloc(WithSkipRooted {
			f: Box::new(|| 42),
			arr,
		});
		s.collect();
		assert_eq!(p.a.get(s).id, 9);
		assert_eq!(p.b, 5);
		assert_eq!(w.1, 4);
		assert!(Local::member_eq(arr, &w.0));
		assert_eq!((k.f)(), 42);
		let _ = u;
	});
	heap.collect();
	assert_eq!(counter.get(), 1);
	assert_empty(heap);
}

pub fn thread_busy(heap: &mut Heap) {
	let _ = heap;
	assert!(matches!(
		Heap::new(jrsonnet_gc::Config::default()),
		Err(HeapError::ThreadBusy)
	));
}

pub fn drop_kinds(heap: &mut Heap) {
	let send_log = DropLog::default();
	let local_log = DropLog::default();
	let main = std::thread::current()
		.name()
		.unwrap_or("<unnamed>")
		.to_owned();
	heap.scope(|s| {
		let a = s.alloc(SendNodeRooted {
			next: None,
			payload: vec![1, 2, 3],
			counter: SendCounter(send_log.clone()),
		});
		let b = s.alloc(SendNodeRooted {
			next: Some(a),
			payload: vec![4; 100],
			counter: SendCounter(send_log.clone()),
		});
		a.next.set(Some(b));
		let held = s.alloc(SendNodeRooted {
			next: None,
			payload: vec![5; 10],
			counter: SendCounter(send_log.clone()),
		});
		s.alloc(MixedRooted {
			target: held,
			counter: LocalCounter(local_log.clone()),
		});
		s.collect();
		assert_eq!(send_log.count(), 0);
		assert_eq!(local_log.count(), 0);
	});
	heap.collect();
	assert_eq!(send_log.count(), 3, "send drops");
	assert_eq!(local_log.count(), 1, "deferred drops");
	assert!(
		local_log.threads().iter().all(|t| *t == main),
		"deferred drops run on mutator thread"
	);
	let send_threads = send_log.threads();
	if cfg!(feature = "mmtk") {
		assert!(
			send_threads.iter().all(|t| t == "jrsonnet-gc-mmtk"),
			"send drops run on gc worker: {send_threads:?}"
		);
	} else {
		assert!(send_threads.iter().all(|t| *t == main));
	}
	assert_empty(heap);
}

pub trait Shape: 'static {
	fn area(&self) -> f64;
	fn inner<'s>(&self, s: &Scope<'s>) -> Option<Local<'s, dyn Shape>>;
}

jrsonnet_gc::gc_dyn!(dyn Shape);

#[derive(Trace)]
pub struct Square {
	pub side: f64,
	pub inner: Option<Member<dyn Shape>>,
}

impl Shape for Square {
	fn area(&self) -> f64 {
		self.side * self.side
	}
	fn inner<'s>(&self, s: &Scope<'s>) -> Option<Local<'s, dyn Shape>> {
		self.inner.as_ref().map(|m| m.root(s))
	}
}

#[derive(Trace)]
#[gc(no_root, drop = deferred)]
pub struct Labeled {
	pub label: String,
	pub counter: DropCounter,
	pub target: GcCell<Option<Member<dyn Shape>>>,
}

impl Shape for Labeled {
	fn area(&self) -> f64 {
		self.label.len() as f64
	}
	fn inner<'s>(&self, s: &Scope<'s>) -> Option<Local<'s, dyn Shape>> {
		self.target.get(s)
	}
}

pub fn dyn_objects(heap: &mut Heap) {
	assert_eq!(size_of::<Member<dyn Shape>>(), size_of::<usize>());
	assert_eq!(size_of::<Local<'_, dyn Shape>>(), size_of::<usize>());
	let counter = Rc::new(Cell::new(0));
	heap.scope(|s| {
		let sq = s.alloc_dyn::<dyn Shape, _>(SquareRooted {
			side: 3.0,
			inner: None,
		});
		let labeled = s.alloc_dyn::<dyn Shape, _>(LabeledRooted {
			label: "four".into(),
			counter: DropCounter(counter.clone()),
			target: Some(sq),
		});
		let outer = s.alloc_dyn::<dyn Shape, _>(SquareRooted {
			side: 2.0,
			inner: Some(labeled),
		});
		{
			scope!(let c, s);
			for _ in 0..200 {
				c.alloc_dyn::<dyn Shape, _>(LabeledRooted {
					label: "garbage".into(),
					counter: DropCounter(counter.clone()),
					target: Some(outer),
				});
			}
		}
		s.collect();
		assert_eq!(counter.get(), 200);
		assert_eq!(outer.area(), 4.0);
		let mid = outer.inner(s).expect("labeled");
		assert_eq!(mid.area(), 4.0);
		assert_eq!(mid.inner(s).expect("square").area(), 9.0);
		let concrete = mid.downcast::<Labeled>().ok().expect("labeled downcast");
		assert_eq!(concrete.label, "four");
		assert!(outer.downcast::<Labeled>().is_err());
		let sq_concrete = outer.downcast::<Square>().ok().expect("square downcast");
		assert!(
			sq_concrete
				.inner
				.as_ref()
				.and_then(|m| m.downcast_ref::<Labeled>(s))
				.is_some()
		);
	});
	heap.collect();
	assert_eq!(counter.get(), 201);
	assert_empty(heap);
}

#[derive(Trace)]
#[gc(drop = send)]
pub struct Registry {
	pub nodes: GcCellMap<u32, Member<Node>>,
}

pub fn gc_map(heap: &mut Heap) {
	let counter = Rc::new(Cell::new(0));
	heap.scope(|s| {
		let reg = s.alloc(RegistryRooted {
			nodes: std::collections::HashMap::new(),
		});
		for i in 0..300 {
			scope!(let c, s);
			let n = node(c, i, &counter);
			reg.nodes.insert(i, n);
		}
		s.collect();
		assert_eq!(counter.get(), 0);
		assert_eq!(reg.nodes.len(), 300);
		assert_eq!(reg.nodes.get(&150, s).expect("present").id, 150);
		assert!(reg.nodes.contains_key(&299));
		for i in 0..100 {
			assert!(reg.nodes.remove(&i));
		}
		assert!(!reg.nodes.remove(&0));
		s.collect();
		assert_eq!(counter.get(), 100);
		let snap = reg.nodes.snapshot(s);
		assert_eq!(snap.len(), 200);
		reg.nodes.clear();
		assert!(reg.nodes.is_empty());
		s.collect();
		assert_eq!(counter.get(), 100);
		assert!(snap.iter().all(|(k, v)| *k == v.id));
	});
	heap.collect();
	assert_eq!(counter.get(), 300);
	assert_empty(heap);
}

#[derive(Trace)]
pub struct Frozen {
	pub items: GcSlice<Member<Arr>>,
	pub nums: GcSlice<u32>,
	pub index: GcMap<u32, Member<Arr>>,
}

fn churn(s: &mut Scope<'_>, n: u32) {
	for i in 0..n {
		scope!(let c, s);
		c.alloc(ArrRooted {
			items: vec![StackValRooted::Num(f64::from(i))],
		});
	}
}

fn frozen_num(s: &Scope<'_>, arr: &Member<Arr>) -> f64 {
	let items = arr.get(s).items.borrow();
	let StackVal::Num(n) = items[0] else {
		panic!("expected number");
	};
	n
}

pub fn frozen_containers(heap: &mut Heap) {
	heap.scope(|s| {
		let frozen = {
			scope!(let c, s, escapable);
			let arrs: Vec<_> = (0..300u32)
				.map(|i| {
					c.alloc(ArrRooted {
						items: vec![StackValRooted::Num(f64::from(i))],
					})
				})
				.collect();
			let frozen = c.alloc(FrozenRooted {
				index: (0u32..).zip(arrs.iter().copied()).collect(),
				items: arrs,
				nums: (0..300).collect(),
			});
			c.escape::<Member<Frozen>>(frozen)
		};
		let empty = s.alloc(FrozenRooted {
			items: vec![],
			nums: vec![],
			index: std::collections::HashMap::new(),
		});
		churn(s, 2000);
		s.collect();
		churn(s, 2000);
		assert!(frozen.nums.iter().copied().eq(0..300));
		assert_eq!(frozen.items.len(), 300);
		for (i, arr) in (0u32..).zip(frozen.items.iter()) {
			assert_eq!(frozen_num(s, arr), f64::from(i));
		}
		assert_eq!(frozen.index.len(), 300);
		for i in 0..300u32 {
			let arr = frozen.index.get_ref(&i).expect("present");
			assert_eq!(frozen_num(s, arr), f64::from(i));
		}
		assert!(!frozen.index.contains_key(&300));
		assert!(empty.items.is_empty() && empty.nums.is_empty() && empty.index.is_empty());
	});
	heap.collect();
	assert_empty(heap);
}

#[derive(Trace)]
pub struct Taken {
	pub items: GcSlice<Member<Arr>>,
}

pub fn take_slice(heap: &mut Heap) {
	heap.scope(|s| {
		let taken = {
			scope!(let c, s, escapable);
			let vec = c.alloc_as::<GcCellVec<Member<Arr>>>(Vec::new());
			for i in 0..300u32 {
				scope!(let d, c);
				let arr = d.alloc(ArrRooted {
					items: vec![StackValRooted::Num(f64::from(i))],
				});
				vec.push(arr);
			}
			let taken = c.build(|b| {
				fresh!(
					b,
					Taken {
						items: b.take(&vec)
					}
				)
			});
			assert!(vec.is_empty());
			c.escape::<Member<Taken>>(taken)
		};
		churn(s, 2000);
		s.collect();
		churn(s, 2000);
		assert_eq!(taken.items.len(), 300);
		for (i, arr) in (0u32..).zip(taken.items.iter()) {
			assert_eq!(frozen_num(s, arr), f64::from(i));
		}
	});
	heap.collect();
	assert_empty(heap);
}

pub fn builder_window(heap: &mut Heap) {
	heap.scope(|s| {
		let built = {
			scope!(let c, s, escapable);
			let arrs: Vec<_> = (0..64u32)
				.map(|i| {
					c.alloc(ArrRooted {
						items: vec![StackValRooted::Num(f64::from(i))],
					})
				})
				.collect();
			let src = c.alloc(TakenRooted { items: arrs });
			let built = c.build(|b| {
				jrsonnet_gc::collect();
				jrsonnet_gc::with_scope(|n| {
					for i in 0..64u32 {
						n.alloc(ArrRooted {
							items: vec![StackValRooted::Num(f64::from(i))],
						});
					}
				});
				fresh!(
					b,
					Taken {
						items: b.copy(&src.items),
					}
				)
			});
			c.escape::<Member<Taken>>(built)
		};
		churn(s, 2000);
		s.collect();
		churn(s, 2000);
		assert_eq!(built.items.len(), 64);
		for (i, arr) in (0u32..).zip(built.items.iter()) {
			assert_eq!(frozen_num(s, arr), f64::from(i));
		}
	});
	heap.collect();
	assert_empty(heap);
}

#[derive(Leaf)]
#[leaf(non_moving)]
pub struct Text(pub Vec<String>);

#[derive(Trace)]
pub struct Pick {
	pub word: HeapProj<Text, str>,
}

pub fn projections(heap: &mut Heap) {
	heap.scope(|s| {
		let picks = s.alloc_as::<GcCellVec<Member<Pick>>>(Vec::new());
		for i in 0..64usize {
			scope!(let c, s);
			let text = c.alloc(Text((0..=i).map(|j| format!("w{j}")).collect()));
			let word = Proj::new(text).project(|t| t.0[i].as_str());
			picks.push(c.alloc(PickRooted { word }));
		}
		churn(s, 2000);
		s.collect();
		churn(s, 2000);
		for i in 0..64usize {
			let pick = picks.get(i, s).expect("in bounds");
			assert_eq!(&*pick.word.get(), format!("w{i}"));
		}
	});
	heap.collect();
	assert_empty(heap);
}

pub type Case = (&'static str, fn(&mut Heap));

pub fn heap_copy(heap: &mut Heap) {
	heap.scope(|s| {
		let copy = {
			scope!(let c, s, escapable);
			let fields = (0..32u32)
				.map(|i| {
					let item = if i % 2 == 0 {
						StackValRooted::Num(f64::from(i))
					} else {
						StackValRooted::Str(i.to_string().into())
					};
					let arr = c.alloc(ArrRooted { items: vec![item] });
					(i.to_string().into(), StackValRooted::Arr(arr))
				})
				.collect();
			let src = c.alloc(ObjRooted { fields });
			let copy = unsafe {
				c.alloc_heap(|_| Obj {
					fields: src.fields.copy_unrooted(),
				})
			};
			c.escape::<Member<Obj>>(copy)
		};
		for i in 0..200 {
			s.alloc(ArrRooted {
				items: vec![StackValRooted::Num(f64::from(i))],
			});
		}
		s.collect();
		let fields = copy.fields.borrow();
		assert_eq!(fields.len(), 32);
		for (i, (k, v)) in (0u32..).zip(fields.iter()) {
			assert_eq!(&**k, i.to_string());
			let StackVal::Arr(arr) = v else {
				panic!("expected array")
			};
			let items = arr.get(s).items.borrow();
			if i % 2 == 0 {
				assert!(matches!(items[0], StackVal::Num(n) if n == f64::from(i)));
			} else {
				assert!(matches!(&items[0], StackVal::Str(s) if **s == *i.to_string()));
			}
		}
	});
	heap.collect();
	assert_empty(heap);
}

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct Holder {
	pub list: GcCellVec<Member<Arr>>,
	pub slots: GcCellVec<Option<Member<Arr>>>,
	pub once: GcOnceCell<Member<Arr>>,
	pub cell: GcCell<Option<Member<Arr>>>,
	pub map: GcCellMap<u32, Member<Arr>>,
	pub frame: Vec<GcOnceCell<Member<Arr>>>,
}

fn arr_num(arr: &Arr) -> f64 {
	match arr.items.borrow()[0] {
		StackVal::Num(n) => n,
		_ => panic!("expected number"),
	}
}

pub fn old_to_young(heap: &mut Heap) {
	heap.scope(|s| {
		let holder = s.alloc(HolderRooted {
			list: vec![],
			slots: vec![None; 400],
			once: None,
			cell: None,
			map: std::collections::HashMap::new(),
			frame: vec![None; 4],
		});
		s.collect();
		for i in 0..400u32 {
			{
				scope!(let c, s);
				let young = c.alloc(ArrRooted {
					items: vec![StackValRooted::Num(f64::from(i))],
				});
				holder.list.push(young);
				holder.slots.set(399 - i as usize, Some(young));
				holder.map.insert(i, young);
				holder.cell.set(Some(young));
				if i == 150 {
					let _ = holder.once.set(young);
				}
				if i % 100 == 7 {
					let _ = holder.frame[(i / 100) as usize].set(young);
				}
			}
			scope!(let c, s);
			for j in 0..8 {
				c.alloc(ArrRooted {
					items: vec![StackValRooted::Num(f64::from(j))],
				});
			}
		}
		for i in 0..400u32 {
			let young = holder.list.get(i as usize, s).expect("pushed");
			assert_eq!(arr_num(&young), f64::from(i));
			let mapped = holder.map.get(&i, s).expect("inserted");
			assert!(Local::ptr_eq(young, mapped));
			let slot = holder
				.slots
				.get(399 - i as usize, s)
				.flatten()
				.expect("set");
			assert!(Local::ptr_eq(young, slot));
		}
		assert_eq!(arr_num(holder.once.get().expect("set").get(s)), 150.0);
		assert_eq!(arr_num(&holder.cell.get(s).expect("set")), 399.0);
		for (k, cell) in (0u32..).zip(holder.frame.iter()) {
			assert_eq!(
				arr_num(cell.get().expect("set").get(s)),
				f64::from(k * 100 + 7)
			);
		}
	});
	heap.collect();
	assert_empty(heap);
}

pub fn old_to_young_batch(heap: &mut Heap) {
	heap.scope(|s| {
		let holder = s.alloc(HolderRooted {
			list: vec![],
			slots: vec![None; 64],
			once: None,
			cell: None,
			map: std::collections::HashMap::new(),
			frame: vec![],
		});
		s.collect();
		{
			scope!(let c, s);
			for i in 0..64u32 {
				let young = c.alloc(ArrRooted {
					items: vec![StackValRooted::Num(f64::from(i))],
				});
				holder.slots.set(63 - i as usize, Some(young));
				let mapped = c.alloc(ArrRooted {
					items: vec![StackValRooted::Num(f64::from(i + 1000))],
				});
				holder.map.insert(i, mapped);
			}
		}
		let before = s.stats().gcs;
		while s.stats().gcs == before {
			scope!(let c, s);
			for j in 0..64 {
				c.alloc(ArrRooted {
					items: vec![StackValRooted::Num(f64::from(j))],
				});
			}
		}
		for i in 0..64u32 {
			let slot = holder.slots.get(63 - i as usize, s).flatten().expect("set");
			assert_eq!(arr_num(&slot), f64::from(i));
			let mapped = holder.map.get(&i, s).expect("inserted");
			assert_eq!(arr_num(&mapped), f64::from(i + 1000));
		}
	});
	heap.collect();
	assert_empty(heap);
}

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct SlotsHead {
	pub tag: String,
	pub arr: Option<Member<Arr>>,
}

pub fn inline_slots(heap: &mut Heap) {
	heap.scope(|s| {
		let head_arr = s.alloc(ArrRooted {
			items: vec![StackValRooted::Num(-1.0)],
		});
		let initial = (0..8u32)
			.map(|i| {
				s.alloc(ArrRooted {
					items: vec![StackValRooted::Num(f64::from(i))],
				})
			})
			.collect::<Vec<_>>();
		let slots = unsafe {
			s.alloc_slots(
				32,
				|_| SlotsHead {
					tag: "head".to_owned(),
					arr: Some(<Member<Arr> as jrsonnet_gc::Rootable>::unroot(head_arr)),
				},
				|_, i| {
					initial
						.get(i)
						.map(|l| <Member<Arr> as jrsonnet_gc::Rootable>::unroot(*l))
				},
			)
		};
		drop(initial);
		s.collect();
		for i in 8..32u32 {
			{
				scope!(let c, s);
				let young = c.alloc(ArrRooted {
					items: vec![StackValRooted::Num(f64::from(i))],
				});
				slots.set(i as usize, young).expect("unset");
				assert!(slots.set(i as usize, young).is_err());
			}
			scope!(let c, s);
			for j in 0..8 {
				c.alloc(ArrRooted {
					items: vec![StackValRooted::Num(f64::from(j))],
				});
			}
		}
		s.collect();
		assert_eq!(slots.len(), 32);
		assert_eq!(slots.head().tag, "head");
		assert_eq!(
			arr_num(slots.head().arr.as_ref().expect("set").get(s)),
			-1.0
		);
		for i in 0..32u32 {
			assert_eq!(
				arr_num(slots.get(i as usize).expect("set").get(s)),
				f64::from(i)
			);
		}
	});
	heap.collect();
	assert_empty(heap);
}

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct Named {
	pub name: HeapIStr,
	pub alias: GcCell<Option<HeapIStr>>,
	pub next: Option<Member<Named>>,
}

pub fn strings(heap: &mut Heap) {
	let before = heap.stats().strings;
	heap.scope(|s| {
		let named = {
			scope!(let c, s, escapable);
			let named = c.alloc(NamedRooted {
				name: IStr::from("heap-only-name"),
				alias: None,
				next: None,
			});
			c.escape::<Member<Named>>(named)
		};
		s.collect();
		assert_eq!(&*named.name, "heap-only-name");
		assert!(named.name == IStr::from("heap-only-name"));
		for i in 0..200 {
			{
				scope!(let c, s);
				let _ = &c;
				named.alias.set(Some(IStr::from(format!("alias-{i}"))));
			}
			scope!(let c, s);
			for j in 0..8 {
				c.alloc(ArrRooted {
					items: vec![StackValRooted::Num(f64::from(j))],
				});
			}
		}
		assert_eq!(named.alias.get(s).as_deref(), Some("alias-199"));
		s.collect();
		assert_eq!(&*named.name, "heap-only-name");
		assert_eq!(named.alias.get(s).as_deref(), Some("alias-199"));
	});
	heap.collect();
	assert_empty(heap);
	assert_eq!(heap.stats().strings, before);
}

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct LooseNamed {
	pub name: HeapLStr,
	pub alias: GcCell<Option<HeapLStr>>,
}

pub fn loose_strings(heap: &mut Heap) {
	let before = heap.stats().strings;
	heap.scope(|s| {
		let named = {
			scope!(let c, s, escapable);
			let named = c.alloc(LooseNamedRooted {
				name: LStr::new("loose-heap-only-name"),
				alias: None,
			});
			c.escape::<Member<LooseNamed>>(named)
		};
		s.collect();
		assert_eq!(&*named.name, "loose-heap-only-name");
		for i in 0..200 {
			{
				scope!(let c, s);
				let _ = &c;
				named.alias.set(Some(LStr::new(&format!("loose-alias-{i}"))));
			}
			scope!(let c, s);
			for j in 0..8 {
				c.alloc(ArrRooted {
					items: vec![StackValRooted::Num(f64::from(j))],
				});
			}
		}
		assert_eq!(named.alias.get(s).as_deref(), Some("loose-alias-199"));
		assert_eq!(heap_strings(s), before);

		let miss = LStr::new("loose-never-interned");
		assert!(miss.lookup().is_none());
		assert_eq!(heap_strings(s), before);

		let own = named.alias.get(s).expect("set");
		let interned = own.intern();
		assert_eq!(heap_strings(s), before + 1);
		assert_eq!(interned.as_str().as_ptr(), own.as_str().as_ptr());
		assert_eq!(own.intern(), interned);
		assert_eq!(own.lookup().as_ref(), Some(&interned));
		assert_eq!(IStr::from("loose-alias-199"), interned);
		drop((own, interned));

		let canon = IStr::from("loose-duplicate");
		let dup = LStr::new("loose-duplicate");
		assert_eq!(dup.lookup().as_ref(), Some(&canon));
		assert_eq!(dup.intern(), canon);
		assert_ne!(dup.as_str().as_ptr(), canon.as_str().as_ptr());
		named.alias.set(Some(dup));
		drop(canon);
		s.collect();
		let dup = named.alias.get(s).expect("set");
		assert_eq!(dup.intern().as_str(), "loose-duplicate");
		drop(dup);

		s.collect();
		assert_eq!(&*named.name, "loose-heap-only-name");
	});
	heap.collect();
	assert_empty(heap);
	assert_eq!(heap.stats().strings, before);
}

fn heap_strings(_: &Scope<'_>) -> usize {
	jrsonnet_gc::stats().expect("heap").strings
}

thread_local! {
	static UNROOTS: Cell<usize> = const { Cell::new(0) };
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn count_unroot(_: &Tracked<'_>) {
	UNROOTS.set(UNROOTS.get() + 1);
}

#[derive(Trace)]
#[gc(rooted_derive(Clone, Copy), unsafe_on_unroot = count_unroot)]
pub struct HeapTracked(Member<Arr>);

#[derive(Trace)]
#[gc(drop = deferred)]
pub struct TrackedHolder {
	pub direct: HeapTracked,
	pub opt: Option<HeapTracked>,
	pub cell: GcCell<Option<HeapTracked>>,
	pub list: GcCellVec<HeapTracked>,
}

pub fn unroot_hook(heap: &mut Heap) {
	heap.scope(|s| {
		UNROOTS.set(0);
		let arr = s.alloc(ArrRooted {
			items: vec![StackValRooted::Num(7.0)],
		});
		let t = Tracked(arr);
		assert_eq!(UNROOTS.get(), 0);
		let holder = s.alloc(TrackedHolderRooted {
			direct: t,
			opt: Some(t),
			cell: None,
			list: vec![t, t],
		});
		assert_eq!(UNROOTS.get(), 4);
		holder.cell.set(Some(t));
		assert_eq!(UNROOTS.get(), 5);
		holder.list.push(t);
		assert_eq!(UNROOTS.get(), 6);
		let slots = unsafe { s.alloc_slots::<Unit, HeapTracked>(2, |_| Unit, |_, _| None) };
		slots.set(0, t).expect("unset");
		assert_eq!(UNROOTS.get(), 7);

		let rooted = holder.direct.root(s);
		let _ = holder.cell.get(s);
		let _ = slots.get_rooted(0, s);
		let _ = unsafe { holder.direct.copy_unrooted() };
		assert_eq!(UNROOTS.get(), 7);

		s.collect();
		assert_eq!(arr_num(&rooted.0), 7.0);
	});
	heap.collect();
	assert_empty(heap);
}

pub const CASES: &[Case] = &[
	("alloc_and_read", alloc_and_read),
	("cycle_collected", cycle_collected),
	("env_chain", env_chain),
	("cell_overwrite", cell_overwrite),
	("vec_growth", vec_growth),
	("escape_levels", escape_levels),
	("once_cell", once_cell),
	("globals", globals),
	("self_cycle_object", self_cycle_object),
	("generics_and_shapes", generics_and_shapes),
	("thread_busy", thread_busy),
	("drop_kinds", drop_kinds),
	("dyn_objects", dyn_objects),
	("gc_map", gc_map),
	("heap_copy", heap_copy),
	("frozen_containers", frozen_containers),
	("take_slice", take_slice),
	("builder_window", builder_window),
	("projections", projections),
	("old_to_young", old_to_young),
	("old_to_young_batch", old_to_young_batch),
	("inline_slots", inline_slots),
	("strings", strings),
	("unroot_hook", unroot_hook),
	("loose_strings", loose_strings),
];
