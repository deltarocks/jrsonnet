mod active_plan;
mod collection;
mod object_model;
mod reference_glue;
mod scanning;
mod slice;
mod trigger;

use std::{
	alloc::Layout,
	ptr::{self, NonNull},
	sync::{
		Condvar, Mutex, OnceLock,
		atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering},
	},
	time::{Duration, Instant},
};

use mmtk::{
	AllocationSemantics, MMTK, MMTKBuilder, Mutator, memory_manager,
	util::{
		Address, ObjectReference, OpaquePointer, VMMutatorThread, VMThread,
		alloc::AllocationOptions, heap::vm_layout::VMLayout,
	},
	vm::{VMBinding, slot::SimpleSlot},
};

use super::BackendOps;
use crate::{
	barrier::RememberedCell,
	gcbox::{RawGc, VTable},
	heap::{Config, HeapError, HeapInner, Stats},
};

#[derive(Default)]
pub(crate) struct JrsVm;

impl VMBinding for JrsVm {
	type VMObjectModel = object_model::JrsObjectModel;
	type VMScanning = scanning::JrsScanning;
	type VMCollection = collection::JrsCollection;
	type VMActivePlan = active_plan::JrsActivePlan;
	type VMReferenceGlue = reference_glue::JrsReferenceGlue;
	type VMSlot = SimpleSlot;
	type VMMemorySlice = slice::CellSlice;

	const USE_ALLOCATION_OFFSET: bool = false;
	const MAX_ALIGNMENT: usize = 16;
}

const OBJECT_ALIGNMENT: usize = 8;

#[derive(Clone, PartialEq, Eq, Debug)]
struct InstanceKey {
	threads: Option<usize>,
	trigger: String,
}

static INSTANCE: OnceLock<(&'static MMTK<JrsVm>, InstanceKey)> = OnceLock::new();
static INSTANCE_PTR: AtomicPtr<MMTK<JrsVm>> = AtomicPtr::new(ptr::null_mut());
static ACTIVE: AtomicBool = AtomicBool::new(false);
static MUTATOR: AtomicPtr<Mutator<JrsVm>> = AtomicPtr::new(ptr::null_mut());
static HEAP: AtomicPtr<HeapInner> = AtomicPtr::new(ptr::null_mut());
static GC_COUNT: AtomicU64 = AtomicU64::new(0);
static GC_NANOS: AtomicU64 = AtomicU64::new(0);
static HEAP_GENERATION: AtomicU64 = AtomicU64::new(0);

struct SyncState {
	parked: bool,
	epoch: u64,
	gc_start: Option<Instant>,
}

static SYNC: Mutex<SyncState> = Mutex::new(SyncState {
	parked: false,
	epoch: 0,
	gc_start: None,
});
static SYNC_CV: Condvar = Condvar::new();

fn instance() -> &'static MMTK<JrsVm> {
	let mmtk = INSTANCE_PTR.load(Ordering::Acquire);
	assert!(!mmtk.is_null(), "mmtk is initialized");
	unsafe { &*mmtk }
}

fn object_ref(raw: RawGc) -> ObjectReference {
	unsafe { ObjectReference::from_raw_address_unchecked(Address::from_ptr(raw.0.as_ptr())) }
}

fn raw_of(object: ObjectReference) -> RawGc {
	RawGc(NonNull::new(object.to_raw_address().to_mut_ptr()).expect("object reference is non-null"))
}

fn heap_inner<'a>() -> Option<&'a HeapInner> {
	let heap = HEAP.load(Ordering::Acquire);
	(!heap.is_null()).then(|| unsafe { &*heap })
}

fn init(key: &InstanceKey) -> &'static MMTK<JrsVm> {
	let mut builder = MMTKBuilder::new_no_env_vars();
	builder.set_vm_layout(VMLayout {
		heap_start: unsafe { Address::from_usize(0x0000_2000_0000_0000) },
		heap_end: unsafe { Address::from_usize(0x0000_4000_0000_0000) },
		log_space_extent: 42,
		..VMLayout::new_64bit()
	});
	assert!(
		builder.set_option("plan", "StickyImmix"),
		"invalid mmtk plan"
	);
	if cfg!(feature = "gc-stress") {
		assert!(
			builder.set_option("immix_always_defrag", "true")
				&& builder.set_option("immix_defrag_every_block", "true"),
			"invalid mmtk defrag options"
		);
	}
	if let Some(threads) = key.threads {
		assert!(
			builder.set_option("threads", &threads.to_string()),
			"invalid mmtk thread count"
		);
	}
	let trigger = if key.trigger.starts_with("Delegated") {
		"Delegated"
	} else {
		&key.trigger
	};
	assert!(
		builder.set_option("gc_trigger", trigger),
		"invalid mmtk gc trigger"
	);
	let mmtk: &'static MMTK<JrsVm> = Box::leak(memory_manager::mmtk_init(&builder));
	INSTANCE_PTR.store(ptr::from_ref(mmtk).cast_mut(), Ordering::Release);
	memory_manager::initialize_collection(mmtk, VMThread::UNINITIALIZED);
	mmtk
}

pub(crate) struct MmtkBackend {
	mmtk: &'static MMTK<JrsVm>,
	mutator: *mut Mutator<JrsVm>,
	los_threshold: usize,
}

impl BackendOps for MmtkBackend {
	const GENERATIONAL: bool = true;

	#[allow(clippy::cast_possible_truncation)]
	fn epoch() -> u32 {
		GC_COUNT.load(Ordering::Relaxed) as u32
	}

	fn remember(&mut self, _heap: &HeapInner, cell: RememberedCell) {
		let mutator = unsafe { &mut *self.mutator };
		let slice = slice::CellSlice {
			cell,
			generation: HEAP_GENERATION.load(Ordering::Acquire),
		};
		memory_manager::memory_region_copy_post(mutator, slice, slice);
	}

	fn new(config: &Config) -> Result<Self, HeapError> {
		let trigger = config.max_heap.map_or_else(
			|| format!("Delegated:{}:{}", config.min_heap, config.growth),
			|max| format!("FixedHeapSize:{max}"),
		);
		let key = InstanceKey {
			threads: config.threads.map(std::num::NonZero::get),
			trigger,
		};
		if ACTIVE
			.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
			.is_err()
		{
			return Err(HeapError::ProcessBusy);
		}
		let (mmtk, existing) = INSTANCE.get_or_init(|| {
			let _ = trigger::PARAMS.set(trigger::GrowthParams {
				min_heap: config.min_heap,
				max_heap: 16 << 30,
				growth: config.growth,
			});
			(init(&key), key.clone())
		});
		if *existing != key {
			ACTIVE.store(false, Ordering::Release);
			return Err(HeapError::ConfigMismatch);
		}
		Ok(Self {
			mmtk,
			mutator: ptr::null_mut(),
			los_threshold: mmtk
				.get_plan()
				.constraints()
				.max_non_los_default_alloc_bytes,
		})
	}

	fn bind(&mut self, heap: &HeapInner) {
		let tls = VMMutatorThread(VMThread(OpaquePointer::from_address(Address::from_ptr(
			ptr::from_ref(heap),
		))));
		HEAP.store(ptr::from_ref(heap).cast_mut(), Ordering::Release);
		HEAP_GENERATION.fetch_add(1, Ordering::AcqRel);
		let mutator = Box::into_raw(memory_manager::bind_mutator(self.mmtk, tls));
		MUTATOR.store(mutator, Ordering::Release);
		self.mutator = mutator;
	}

	fn should_collect(&self) -> bool {
		false
	}

	fn alloc(&mut self, layout: Layout, _movable: bool) -> RawGc {
		self.alloc_with(layout, AllocationOptions::default())
	}

	fn alloc_nogc(&mut self, layout: Layout) -> RawGc {
		self.alloc_with(
			layout,
			AllocationOptions {
				allow_overcommit: true,
				at_safepoint: false,
				allow_oom_call: true,
			},
		)
	}

	fn post_alloc(&mut self, heap: &HeapInner, raw: RawGc, vtable: &'static VTable) {
		let size = raw.layout().size();
		let semantics = self.semantics(size);
		let mutator = unsafe { &mut *self.mutator };
		memory_manager::post_alloc(mutator, object_ref(raw), size, semantics);
		if vtable.pinned() && semantics == AllocationSemantics::Default {
			memory_manager::pin_object(object_ref(raw));
		}
		if vtable.drop.is_some() {
			if vtable.send_drop {
				unsafe { heap.send_drop_unsync() }.push(raw);
			} else {
				unsafe { heap.needs_drop_unsync() }.push(raw);
			}
		}
	}

	fn collect(&mut self, _heap: &HeapInner, full: bool) -> u64 {
		let tls = unsafe { (*self.mutator).mutator_tls };
		self.mmtk.handle_user_collection_request(tls, true, full);
		0
	}

	fn reclaim(&mut self, _raw: RawGc) {}

	fn teardown(&mut self, heap: &HeapInner) {
		let needs_drop = std::mem::take(unsafe { heap.needs_drop_unsync() });
		let send_drop = std::mem::take(unsafe { heap.send_drop_unsync() });
		for raw in needs_drop.into_iter().chain(send_drop) {
			if let Some(drop) = raw.header().vtable().drop {
				unsafe { drop(raw.0) };
			}
		}
		self.release();
	}

	fn fill_stats(&self, heap: &HeapInner, stats: &mut Stats) {
		stats.gcs = GC_COUNT.load(Ordering::Acquire);
		stats.gc_time = Duration::from_nanos(GC_NANOS.load(Ordering::Acquire));
		stats.drop_tracked =
			unsafe { heap.needs_drop_unsync() }.len() + unsafe { heap.send_drop_unsync() }.len();
	}
}

impl MmtkBackend {
	const fn semantics(&self, size: usize) -> AllocationSemantics {
		if size > self.los_threshold {
			AllocationSemantics::Los
		} else {
			AllocationSemantics::Default
		}
	}

	fn alloc_with(&mut self, layout: Layout, options: AllocationOptions) -> RawGc {
		assert!(
			layout.align() <= JrsVm::MAX_ALIGNMENT,
			"mmtk backend supports alignment up to {}",
			JrsVm::MAX_ALIGNMENT
		);
		let size = layout.size();
		let semantics = self.semantics(size);
		let mutator = unsafe { &mut *self.mutator };
		let addr = memory_manager::alloc_with_options(
			mutator,
			size,
			layout.align().max(OBJECT_ALIGNMENT),
			0,
			semantics,
			options,
		);
		RawGc(NonNull::new(addr.to_mut_ptr()).expect("mmtk out of memory"))
	}

	fn release(&mut self) {
		if !self.mutator.is_null() {
			let mutator = unsafe { Box::from_raw(self.mutator) };
			let mut mutator = mutator;
			memory_manager::destroy_mutator(&mut mutator);
			MUTATOR.store(ptr::null_mut(), Ordering::Release);
			HEAP.store(ptr::null_mut(), Ordering::Release);
			drop(mutator);
			self.mutator = ptr::null_mut();
		}
		ACTIVE.store(false, Ordering::Release);
	}
}
