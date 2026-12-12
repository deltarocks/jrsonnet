use std::{
	cell::{Cell, RefCell},
	rc::Rc,
	sync::{Mutex, MutexGuard, PoisonError},
	thread,
};

use jrsonnet_gc::{
	Config, GcCell, Global, Heap, HeapError, IStr, Member, Trace, collect, configure_thread,
	interop, stats, teardown_thread, try_with_scope, with_scope,
};

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> Option<MutexGuard<'static, ()>> {
	cfg!(feature = "mmtk").then(|| SERIAL.lock().unwrap_or_else(PoisonError::into_inner))
}

fn config() -> Config {
	Config {
		min_heap: if cfg!(feature = "mmtk") {
			32 << 20
		} else {
			64 << 10
		},
		poison_freed: !cfg!(feature = "mmtk"),
		..Config::default()
	}
}

#[test]
fn strings_outlive_heap() {
	on_thread(|| {
		let heap = Heap::new(config()).expect("fresh thread");
		let kept = IStr::from("outlives-heap");
		let copy = kept.clone();
		drop(heap);
		assert_eq!(&*kept, "outlives-heap");
		drop(kept);
		assert_eq!(&*copy, "outlives-heap");
	});
}

fn on_thread(f: impl FnOnce() + Send + 'static) {
	let _serial = serial();
	thread::spawn(move || {
		configure_thread(config()).expect("fresh thread");
		f();
	})
	.join()
	.unwrap_or_else(|e| std::panic::resume_unwind(e));
}

#[derive(Trace)]
#[gc(drop = deferred)]
struct Node {
	id: u32,
	next: GcCell<Option<Member<Node>>>,
	#[gc(leaf)]
	counter: Counter,
}

#[derive(Clone, Default)]
struct Counter(Rc<Cell<u32>>);

unsafe impl jrsonnet_gc::Trace for Counter {
	const NEEDS_TRACE: bool = false;
	fn trace(&self, _: &mut jrsonnet_gc::Visitor<'_>) {}
}
unsafe impl jrsonnet_gc::NoGc for Counter {}

impl Drop for Counter {
	fn drop(&mut self) {
		self.0.set(self.0.get() + 1);
	}
}

#[test]
fn lazy_heap_and_nested_scopes() {
	on_thread(|| {
		let dropped = Counter::default();
		with_scope(|s| {
			let outer = s.alloc(NodeRooted {
				id: 1,
				next: None,
				counter: dropped.clone(),
			});
			with_scope(|inner| {
				let tmp = inner.alloc(NodeRooted {
					id: 2,
					next: None,
					counter: dropped.clone(),
				});
				outer.next.set(Some(tmp));
				inner.alloc(NodeRooted {
					id: 3,
					next: None,
					counter: dropped.clone(),
				});
				collect();
			});
			collect();
			assert_eq!(outer.next.get(s).expect("linked").id, 2);
		});
		collect();
		assert_eq!(dropped.0.get(), 3);
		assert!(stats().expect("heap exists").roots == 0);
		assert!(matches!(Heap::new(config()), Err(HeapError::ThreadBusy)));
		teardown_thread().expect("idle heap");
		assert!(stats().is_none());
	});
}

#[test]
#[should_panic(expected = "cannot enter a gc scope during garbage collection")]
fn scope_in_drop_glue_panics() {
	#[derive(Trace)]
	#[gc(leaf, no_root, drop = deferred)]
	struct Reentrant;
	impl Drop for Reentrant {
		fn drop(&mut self) {
			with_scope(|_| {});
		}
	}
	on_thread(|| {
		with_scope(|s| {
			s.alloc(Reentrant);
		});
		collect();
	});
}

#[test]
fn heap_handle_detaches_inside_scope() {
	on_thread(|| {
		let heap = Heap::new(config()).expect("fresh thread");
		with_scope(|s| {
			drop(heap);
			let n = s.alloc(NodeRooted {
				id: 7,
				next: None,
				counter: Counter::default(),
			});
			collect();
			assert_eq!(n.id, 7);
			assert_eq!(teardown_thread(), Err(HeapError::InScope));
		});
		teardown_thread().expect("detached heap is owned by the thread");
	});
}

#[test]
fn teardown_refuses_owned_heap() {
	on_thread(|| {
		let heap = Heap::new(config()).expect("fresh thread");
		assert_eq!(teardown_thread(), Err(HeapError::OwnedByHandle));
		drop(heap);
		assert!(stats().is_none());
	});
}

thread_local! {
	static HOLDER: RefCell<Option<Global<Node>>> = const { RefCell::new(None) };
}

#[test]
fn global_dropped_after_heap() {
	on_thread(|| {
		HOLDER.with(|_| {});
		with_scope(|s| {
			let n = s.alloc(NodeRooted {
				id: 9,
				next: None,
				counter: Counter::default(),
			});
			HOLDER.with(|h| *h.borrow_mut() = Some(Global::new(s, n)));
		});
	});
}

#[allow(clippy::non_send_fields_in_send_ty)]
struct Moved {
	state: *mut interop::ThreadHeapState,
	global: Global<Node>,
	dropped: Counter,
}

unsafe impl Send for Moved {}

#[test]
fn heap_moves_between_threads() {
	let _serial = serial();
	let moved = thread::spawn(|| {
		configure_thread(config()).expect("fresh thread");
		let dropped = Counter::default();
		let global = with_scope(|s| {
			let a = s.alloc(NodeRooted {
				id: 1,
				next: None,
				counter: dropped.clone(),
			});
			let b = s.alloc(NodeRooted {
				id: 2,
				next: Some(a),
				counter: dropped.clone(),
			});
			a.next.set(Some(b));
			Global::new(s, a)
		});
		let state = unsafe { interop::exit_thread() };
		assert!(!state.is_null());
		assert!(stats().is_none());
		Moved {
			state,
			global,
			dropped,
		}
	})
	.join()
	.expect("source thread");
	thread::spawn(move || {
		let moved = moved;
		let Moved {
			state,
			global,
			dropped,
		} = moved;
		unsafe { interop::reenter_thread(state) };
		with_scope(|s| {
			for _ in 0..1000 {
				s.alloc(NodeRooted {
					id: 0,
					next: None,
					counter: Counter::default(),
				});
			}
			collect();
			let a = global.root(s);
			assert_eq!(a.next.get(s).expect("linked").id, 2);
		});
		drop(global);
		collect();
		assert_eq!(dropped.0.get(), 2);
		teardown_thread().expect("idle heap");
	})
	.join()
	.expect("target thread");
}

#[test]
fn try_with_scope_reports_exiting_thread() {
	on_thread(|| {
		assert!(try_with_scope(|_| 1).is_ok());
	});
}
