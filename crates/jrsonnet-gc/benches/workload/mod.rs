pub const CALLS: u32 = 2000;
pub const DEPTH: u32 = 1000;
pub const OBJECTS: u32 = 500;
pub const FIELDS: u32 = 8;
pub const RETAINED: u32 = 100_000;
pub const CHASE_LEN: u32 = 1000;
pub const CHASE_ROUNDS: u32 = 100;

pub mod gc {
	use jrsonnet_gc::{
		GcCell, GcCellVec, GcOnceCell, Global, Heap, Local, Member, Scope, Trace, scope,
	};

	#[derive(Trace)]
	#[gc(drop = none, rooted_derive(Clone))]
	pub enum Val {
		Null,
		Num(f64),
		Arr(Member<Arr>),
		Obj(Member<Obj>),
	}

	#[derive(Trace)]
	#[gc(drop = send)]
	pub struct Arr {
		pub items: Vec<Val>,
	}

	#[derive(Trace)]
	#[gc(drop = send)]
	pub struct Obj {
		pub fields: Vec<Member<Thunk>>,
	}

	#[derive(Trace)]
	#[gc(drop = send)]
	pub struct Env {
		pub parent: Option<Member<Env>>,
		pub slots: GcCellVec<Member<Thunk>>,
		pub this: GcOnceCell<Member<Obj>>,
	}

	#[derive(Trace)]
	#[gc(drop = none)]
	pub struct Thunk {
		pub env: Member<Env>,
		pub code: u32,
		pub value: GcOnceCell<Val>,
	}

	fn value_of(s: &Scope<'_>, v: &Val) -> f64 {
		match v {
			Val::Num(n) => *n,
			Val::Arr(a) => a.get(s).items.iter().map(|v| value_of(s, v)).sum(),
			Val::Null | Val::Obj(_) => 0.0,
		}
	}

	fn force(s: &mut Scope<'_>, t: Local<'_, Thunk>) -> f64 {
		if t.value.get().is_none() {
			let code = f64::from(t.code);
			let arr = s.alloc(ArrRooted {
				items: vec![ValRooted::Num(code), ValRooted::Num(code * 2.0)],
			});
			let _ = t.value.set(ValRooted::Arr(arr));
		}
		value_of(s, t.value.get().expect("forced"))
	}

	pub fn globals(s: &mut Scope<'_>) -> Global<Env> {
		let env = s.alloc(EnvRooted {
			parent: None,
			slots: vec![],
			this: None,
		});
		Global::new(s, env)
	}

	pub fn calls(s: &mut Scope<'_>, globals: Local<'_, Env>, n: u32) -> f64 {
		let mut acc = 0.0;
		for i in 0..n {
			scope!(let c, s);
			let env = c.alloc(EnvRooted {
				parent: Some(globals),
				slots: vec![],
				this: None,
			});
			for a in 0..3 {
				let t = c.alloc(ThunkRooted {
					env,
					code: i + a,
					value: None,
				});
				env.slots.push(t);
			}
			for j in 0..env.slots.len() {
				let t = env.slots.get(j, c).expect("slot");
				acc += force(c, t);
			}
		}
		acc
	}

	pub fn deep_chain(s: &mut Scope<'_>, globals: Local<'_, Env>, depth: u32) -> f64 {
		let head = s.alloc_as::<GcCell<Member<Env>>>(globals);
		for i in 0..depth {
			scope!(let c, s);
			let parent = head.get(c);
			let env = c.alloc(EnvRooted {
				parent: Some(parent),
				slots: vec![],
				this: None,
			});
			let t = c.alloc(ThunkRooted {
				env,
				code: i,
				value: None,
			});
			env.slots.push(t);
			head.set(env);
		}
		let mut cur = head.get(s);
		let mut acc = 0.0;
		while let Some(parent) = cur.parent.as_ref().map(|p| p.root(s)) {
			for j in 0..cur.slots.len() {
				let t = cur.slots.get(j, s).expect("slot");
				acc += force(s, t);
			}
			cur = parent;
		}
		acc
	}

	pub fn objects(s: &mut Scope<'_>, globals: Local<'_, Env>, n: u32, k: u32) -> f64 {
		let mut acc = 0.0;
		for i in 0..n {
			scope!(let c, s);
			let env = c.alloc(EnvRooted {
				parent: Some(globals),
				slots: vec![],
				this: None,
			});
			let fields = (0..k)
				.map(|f| {
					c.alloc(ThunkRooted {
						env,
						code: i * k + f,
						value: None,
					})
				})
				.collect::<Vec<_>>();
			let obj = c.alloc(ObjRooted { fields });
			let _ = env.this.set(obj);
			for j in 0..obj.fields.len() {
				let t = obj.fields[j].root(c);
				acc += force(c, t);
			}
		}
		acc
	}

	pub fn retained(heap: &mut Heap, n: u32) -> Global<Arr> {
		heap.scope(|s| {
			let items = {
				scope!(let c, s, escapable);
				let items: Vec<ValRooted<'_>> = (0..n)
					.map(|i| {
						ValRooted::Arr(c.alloc(ArrRooted {
							items: vec![ValRooted::Num(f64::from(i))],
						}))
					})
					.collect();
				c.escape::<Vec<Val>>(items)
			};
			let arr = s.alloc(ArrRooted { items });
			Global::new(s, arr)
		})
	}

	pub fn chain(heap: &mut Heap, globals: &Global<Env>, len: u32) -> Global<Env> {
		heap.scope(|s| {
			let g = globals.root(s);
			let head = s.alloc_as::<GcCell<Member<Env>>>(g);
			for i in 0..len {
				scope!(let c, s);
				let parent = head.get(c);
				let env = c.alloc(EnvRooted {
					parent: Some(parent),
					slots: vec![],
					this: None,
				});
				let t = c.alloc(ThunkRooted {
					env,
					code: i,
					value: None,
				});
				env.slots.push(t);
				head.set(env);
			}
			Global::new(s, head.get(s))
		})
	}

	pub fn chase(s: &Scope<'_>, head: &Global<Env>, rounds: u32) -> u64 {
		let mut acc = 0u64;
		let head = head.get(s);
		for _ in 0..rounds {
			let mut cur: &Env = head;
			while let Some(parent) = &cur.parent {
				acc += u64::from(cur.slots.borrow()[0].get(s).code);
				cur = parent.get(s);
			}
		}
		acc
	}

	pub fn chase_rooted(s: &mut Scope<'_>, head: &Global<Env>, rounds: u32) -> u64 {
		let mut acc = 0u64;
		for _ in 0..rounds {
			scope!(let c, s);
			let mut cur = head.root(c);
			while let Some(parent) = &cur.parent {
				acc += u64::from(cur.slots.borrow()[0].get(c).code);
				cur = parent.root(c);
			}
		}
		acc
	}
}

pub mod cc {
	use std::cell::{OnceCell, RefCell};

	use jrsonnet_gcmodule::{Cc, Trace};

	#[derive(Trace, Clone)]
	#[trace(tracking(force))]
	pub enum Val {
		Null,
		Num(f64),
		Arr(Cc<Arr>),
		Obj(Cc<Obj>),
	}

	#[derive(Trace)]
	#[trace(tracking(force))]
	pub struct Arr {
		pub items: Vec<Val>,
	}

	#[derive(Trace)]
	#[trace(tracking(force))]
	pub struct Obj {
		pub fields: Vec<Cc<Thunk>>,
	}

	#[derive(Trace)]
	#[trace(tracking(force))]
	pub struct Env {
		pub parent: Option<Cc<Env>>,
		pub slots: RefCell<Vec<Cc<Thunk>>>,
		pub this: OnceCell<Cc<Obj>>,
	}

	#[derive(Trace)]
	#[trace(tracking(force))]
	pub struct Thunk {
		pub env: Cc<Env>,
		pub code: u32,
		pub value: OnceCell<Val>,
	}

	fn value_of(v: &Val) -> f64 {
		match v {
			Val::Num(n) => *n,
			Val::Arr(a) => a.items.iter().map(value_of).sum(),
			Val::Null | Val::Obj(_) => 0.0,
		}
	}

	fn force(t: &Thunk) -> f64 {
		let v = t.value.get_or_init(|| {
			let code = f64::from(t.code);
			Val::Arr(Cc::new(Arr {
				items: vec![Val::Num(code), Val::Num(code * 2.0)],
			}))
		});
		value_of(v)
	}

	pub fn globals() -> Cc<Env> {
		Cc::new(Env {
			parent: None,
			slots: RefCell::new(vec![]),
			this: OnceCell::new(),
		})
	}

	pub fn calls(globals: &Cc<Env>, n: u32) -> f64 {
		let mut acc = 0.0;
		for i in 0..n {
			let env = Cc::new(Env {
				parent: Some(globals.clone()),
				slots: RefCell::new(vec![]),
				this: OnceCell::new(),
			});
			for a in 0..3 {
				let t = Cc::new(Thunk {
					env: env.clone(),
					code: i + a,
					value: OnceCell::new(),
				});
				env.slots.borrow_mut().push(t);
			}
			let slots = env.slots.borrow();
			acc += slots.iter().map(|t| force(t)).sum::<f64>();
		}
		acc
	}

	pub fn deep_chain(globals: &Cc<Env>, depth: u32) -> f64 {
		let mut head = globals.clone();
		for i in 0..depth {
			let env = Cc::new(Env {
				parent: Some(head),
				slots: RefCell::new(vec![]),
				this: OnceCell::new(),
			});
			let t = Cc::new(Thunk {
				env: env.clone(),
				code: i,
				value: OnceCell::new(),
			});
			env.slots.borrow_mut().push(t);
			head = env;
		}
		let mut cur: &Env = &head;
		let mut acc = 0.0;
		while let Some(parent) = &cur.parent {
			acc += cur.slots.borrow().iter().map(|t| force(t)).sum::<f64>();
			cur = parent;
		}
		acc
	}

	pub fn objects(globals: &Cc<Env>, n: u32, k: u32) -> f64 {
		let mut acc = 0.0;
		for i in 0..n {
			let env = Cc::new(Env {
				parent: Some(globals.clone()),
				slots: RefCell::new(vec![]),
				this: OnceCell::new(),
			});
			let fields = (0..k)
				.map(|f| {
					Cc::new(Thunk {
						env: env.clone(),
						code: i * k + f,
						value: OnceCell::new(),
					})
				})
				.collect::<Vec<_>>();
			let obj = Cc::new(Obj { fields });
			let _ = env.this.set(obj.clone());
			acc += obj.fields.iter().map(|t| force(t)).sum::<f64>();
		}
		acc
	}

	pub fn retained(n: u32) -> Cc<Arr> {
		Cc::new(Arr {
			items: (0..n)
				.map(|i| {
					Val::Arr(Cc::new(Arr {
						items: vec![Val::Num(f64::from(i))],
					}))
				})
				.collect(),
		})
	}

	pub fn chain(globals: &Cc<Env>, len: u32) -> Cc<Env> {
		let mut head = globals.clone();
		for i in 0..len {
			let env = Cc::new(Env {
				parent: Some(head),
				slots: RefCell::new(vec![]),
				this: OnceCell::new(),
			});
			let t = Cc::new(Thunk {
				env: env.clone(),
				code: i,
				value: OnceCell::new(),
			});
			env.slots.borrow_mut().push(t);
			head = env;
		}
		head
	}

	pub fn chase(head: &Cc<Env>, rounds: u32) -> u64 {
		let mut acc = 0u64;
		for _ in 0..rounds {
			let mut cur: &Env = head;
			while let Some(parent) = &cur.parent {
				acc += u64::from(cur.slots.borrow()[0].code);
				cur = parent;
			}
		}
		acc
	}

	pub fn chase_cloned(head: &Cc<Env>, rounds: u32) -> u64 {
		let mut acc = 0u64;
		for _ in 0..rounds {
			let mut cur = head.clone();
			while let Some(parent) = cur.parent.clone() {
				acc += u64::from(cur.slots.borrow()[0].code);
				cur = parent;
			}
		}
		acc
	}
}

pub mod harness {
	use std::{
		hint::black_box,
		time::{Duration, Instant},
	};

	use criterion::Criterion;
	use jrsonnet_gc::{Config, Heap};

	use super::{CALLS, CHASE_LEN, CHASE_ROUNDS, DEPTH, FIELDS, OBJECTS, RETAINED, cc, gc};

	pub fn bench_gc(c: &mut Criterion, label: &str, config: &Config, untimed_gc: bool) {
		let mut heap = Heap::new(config.clone()).expect("heap");
		let globals = heap.scope(gc::globals);
		let mut group = c.benchmark_group(label);

		let run = |group: &mut criterion::BenchmarkGroup<'_, _>,
		           heap: &mut Heap,
		           name: &str,
		           f: &mut dyn FnMut(&mut Heap) -> f64| {
			let before = heap.stats();
			group.bench_function(name, |b| {
				if untimed_gc {
					b.iter_custom(|iters| {
						let mut total = Duration::ZERO;
						for _ in 0..iters {
							let start = Instant::now();
							black_box(f(heap));
							total += start.elapsed();
							heap.collect();
						}
						total
					});
				} else {
					b.iter(|| black_box(f(heap)));
				}
			});
			let after = heap.stats();
			eprintln!(
				"[{label}/{name}] gcs={} gc_time={:?} drops={} alloc_objects={} live_objects={:?} live_bytes={:?}",
				after.gcs - before.gcs,
				after.gc_time.saturating_sub(before.gc_time),
				after.drops - before.drops,
				after.alloc_objects - before.alloc_objects,
				after.live_objects,
				after.live_bytes,
			);
		};

		run(&mut group, &mut heap, "calls", &mut |heap| {
			heap.scope(|s| {
				let g = globals.root(s);
				gc::calls(s, g, CALLS)
			})
		});
		run(&mut group, &mut heap, "deep_chain", &mut |heap| {
			heap.scope(|s| {
				let g = globals.root(s);
				gc::deep_chain(s, g, DEPTH)
			})
		});
		run(&mut group, &mut heap, "objects", &mut |heap| {
			heap.scope(|s| {
				let g = globals.root(s);
				gc::objects(s, g, OBJECTS, FIELDS)
			})
		});
		let chain = gc::chain(&mut heap, &globals, CHASE_LEN);
		#[allow(clippy::cast_precision_loss)]
		run(&mut group, &mut heap, "chase", &mut |heap| {
			heap.scope(|s| gc::chase(s, &chain, CHASE_ROUNDS) as f64)
		});
		#[allow(clippy::cast_precision_loss)]
		run(&mut group, &mut heap, "chase_rooted", &mut |heap| {
			heap.scope(|s| gc::chase_rooted(s, &chain, CHASE_ROUNDS) as f64)
		});
		let retained = gc::retained(&mut heap, RETAINED);
		run(&mut group, &mut heap, "calls_retained_100k", &mut |heap| {
			heap.scope(|s| {
				let g = globals.root(s);
				gc::calls(s, g, CALLS)
			})
		});
		drop(retained);
		drop(chain);
		group.finish();
	}

	fn time_leak(iters: u64, mut f: impl FnMut() -> f64) -> Duration {
		let mut total = Duration::ZERO;
		for _ in 0..iters {
			let start = Instant::now();
			black_box(f());
			total += start.elapsed();
			let _ = jrsonnet_gcmodule::collect_thread_cycles();
		}
		total
	}

	pub fn bench_cc(c: &mut Criterion) {
		let globals = cc::globals();
		for (label, collect) in [("cc_leak", false), ("cc_collect", true)] {
			let mut group = c.benchmark_group(label);
			let mut run = |name: &str, f: &mut dyn FnMut() -> f64| {
				group.bench_function(name, |b| {
					if collect {
						b.iter(|| {
							let r = black_box(f());
							let _ = jrsonnet_gcmodule::collect_thread_cycles();
							r
						});
					} else {
						b.iter_custom(|iters| time_leak(iters, &mut *f));
					}
				});
			};
			run("calls", &mut || cc::calls(&globals, CALLS));
			run("deep_chain", &mut || cc::deep_chain(&globals, DEPTH));
			run("objects", &mut || cc::objects(&globals, OBJECTS, FIELDS));
			let chain = cc::chain(&globals, CHASE_LEN);
			#[allow(clippy::cast_precision_loss)]
			run("chase", &mut || cc::chase(&chain, CHASE_ROUNDS) as f64);
			#[allow(clippy::cast_precision_loss)]
			run("chase_rooted", &mut || {
				cc::chase_cloned(&chain, CHASE_ROUNDS) as f64
			});
			let retained = cc::retained(RETAINED);
			run("calls_retained_100k", &mut || cc::calls(&globals, CALLS));
			drop(retained);
			drop(chain);
			group.finish();
		}
	}
}
