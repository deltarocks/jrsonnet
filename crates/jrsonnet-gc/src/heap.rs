use std::{
	alloc::Layout,
	cell::{Cell, UnsafeCell},
	error::Error,
	fmt,
	marker::PhantomData,
	num::{NonZeroU32, NonZeroUsize},
	ptr::NonNull,
	rc::Rc,
	sync::atomic::{AtomicU32, Ordering},
	time::{Duration, Instant},
};

use crate::{
	backend::{Backend, BackendOps},
	barrier::RememberedCell,
	buffer,
	gcbox::{RawGc, VTable},
	global::GlobalSlab,
	istr::{StrHeader, StrPool},
	scope::Scope,
	thread,
};

/// Heap tuning options.
///
/// Passed to [`Heap::new`], [`configure_thread`](crate::configure_thread) or
/// [`set_default_config`](crate::set_default_config).
#[derive(Clone, Debug)]
pub struct Config {
	/// Heap size in bytes, below which a full collection is not triggered.
	///
	/// Default: 4 MiB.
	pub min_heap: usize,
	/// Bytes allocated between the collections of the young generation,
	/// capped by `min_heap`. Only used by the mark-sweep backend.
	///
	/// Default: 1 MiB.
	pub nursery: usize,
	/// After a full collection, the next one is triggered when the heap grows
	/// to the surviving size multiplied by this factor.
	///
	/// Default: 2.0.
	pub growth: f64,
	/// Run a collection on every Nth allocation, for testing.
	///
	/// Default: disabled, every allocation with the `gc-stress` feature.
	pub stress_every: Option<NonZeroU32>,
	/// Keep the freed memory poisoned instead of reusing it, to catch
	/// use-after-free in tests. Only used by the mark-sweep backend.
	///
	/// Default: disabled, enabled with the `gc-stress` feature.
	pub poison_freed: bool,
	/// Number of the collector worker threads. Only used by the mmtk backend.
	///
	/// Default: chosen by mmtk.
	pub threads: Option<NonZeroUsize>,
	/// Fixed heap size in bytes, replaces the `min_heap`/`growth` based
	/// trigger. Only used by the mmtk backend.
	///
	/// Default: not limited.
	pub max_heap: Option<usize>,
}

impl Default for Config {
	fn default() -> Self {
		Self {
			min_heap: 4 << 20,
			nursery: 1 << 20,
			growth: 2.0,
			stress_every: if cfg!(feature = "gc-stress") {
				NonZeroU32::new(1)
			} else {
				None
			},
			poison_freed: cfg!(feature = "gc-stress"),
			threads: None,
			max_heap: None,
		}
	}
}

/// Error of heap creation and management.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeapError {
	/// Another heap is alive on this thread.
	ThreadBusy,
	/// Another heap is alive in this process, the mmtk backend only supports
	/// one at a time.
	ProcessBusy,
	/// mmtk is already initialized in this process with a different
	/// configuration.
	ConfigMismatch,
	/// The heap of this thread is already created, so it can no longer be
	/// configured.
	AlreadyInitialized,
	/// The heap of this thread is in use by an active scope.
	InScope,
	/// The heap of this thread is owned by a [`Heap`] handle.
	OwnedByHandle,
	/// The thread is exiting, and its heap is already destroyed.
	ThreadExiting,
}

impl fmt::Display for HeapError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::ThreadBusy => write!(f, "another heap is alive on this thread"),
			Self::ProcessBusy => write!(f, "another mmtk heap is alive in this process"),
			Self::ConfigMismatch => write!(
				f,
				"mmtk is already initialized in this process with a different configuration"
			),
			Self::AlreadyInitialized => write!(f, "the heap of this thread is already initialized"),
			Self::InScope => write!(f, "the heap of this thread is in use by an active scope"),
			Self::OwnedByHandle => write!(f, "the heap of this thread is owned by a Heap handle"),
			Self::ThreadExiting => write!(f, "the heap of this thread is already destroyed"),
		}
	}
}

impl Error for HeapError {}

/// Heap statistics, see [`stats`](crate::stats).
///
/// Fields of type `Option` are only reported by some of the backends.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
	/// Number of collections, both minor and full.
	pub gcs: u64,
	/// Number of full collections.
	pub full_gcs: Option<u64>,
	/// Total number of objects ever allocated.
	pub alloc_objects: u64,
	/// Total size of objects ever allocated, in bytes.
	pub alloc_bytes: u64,
	/// Number of objects whose drop glue was run.
	pub drops: u64,
	/// Total time spent in collections.
	pub gc_time: Duration,
	/// Number of objects currently occupying the heap.
	pub live_objects: Option<u64>,
	/// Size of objects currently occupying the heap, in bytes.
	pub live_bytes: Option<u64>,
	/// Largest heap size observed after a collection, in bytes.
	pub peak_live_bytes: Option<u64>,
	/// Current size of the root stack.
	pub roots: usize,
	/// Number of alive [`Global`](crate::Global) handles.
	pub globals: usize,
	/// Number of objects with drop glue, which is yet to be run.
	pub drop_tracked: usize,
	/// Number of strings in the interning pool.
	pub strings: usize,
}

/// Explicitly owned gc heap.
///
/// The heap is installed as the heap of the current thread, so it is used by
/// [`with_scope`](crate::with_scope), string interning and [`Global`]s for as
/// long as the handle is alive. It is an alternative to the heap created
/// lazily on first use, when the lifetime of the heap needs to be controlled.
///
/// The heap is destroyed when the handle is dropped. If a scope of the heap
/// is still active at that point, the destruction is postponed until the
/// thread exits (or until [`teardown_thread`](crate::teardown_thread)).
///
/// [`Global`]: crate::Global
pub struct Heap {
	inner: NonNull<HeapInner>,
	_marker: PhantomData<*const ()>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Phase {
	Idle,
	Collecting,
	Finalizing,
}

pub(crate) struct HeapInner {
	roots: UnsafeCell<Vec<RawGc>>,
	globals: Rc<GlobalSlab>,
	#[cfg(feature = "mmtk")]
	needs_drop: UnsafeCell<Vec<RawGc>>,
	#[cfg(feature = "mmtk")]
	send_drop: UnsafeCell<Vec<RawGc>>,
	pending: UnsafeCell<Vec<RawGc>>,
	phase: Cell<Phase>,
	depth: Cell<u32>,
	no_gc: Cell<u32>,
	stress_every: Option<NonZeroU32>,
	allocs_since_stress: Cell<u32>,
	stats: UnsafeCell<Stats>,
	strings: UnsafeCell<StrPool>,
	str_epoch: AtomicU32,
	backend: UnsafeCell<Backend>,
}

impl Heap {
	/// Creates a heap, and installs it as the heap of the current thread.
	///
	/// # Errors
	///
	/// [`HeapError::ThreadBusy`] if the thread already has a heap, or the
	/// error of the backend initialization.
	pub fn new(config: Config) -> Result<Self, HeapError> {
		Ok(Self {
			inner: thread::install_owned(&config)?,
			_marker: PhantomData,
		})
	}

	pub(crate) const fn inner(&self) -> &HeapInner {
		unsafe { self.inner.as_ref() }
	}

	/// Runs `f` with a root scope of this heap.
	///
	/// Nothing rooted in the scope can be returned from `f`.
	pub fn scope<R>(&mut self, f: impl for<'s> FnOnce(&mut Scope<'s>) -> R) -> R {
		let mut storage = crate::ScopeStorage::new(self);
		let mut scope = storage.enter();
		f(&mut scope)
	}

	/// Runs a full garbage collection.
	pub fn collect(&mut self) {
		self.inner().collect();
	}

	/// Statistics of this heap.
	pub fn stats(&self) -> Stats {
		self.inner().stats()
	}
}

impl Drop for Heap {
	fn drop(&mut self) {
		thread::release_owned(self.inner);
	}
}

struct PhaseGuard<'a>(&'a Cell<Phase>);

impl Drop for PhaseGuard<'_> {
	fn drop(&mut self) {
		self.0.set(Phase::Idle);
	}
}

pub(crate) struct NoGcGuard<'a> {
	heap: &'a HeapInner,
}

impl NoGcGuard<'_> {
	pub(crate) fn finish(self) {
		self.heap.no_gc.set(self.heap.no_gc.get() - 1);
		std::mem::forget(self);
	}
}

impl Drop for NoGcGuard<'_> {
	fn drop(&mut self) {
		std::process::abort();
	}
}

struct AbortOnUnwind;

impl Drop for AbortOnUnwind {
	fn drop(&mut self) {
		if std::thread::panicking() {
			std::process::abort();
		}
	}
}

impl HeapInner {
	pub(crate) fn create(config: &Config) -> Result<NonNull<Self>, HeapError> {
		let backend = Backend::new(config)?;
		let inner = Box::new(Self {
			roots: UnsafeCell::new(Vec::with_capacity(1024)),
			globals: GlobalSlab::new(),
			#[cfg(feature = "mmtk")]
			needs_drop: UnsafeCell::new(Vec::new()),
			#[cfg(feature = "mmtk")]
			send_drop: UnsafeCell::new(Vec::new()),
			pending: UnsafeCell::new(Vec::new()),
			phase: Cell::new(Phase::Idle),
			depth: Cell::new(0),
			no_gc: Cell::new(0),
			stress_every: config.stress_every,
			allocs_since_stress: Cell::new(0),
			stats: UnsafeCell::new(Stats::default()),
			strings: UnsafeCell::new(StrPool::new()),
			str_epoch: AtomicU32::new(1),
			backend: UnsafeCell::new(backend),
		});
		let inner = NonNull::from(Box::leak(inner));
		let heap = unsafe { inner.as_ref() };
		heap.backend().bind(heap);
		Ok(inner)
	}

	pub(crate) unsafe fn destroy(this: NonNull<Self>) {
		let heap = unsafe { this.as_ref() };
		heap.truncate_roots(0);
		heap.globals.kill();
		heap.drain_pending();
		heap.phase.set(Phase::Finalizing);
		heap.backend().teardown(heap);
		unsafe { &mut *heap.strings.get() }.orphan_all();
		drop(unsafe { Box::from_raw(this.as_ptr()) });
	}

	pub(crate) unsafe fn leak(this: NonNull<Self>) {
		let heap = unsafe { this.as_ref() };
		heap.globals.kill();
	}

	pub(crate) fn enter_root(&self) {
		assert!(
			self.phase.get() == Phase::Idle,
			"cannot enter a gc scope during garbage collection"
		);
		self.depth.set(self.depth.get() + 1);
	}

	pub(crate) fn exit_root(&self) {
		self.depth.set(self.depth.get() - 1);
	}

	pub(crate) fn depth(&self) -> u32 {
		self.depth.get()
	}

	pub(crate) fn is_idle(&self) -> bool {
		self.phase.get() == Phase::Idle
	}

	#[inline]
	pub(crate) fn no_gc(&self) -> NoGcGuard<'_> {
		self.no_gc.set(self.no_gc.get() + 1);
		NoGcGuard { heap: self }
	}

	pub(crate) fn roots_len(&self) -> usize {
		unsafe { &*self.roots.get() }.len()
	}

	pub(crate) fn truncate_roots(&self, len: usize) {
		unsafe { &mut *self.roots.get() }.truncate(len);
	}

	pub(crate) fn push_root(&self, raw: RawGc) {
		unsafe { &mut *self.roots.get() }.push(raw);
	}

	pub(crate) fn escape_root(&self, slot: usize, raw: RawGc) {
		let roots = unsafe { &mut *self.roots.get() };
		roots.push(raw);
		let last = roots.len() - 1;
		roots.swap(slot, last);
	}

	pub(crate) unsafe fn roots_unsync(&self) -> &[RawGc] {
		unsafe { &*self.roots.get() }
	}

	pub(crate) const fn globals(&self) -> &Rc<GlobalSlab> {
		&self.globals
	}

	#[cfg(feature = "mmtk")]
	pub(crate) unsafe fn needs_drop_unsync(&self) -> &mut Vec<RawGc> {
		unsafe { &mut *self.needs_drop.get() }
	}

	#[cfg(feature = "mmtk")]
	pub(crate) unsafe fn send_drop_unsync(&self) -> &mut Vec<RawGc> {
		unsafe { &mut *self.send_drop.get() }
	}

	#[cfg(feature = "mmtk")]
	pub(crate) unsafe fn add_drops_unsync(&self, n: u64) {
		self.stats_mut().drops += n;
	}

	pub(crate) unsafe fn pending_unsync(&self) -> &mut Vec<RawGc> {
		unsafe { &mut *self.pending.get() }
	}

	fn stats_mut(&self) -> &mut Stats {
		unsafe { &mut *self.stats.get() }
	}

	fn maybe_stress(&self) {
		if let Some(every) = self.stress_every {
			let n = self.allocs_since_stress.get() + 1;
			if n >= every.get() {
				self.allocs_since_stress.set(0);
				self.collect_with(false);
			} else {
				self.allocs_since_stress.set(n);
			}
		}
	}

	#[allow(clippy::mut_from_ref)]
	fn backend(&self) -> &mut Backend {
		unsafe { &mut *self.backend.get() }
	}

	pub(crate) fn alloc_raw(&self, layout: Layout, movable: bool) -> RawGc {
		debug_assert!(self.is_idle(), "allocation during garbage collection");
		self.maybe_stress();
		if self.backend().should_collect() {
			self.collect_with(false);
		}
		#[cfg(feature = "mmtk")]
		let raw = if self.no_gc.get() == 0 {
			self.backend().alloc(layout, movable)
		} else {
			self.backend().alloc_nogc(layout)
		};
		#[cfg(not(feature = "mmtk"))]
		let raw = self.backend().alloc(layout, movable);
		if !unsafe { self.pending_unsync() }.is_empty() {
			self.drain_pending();
		}
		let stats = self.stats_mut();
		stats.alloc_objects += 1;
		stats.alloc_bytes += layout.size() as u64;
		raw
	}

	pub(crate) fn alloc_buffer(&self, size: usize) -> RawGc {
		debug_assert!(self.is_idle(), "allocation during garbage collection");
		let layout = buffer::layout(size);
		let raw = self.backend().alloc_nogc(layout);
		unsafe { buffer::init(raw, size) };
		self.post_alloc(raw, &buffer::VTABLE);
		let stats = self.stats_mut();
		stats.alloc_objects += 1;
		stats.alloc_bytes += layout.size() as u64;
		raw
	}

	pub(crate) fn free_buffer(&self, raw: RawGc) {
		debug_assert!(self.is_idle(), "free during garbage collection");
		self.backend().free_buffer(raw);
	}

	pub(crate) fn intern(&self, bytes: &[u8], utf8: bool) -> NonNull<StrHeader> {
		let pool = unsafe { &mut *self.strings.get() };
		let ptr = pool.intern(bytes, utf8);
		let allocated = pool.take_allocated();
		if allocated != 0 {
			self.backend().note_alloc(allocated);
		}
		ptr
	}

	pub(crate) fn alloc_loose(&self, bytes: &[u8]) -> NonNull<StrHeader> {
		let pool = unsafe { &mut *self.strings.get() };
		let ptr = pool.alloc_loose(bytes);
		let allocated = pool.take_allocated();
		self.backend().note_alloc(allocated);
		ptr
	}

	pub(crate) fn promote(
		&self,
		p: NonNull<StrHeader>,
		insert: bool,
	) -> Option<NonNull<StrHeader>> {
		unsafe { &mut *self.strings.get() }.promote(p, insert)
	}

	pub(crate) fn lookup(&self, bytes: &[u8]) -> Option<NonNull<StrHeader>> {
		unsafe { &*self.strings.get() }.lookup(bytes)
	}

	pub(crate) fn begin_str_epoch(&self) -> u32 {
		self.str_epoch.fetch_add(1, Ordering::AcqRel) + 1
	}

	pub(crate) fn str_epoch(&self) -> u32 {
		self.str_epoch.load(Ordering::Acquire)
	}

	pub(crate) unsafe fn sweep_strings(&self, minor: bool) {
		unsafe { &mut *self.strings.get() }.sweep(self.str_epoch(), minor);
	}

	pub(crate) fn enter_thread(&self) {
		self.backend().enter_thread();
	}

	pub(crate) fn remember(&self, cell: RememberedCell) {
		self.backend().remember(self, cell);
	}

	pub(crate) fn post_alloc(&self, raw: RawGc, vtable: &'static VTable) {
		self.backend().post_alloc(self, raw, vtable);
	}

	pub(crate) fn collect(&self) {
		self.collect_with(true);
	}

	fn collect_with(&self, full: bool) {
		if !self.is_idle() || self.no_gc.get() != 0 {
			return;
		}
		self.phase.set(Phase::Collecting);
		let abort = AbortOnUnwind;
		let start = Instant::now();
		let drops = self.backend().collect(self, full);
		std::mem::forget(abort);
		self.phase.set(Phase::Idle);
		let stats = self.stats_mut();
		stats.drops += drops;
		stats.gcs += 1;
		stats.gc_time += start.elapsed();
		self.drain_pending();
	}

	pub(crate) fn drain_pending(&self) {
		if !self.is_idle() {
			return;
		}
		self.phase.set(Phase::Finalizing);
		let _guard = PhaseGuard(&self.phase);
		while let Some(raw) = unsafe { self.pending_unsync() }.pop() {
			if let Some(drop) = raw.header().vtable().drop {
				unsafe { drop(raw.0) };
				self.stats_mut().drops += 1;
			}
			self.backend().reclaim(raw);
		}
	}

	pub(crate) fn stats(&self) -> Stats {
		let mut stats = *self.stats_mut();
		stats.roots = self.roots_len();
		stats.globals = self.globals.len();
		stats.strings = unsafe { &*self.strings.get() }.len();
		self.backend().fill_stats(self, &mut stats);
		stats
	}
}
