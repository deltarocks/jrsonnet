use std::sync::{
	OnceLock,
	atomic::{AtomicUsize, Ordering},
};

use mmtk::{
	MMTK, Plan,
	util::heap::{GCTriggerPolicy, SpaceStats},
};

use super::JrsVm;

const PAGE: usize = 4096;

#[derive(Clone, Copy, Debug)]
pub(crate) struct GrowthParams {
	pub(crate) min_heap: usize,
	pub(crate) max_heap: usize,
	pub(crate) growth: f64,
}

pub(crate) static PARAMS: OnceLock<GrowthParams> = OnceLock::new();

pub(crate) struct GrowthTrigger {
	min_pages: usize,
	max_pages: usize,
	growth: f64,
	current: AtomicUsize,
}

impl GrowthTrigger {
	pub(crate) fn new(params: GrowthParams) -> Self {
		let min_pages = params.min_heap.div_ceil(PAGE).max(1);
		Self {
			min_pages,
			max_pages: params.max_heap.div_ceil(PAGE).max(min_pages),
			growth: params.growth,
			current: AtomicUsize::new(min_pages),
		}
	}
}

impl GCTriggerPolicy<JrsVm> for GrowthTrigger {
	fn on_gc_end(&self, mmtk: &'static MMTK<JrsVm>) {
		let live = mmtk.get_plan().get_reserved_pages();
		#[allow(
			clippy::cast_precision_loss,
			clippy::cast_possible_truncation,
			clippy::cast_sign_loss
		)]
		let target = (live as f64 * self.growth) as usize;
		self.current.store(
			target.clamp(self.min_pages, self.max_pages),
			Ordering::Relaxed,
		);
	}

	fn is_gc_required(
		&self,
		space_full: bool,
		space: Option<SpaceStats<JrsVm>>,
		plan: &dyn Plan<VM = JrsVm>,
	) -> bool {
		plan.collection_required(space_full, space)
	}

	fn is_heap_full(&self, plan: &dyn Plan<VM = JrsVm>) -> bool {
		plan.get_reserved_pages() > self.current.load(Ordering::Relaxed)
	}

	fn get_current_heap_size_in_pages(&self) -> usize {
		self.current.load(Ordering::Relaxed)
	}

	fn get_max_heap_size_in_pages(&self) -> usize {
		self.max_pages
	}

	fn can_heap_size_grow(&self) -> bool {
		self.current.load(Ordering::Relaxed) < self.max_pages
	}
}
