use std::{
	cell::Cell,
	ptr::NonNull,
	sync::atomic::{AtomicBool, Ordering},
};

use mmtk::{
	Mutator,
	scheduler::GCWorker,
	util::{Address, ObjectReference, VMWorkerThread},
	vm::{
		ObjectTracer, ObjectTracerContext, RootsWorkFactory, Scanning, SlotVisitor,
		slot::SimpleSlot,
	},
};

use super::{JrsVm, heap_inner, object_ref, raw_of};
use crate::{gcbox::RawGc, heap::HeapInner, trace::Visitor};

const ROOT_CHUNK: usize = 4096;

static SEND_DROP_ROUND: AtomicBool = AtomicBool::new(false);

thread_local! {
	static SLOTS: Cell<Vec<NonNull<RawGc>>> = const { Cell::new(Vec::new()) };
}

pub(crate) struct JrsScanning;

impl Scanning<JrsVm> for JrsScanning {
	fn scan_object<SV: SlotVisitor<SimpleSlot>>(
		_tls: VMWorkerThread,
		object: ObjectReference,
		slot_visitor: &mut SV,
	) {
		let raw = raw_of(object);
		if raw.header().is_finalizing() {
			return;
		}
		let Some(trace) = raw.header().vtable().trace else {
			return;
		};
		let mut slots = SLOTS.take();
		unsafe {
			trace(
				raw.0,
				&mut Visitor {
					slots: &mut slots,
					external: 0,
					epoch: heap_inner().map_or(0, HeapInner::str_epoch),
				},
			);
		}
		for slot in slots.drain(..) {
			slot_visitor.visit_slot(SimpleSlot::from_address(Address::from_ptr(slot.as_ptr())));
		}
		SLOTS.set(slots);
	}

	fn notify_initial_thread_scan_complete(_partial_scan: bool, _tls: VMWorkerThread) {}

	fn scan_roots_in_mutator_thread(
		_tls: VMWorkerThread,
		mutator: &'static mut Mutator<JrsVm>,
		mut factory: impl RootsWorkFactory<SimpleSlot>,
	) {
		let heap = mutator.mutator_tls.0.0.to_address().to_ptr::<HeapInner>();
		let heap = unsafe { &*heap };
		let roots = unsafe { heap.roots_unsync() };
		for chunk in roots.chunks(ROOT_CHUNK) {
			factory
				.create_process_pinning_roots_work(chunk.iter().copied().map(object_ref).collect());
		}
	}

	fn scan_vm_specific_roots(
		_tls: VMWorkerThread,
		mut factory: impl RootsWorkFactory<SimpleSlot>,
	) {
		let Some(heap) = heap_inner() else {
			return;
		};
		let mut nodes = Vec::new();
		heap.globals().for_each(|raw| nodes.push(object_ref(raw)));
		for chunk in nodes.chunks(ROOT_CHUNK) {
			factory.create_process_pinning_roots_work(chunk.to_vec());
		}
	}

	fn supports_return_barrier() -> bool {
		false
	}

	fn prepare_for_roots_re_scanning() {}

	fn process_weak_refs(
		worker: &mut GCWorker<JrsVm>,
		tracer_context: impl ObjectTracerContext<JrsVm>,
	) -> bool {
		let Some(heap) = heap_inner() else {
			return false;
		};
		if SEND_DROP_ROUND.swap(false, Ordering::AcqRel) {
			drop_unreachable_send(heap);
			sweep_strings(heap);
			return false;
		}
		let needs_drop = unsafe { heap.needs_drop_unsync() };
		let pending = unsafe { heap.pending_unsync() };
		let mut retain = pending.iter().copied().map(object_ref).collect::<Vec<_>>();
		let before = pending.len();
		needs_drop.retain(|raw| {
			if object_ref(*raw).is_reachable() {
				true
			} else {
				raw.header().set_finalizing();
				pending.push(*raw);
				false
			}
		});
		retain.extend(pending[before..].iter().copied().map(object_ref));
		if retain.is_empty() {
			drop_unreachable_send(heap);
			sweep_strings(heap);
			return false;
		}
		tracer_context.with_tracer(worker, |tracer| {
			for object in retain {
				tracer.trace_object(object);
			}
		});
		SEND_DROP_ROUND.store(true, Ordering::Release);
		true
	}
}

#[allow(clippy::redundant_closure_for_method_calls)]
fn sweep_strings(heap: &HeapInner) {
	let nursery = super::instance()
		.get_plan()
		.generational()
		.is_some_and(|plan| plan.is_current_gc_nursery());
	unsafe { heap.sweep_strings(nursery) };
}

fn drop_unreachable_send(heap: &HeapInner) {
	let send_drop = unsafe { heap.send_drop_unsync() };
	let mut dropped = 0;
	send_drop.retain(|raw| {
		if object_ref(*raw).is_reachable() {
			return true;
		}
		if let Some(drop) = raw.header().vtable().drop {
			unsafe { drop(raw.0) };
			dropped += 1;
		}
		false
	});
	unsafe { heap.add_drops_unsync(dropped) };
}
