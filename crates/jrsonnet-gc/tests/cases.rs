#[allow(dead_code)]
mod common;

use std::{
	num::NonZeroU32,
	sync::{Mutex, MutexGuard, PoisonError},
};

use jrsonnet_gc::{Config, Heap};

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> Option<MutexGuard<'static, ()>> {
	cfg!(feature = "mmtk").then(|| SERIAL.lock().unwrap_or_else(PoisonError::into_inner))
}

fn heap(stress: bool) -> Heap {
	let config = if cfg!(feature = "mmtk") {
		Config {
			min_heap: 32 << 20,
			stress_every: if stress { NonZeroU32::new(61) } else { None },
			..Config::default()
		}
	} else {
		Config {
			min_heap: 64 << 10,
			stress_every: if stress { NonZeroU32::new(1) } else { None },
			poison_freed: true,
			..Config::default()
		}
	};
	Heap::new(config).expect("heap")
}

macro_rules! cases {
	($($name:ident),* $(,)?) => {
		mod stress {
			$(
				#[test]
				fn $name() {
					let _serial = super::serial();
					super::common::$name(&mut super::heap(true));
				}
			)*
		}
		mod relaxed {
			$(
				#[test]
				fn $name() {
					let _serial = super::serial();
					super::common::$name(&mut super::heap(false));
				}
			)*
		}
	};
}

cases!(
	alloc_and_read,
	cycle_collected,
	env_chain,
	cell_overwrite,
	vec_growth,
	escape_levels,
	once_cell,
	globals,
	self_cycle_object,
	generics_and_shapes,
	thread_busy,
	drop_kinds,
	dyn_objects,
	gc_map,
	heap_copy,
	frozen_containers,
	take_slice,
	builder_window,
	projections,
	old_to_young,
	old_to_young_batch,
	inline_slots,
	strings,
	unroot_hook,
	loose_strings,
);

#[test]
#[should_panic(expected = "gc cell is mutably borrowed")]
fn cell_borrow_during_with_mut() {
	let _serial = serial();
	heap(false).scope(|s| {
		let cell = s.alloc_as::<jrsonnet_gc::GcCell<u32>>(5);
		cell.with_mut(|v| {
			*v += 1;
			let _ = cell.borrow();
		});
	});
}

#[cfg(feature = "gc-move-stress")]
#[test]
#[allow(clippy::float_cmp)]
fn unrooted_objects_move() {
	use common::{ArrRooted, StackValRooted};
	use jrsonnet_gc::{Local, scope};
	let _serial = serial();
	heap(true).scope(|s| {
		let holder = s.alloc(ArrRooted { items: vec![] });
		let mut before = Vec::new();
		for i in 0..4u32 {
			scope!(let c, s);
			let inner = c.alloc(ArrRooted {
				items: vec![StackValRooted::Num(f64::from(i))],
			});
			holder.items.push(StackValRooted::Arr(inner));
			before.push(Local::addr(inner));
		}
		let _ = s.alloc(ArrRooted { items: vec![] });
		s.collect();
		for (i, addr) in (0..4u32).zip(before) {
			let Some(StackValRooted::Arr(after)) = holder.items.get(i as usize, s) else {
				panic!("expected array");
			};
			assert_ne!(Local::addr(after), addr);
			assert!(
				matches!(after.items.get(0, s), Some(StackValRooted::Num(n)) if n == f64::from(i))
			);
		}
	});
}

#[test]
fn all_cases_listed() {
	assert_eq!(common::CASES.len(), 25);
}
