use std::{panic::AssertUnwindSafe, sync::atomic::Ordering, time::Instant};

use mmtk::{
	Mutator, memory_manager,
	util::{
		Address, OpaquePointer, VMMutatorThread, VMThread, VMWorkerThread, heap::GCTriggerPolicy,
	},
	vm::{Collection, GCThreadContext},
};

use super::{
	GC_COUNT, GC_NANOS, JrsVm, MUTATOR, SYNC, SYNC_CV, instance,
	trigger::{GrowthTrigger, PARAMS},
};

pub(crate) struct JrsCollection;

impl Collection<JrsVm> for JrsCollection {
	fn stop_all_mutators<F>(_tls: VMWorkerThread, mut mutator_visitor: F)
	where
		F: FnMut(&'static mut Mutator<JrsVm>),
	{
		let mut state = SYNC.lock().expect("gc sync poisoned");
		while !state.parked {
			state = SYNC_CV.wait(state).expect("gc sync poisoned");
		}
		state.gc_start = Some(Instant::now());
		drop(state);
		if let Some(heap) = super::heap_inner() {
			heap.begin_str_epoch();
		}
		let mutator = MUTATOR.load(Ordering::Acquire);
		if !mutator.is_null() {
			mutator_visitor(unsafe { &mut *mutator });
		}
	}

	fn resume_mutators(_tls: VMWorkerThread) {
		let mut state = SYNC.lock().expect("gc sync poisoned");
		if let Some(start) = state.gc_start.take() {
			let nanos = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
			GC_NANOS.fetch_add(nanos, Ordering::AcqRel);
		}
		GC_COUNT.fetch_add(1, Ordering::AcqRel);
		state.epoch += 1;
		drop(state);
		SYNC_CV.notify_all();
	}

	fn block_for_gc(_tls: VMMutatorThread) {
		let mut state = SYNC.lock().expect("gc sync poisoned");
		let epoch = state.epoch;
		state.parked = true;
		SYNC_CV.notify_all();
		while state.epoch == epoch {
			state = SYNC_CV.wait(state).expect("gc sync poisoned");
		}
		state.parked = false;
	}

	fn create_gc_trigger() -> Box<dyn GCTriggerPolicy<JrsVm>> {
		Box::new(GrowthTrigger::new(
			*PARAMS.get().expect("growth trigger parameters are set"),
		))
	}

	fn spawn_gc_thread(_tls: VMThread, ctx: GCThreadContext<JrsVm>) {
		let GCThreadContext::Worker(worker) = ctx;
		std::thread::Builder::new()
			.name("jrsonnet-gc-mmtk".to_owned())
			.spawn(move || {
				let marker: &'static mut u8 = Box::leak(Box::new(0));
				let tls = VMWorkerThread(VMThread(OpaquePointer::from_address(
					Address::from_mut_ptr(marker),
				)));
				let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
					memory_manager::start_worker(instance(), tls, worker);
				}));
				if result.is_err() {
					std::process::abort();
				}
			})
			.expect("failed to spawn mmtk worker");
	}
}
