use std::alloc::Layout;

use crate::{
	barrier::RememberedCell,
	gcbox::{RawGc, VTable},
	heap::{Config, HeapError, HeapInner, Stats},
};

#[cfg(not(feature = "mmtk"))]
pub(crate) mod blocks;
#[cfg(not(feature = "mmtk"))]
pub(crate) mod marksweep;
#[cfg(not(feature = "mmtk"))]
pub(crate) use marksweep::MarkSweep as Backend;

#[cfg(feature = "mmtk")]
pub(crate) mod mmtk;
#[cfg(feature = "mmtk")]
pub(crate) use mmtk::MmtkBackend as Backend;

#[cfg(all(feature = "mmtk", any(windows, target_family = "wasm")))]
compile_error!("the mmtk backend is only supported on linux and macos");

/// Name of the collector backend selected at compile time.
///
/// `"marksweep"` by default, `"mmtk-sticky-immix"` with the `mmtk` feature.
pub const BACKEND: &str = if cfg!(feature = "mmtk") {
	"mmtk-sticky-immix"
} else {
	"marksweep"
};

pub(crate) trait BackendOps: Sized {
	const GENERATIONAL: bool = false;
	fn epoch() -> u32 {
		0
	}
	fn remember(&mut self, _heap: &HeapInner, _cell: RememberedCell) {}
	fn enter_thread(&mut self) {}
	fn note_alloc(&mut self, _bytes: usize) {}
	fn new(config: &Config) -> Result<Self, HeapError>;
	fn bind(&mut self, heap: &HeapInner);
	fn should_collect(&self) -> bool;
	fn alloc(&mut self, layout: Layout, movable: bool) -> RawGc;
	fn alloc_nogc(&mut self, layout: Layout) -> RawGc {
		self.alloc(layout, false)
	}
	fn free_buffer(&mut self, _raw: RawGc) {}
	fn post_alloc(&mut self, heap: &HeapInner, raw: RawGc, vtable: &'static VTable);
	fn collect(&mut self, heap: &HeapInner, full: bool) -> u64;
	fn reclaim(&mut self, raw: RawGc);
	fn teardown(&mut self, heap: &HeapInner);
	fn fill_stats(&self, heap: &HeapInner, stats: &mut Stats);
}
