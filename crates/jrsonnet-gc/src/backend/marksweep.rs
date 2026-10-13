use std::{alloc::Layout, cell::Cell, ptr::NonNull};

use super::{
	BackendOps,
	blocks::{
		self, BLOCK_SIZE, BUMP_START, Block, Bump, CLASS_SIZES, CLASSES, GRANULE, Owner, WORDS,
		alloc_large, free_block, free_bump, free_large, granule_of, large_marked, new_block,
		new_bump, small_class, unmark_large, young_bump,
	},
};
use crate::{
	barrier::RememberedCell,
	gcbox::{Header, RawGc, VTable},
	heap::{Config, HeapError, HeapInner, Stats},
	trace::Visitor,
};

thread_local! {
	static EPOCH: Cell<u32> = const { Cell::new(0) };
}

unsafe fn poisoned_trace(ptr: NonNull<Header>, _: &mut Visitor<'_>) {
	panic!("gc reached freed object at {ptr:p}: missing root, trace edge or write barrier");
}

static POISONED: VTable = VTable {
	layout: Layout::new::<Header>(),
	trace: Some(poisoned_trace),
	drop: None,
	send_drop: false,
	name: || "<freed>",
	dyn_size: None,
	non_moving: true,
};

#[derive(Clone, Copy)]
struct Run {
	next: *mut u8,
	left: u32,
}

const NO_RUN: Run = Run {
	next: std::ptr::null_mut(),
	left: 0,
};

pub(crate) struct MarkSweep {
	runs: [Run; CLASSES],
	nursery_cur: *mut u8,
	nursery_end: *mut u8,
	nursery_block: Option<NonNull<Bump>>,
	nursery_used: Vec<NonNull<Bump>>,
	nursery_free: Vec<NonNull<Bump>>,
	old_bumps: Vec<NonNull<Bump>>,
	quarantined_bumps: Vec<NonNull<Bump>>,
	copied: usize,
	copying: bool,
	blocks: Vec<NonNull<Block>>,
	current: [Option<NonNull<Block>>; CLASSES],
	available: [Vec<NonNull<Block>>; CLASSES],
	young_blocks: Vec<NonNull<Block>>,
	young_large: Vec<RawGc>,
	old_large: Vec<RawGc>,
	quarantined_large: Vec<RawGc>,
	remembered: Vec<RememberedCell>,
	epoch: u32,
	young_bytes: usize,
	old_bytes: usize,
	old_external: usize,
	old_threshold: usize,
	nursery: usize,
	nursery_cap: usize,
	min_nursery: usize,
	min_heap: usize,
	growth: f64,
	full_gcs: u64,
	peak_live_bytes: usize,
	worklist: Vec<RawGc>,
	slots: Vec<NonNull<RawGc>>,
	str_epoch: u32,
	poison: bool,
	#[cfg(feature = "gc-move-stress")]
	evacuating: bool,
	#[cfg(feature = "gc-move-stress")]
	stress_gcs: u64,
}

fn block<'a>(block: NonNull<Block>) -> &'a mut Block {
	unsafe { &mut *block.as_ptr() }
}

fn bump<'a>(block: NonNull<Bump>) -> &'a mut Bump {
	unsafe { &mut *block.as_ptr() }
}

impl BackendOps for MarkSweep {
	const GENERATIONAL: bool = true;

	#[inline]
	fn epoch() -> u32 {
		EPOCH.with(Cell::get)
	}

	fn remember(&mut self, _heap: &HeapInner, cell: RememberedCell) {
		self.remembered.push(cell);
	}

	fn new(config: &Config) -> Result<Self, HeapError> {
		Ok(Self {
			runs: [NO_RUN; CLASSES],
			nursery_cur: std::ptr::null_mut(),
			nursery_end: std::ptr::null_mut(),
			nursery_block: None,
			nursery_used: Vec::new(),
			nursery_free: Vec::new(),
			old_bumps: Vec::new(),
			quarantined_bumps: Vec::new(),
			copied: 0,
			copying: true,
			blocks: Vec::new(),
			current: [None; CLASSES],
			available: std::array::from_fn(|_| Vec::new()),
			young_blocks: Vec::new(),
			young_large: Vec::new(),
			old_large: Vec::new(),
			quarantined_large: Vec::new(),
			remembered: Vec::new(),
			epoch: 0,
			young_bytes: 0,
			old_bytes: 0,
			old_external: 0,
			old_threshold: config.min_heap,
			nursery: config.nursery.min(config.min_heap),
			nursery_cap: config.min_heap,
			min_nursery: config.nursery.min(config.min_heap),
			min_heap: config.min_heap,
			growth: config.growth,
			full_gcs: 0,
			peak_live_bytes: 0,
			worklist: Vec::new(),
			slots: Vec::new(),
			str_epoch: 0,
			poison: config.poison_freed,
			#[cfg(feature = "gc-move-stress")]
			evacuating: false,
			#[cfg(feature = "gc-move-stress")]
			stress_gcs: 0,
		})
	}

	fn bind(&mut self, _heap: &HeapInner) {
		self.epoch = EPOCH.with(|e| e.get().wrapping_add(1));
		self.enter_thread();
	}

	fn enter_thread(&mut self) {
		EPOCH.with(|e| e.set(self.epoch));
	}

	fn note_alloc(&mut self, bytes: usize) {
		self.young_bytes += bytes;
	}

	fn should_collect(&self) -> bool {
		self.young_bytes >= self.nursery
	}

	#[inline(never)]
	fn alloc_nogc(&mut self, layout: Layout) -> RawGc {
		self.alloc(layout, false)
	}

	fn free_buffer(&mut self, raw: RawGc) {
		if let Owner::Small(b, idx) = blocks::owner(raw) {
			block(b).mark[idx / 64] &= !(1 << (idx % 64));
			self.free(raw);
		}
	}

	#[expect(clippy::inline_always, reason = "hot allocation path of alloc_raw")]
	#[inline(always)]
	fn alloc(&mut self, layout: Layout, movable: bool) -> RawGc {
		if let Some(class) = small_class(layout) {
			if movable && self.copying {
				let size = layout.size().next_multiple_of(GRANULE);
				self.young_bytes += size;
				return self.alloc_young(size);
			}
			self.young_bytes += CLASS_SIZES[class] as usize;
			return self.alloc_small(class);
		}
		self.young_bytes += layout.size();
		let raw = alloc_large(layout);
		self.young_large.push(raw);
		raw
	}

	fn post_alloc(&mut self, _heap: &HeapInner, raw: RawGc, vtable: &'static VTable) {
		if vtable.drop.is_some()
			&& let Owner::Small(b, idx) = blocks::owner(raw)
		{
			block(b).drop[idx / 64] |= 1 << (idx % 64);
		}
	}

	fn collect(&mut self, heap: &HeapInner, full: bool) -> u64 {
		self.runs = [NO_RUN; CLASSES];
		let roots = unsafe { heap.roots_unsync() };
		let pending = unsafe { heap.pending_unsync() };
		let full = full || self.old_bytes + self.old_external >= self.old_threshold;
		#[cfg(feature = "gc-move-stress")]
		let full = {
			self.stress_gcs += 1;
			full || self.stress_gcs.is_multiple_of(2)
		};
		self.str_epoch = heap.begin_str_epoch();
		let drops = if full {
			self.full(roots, heap, pending)
		} else {
			self.minor(roots, heap, pending)
		};
		unsafe { heap.sweep_strings(!full) };
		self.runs = [NO_RUN; CLASSES];
		self.epoch = self.epoch.wrapping_add(1);
		self.enter_thread();
		drops
	}

	fn reclaim(&mut self, raw: RawGc) {
		self.free(raw);
	}

	fn teardown(&mut self, _heap: &HeapInner) {
		self.runs = [NO_RUN; CLASSES];
		self.seal_nursery_block();
		for b in std::mem::take(&mut self.nursery_used)
			.into_iter()
			.chain(std::mem::take(&mut self.nursery_free))
			.chain(std::mem::take(&mut self.old_bumps))
			.chain(std::mem::take(&mut self.quarantined_bumps))
		{
			unsafe { free_bump(b) };
		}
		self.remembered.clear();
		for b in std::mem::take(&mut self.blocks) {
			let blk = block(b);
			for w in 0..WORDS {
				let mut live = blk.alloc[w] & blk.drop[w] & !blk.quarantine[w];
				while live != 0 {
					let raw = blocks::cell(b, w * 64 + live.trailing_zeros() as usize);
					if let Some(drop) = raw.header().vtable().drop {
						unsafe { drop(raw.0) };
					}
					live &= live - 1;
				}
			}
			unsafe { free_block(b) };
		}
		for raw in std::mem::take(&mut self.old_large)
			.into_iter()
			.chain(std::mem::take(&mut self.young_large))
		{
			if let Some(drop) = raw.header().vtable().drop {
				unsafe { drop(raw.0) };
			}
			unsafe { free_large(raw) };
		}
		for raw in std::mem::take(&mut self.quarantined_large) {
			unsafe { free_large(raw) };
		}
		self.current = [None; CLASSES];
		self.available = std::array::from_fn(|_| Vec::new());
		self.young_blocks.clear();
		self.old_bytes = 0;
		self.young_bytes = 0;
	}

	fn fill_stats(&self, _heap: &HeapInner, stats: &mut Stats) {
		let mut objects = self.old_large.len() + self.young_large.len();
		let mut tracked = self
			.old_large
			.iter()
			.chain(&self.young_large)
			.filter(|raw| raw.header().vtable().drop.is_some())
			.count();
		for b in &self.blocks {
			let blk = block(*b);
			for w in 0..WORDS {
				let live = blk.alloc[w] & !blk.quarantine[w];
				objects += live.count_ones() as usize;
				tracked += (live & blk.drop[w]).count_ones() as usize;
			}
		}
		stats.live_objects = Some(objects as u64);
		stats.live_bytes = Some((self.old_bytes + self.young_bytes) as u64);
		stats.peak_live_bytes = Some(self.peak_live_bytes as u64);
		stats.full_gcs = Some(self.full_gcs);
		stats.drop_tracked = tracked;
	}
}

impl MarkSweep {
	#[expect(clippy::inline_always, reason = "nursery fast path of alloc_raw")]
	#[inline(always)]
	fn alloc_young(&mut self, size: usize) -> RawGc {
		let cur = self.nursery_cur;
		if self.nursery_end.addr().wrapping_sub(cur.addr()) >= size {
			self.nursery_cur = cur.wrapping_add(size);
			return RawGc(unsafe { NonNull::new_unchecked(cur.cast()) });
		}
		self.refill_young(size)
	}

	#[inline(never)]
	fn refill_young(&mut self, size: usize) -> RawGc {
		self.seal_nursery_block();
		let b = self.nursery_free.pop().unwrap_or_else(new_bump);
		self.nursery_used.push(b);
		self.nursery_block = Some(b);
		let base = b.as_ptr().cast::<u8>();
		let cur = base.wrapping_add(BUMP_START);
		self.nursery_cur = cur.wrapping_add(size);
		self.nursery_end = base.wrapping_add(BLOCK_SIZE);
		RawGc(unsafe { NonNull::new_unchecked(cur.cast()) })
	}

	fn seal_nursery_block(&mut self) {
		if let Some(b) = self.nursery_block.take() {
			#[allow(clippy::cast_possible_truncation)]
			let top = (self.nursery_cur.addr() - b.addr().get()) as u32;
			bump(b).top = top;
		}
		self.nursery_cur = std::ptr::null_mut();
		self.nursery_end = std::ptr::null_mut();
	}

	fn evacuate_young(&mut self, slot: NonNull<RawGc>, raw: RawGc, b: NonNull<Bump>) {
		if let Some(to) = raw.header().forwarded() {
			unsafe { *slot.as_ptr() = to };
			return;
		}
		let g = granule_of(b, raw);
		if bump(b).mark[g / 64] & (1 << (g % 64)) != 0 {
			return;
		}
		let layout = raw.layout();
		let class = small_class(layout).expect("nursery objects are small");
		let to = self.alloc_small(class);
		let Owner::Small(nb, nidx) = blocks::owner(to) else {
			unreachable!("small classes allocate in blocks")
		};
		let (nw, nbit) = (nidx / 64, 1u64 << (nidx % 64));
		let nblk = block(nb);
		nblk.fresh[nw] &= !nbit;
		nblk.mark[nw] |= nbit;
		unsafe {
			std::ptr::copy_nonoverlapping(
				raw.0.as_ptr().cast::<u8>(),
				to.0.as_ptr().cast::<u8>(),
				layout.size(),
			);
		}
		raw.header().forward_to(to);
		self.copied += CLASS_SIZES[class] as usize;
		unsafe { *slot.as_ptr() = to };
		self.worklist.push(to);
	}

	fn mark_root(&mut self, raw: RawGc) {
		if let Some(b) = young_bump(raw) {
			let g = granule_of(b, raw);
			let blk = bump(b);
			let (w, bit) = (g / 64, 1u64 << (g % 64));
			if blk.mark[w] & bit == 0 {
				blk.mark[w] |= bit;
				blk.pinned = true;
				self.worklist.push(raw);
			}
			return;
		}
		self.mark(raw);
	}

	fn finish_nursery(&mut self) -> usize {
		self.seal_nursery_block();
		let mut retained = 0;
		for b in std::mem::take(&mut self.nursery_used) {
			let blk = bump(b);
			if blk.pinned {
				blk.pinned = false;
				blk.old = true;
				if self.poison {
					Self::poison_dead_young(b);
				}
				retained += BLOCK_SIZE;
				self.old_bumps.push(b);
			} else if self.poison {
				unsafe {
					let base = b.as_ptr().cast::<u8>();
					base.add(BUMP_START)
						.write_bytes(0xDB, blk.top as usize - BUMP_START);
				}
				self.quarantined_bumps.push(b);
			} else {
				blk.mark = [0; WORDS];
				blk.top = 0;
				self.nursery_free.push(b);
			}
		}
		retained
	}

	fn poison_dead_young(b: NonNull<Bump>) {
		let blk = bump(b);
		let base = b.as_ptr().cast::<u8>();
		let mut offset = BUMP_START;
		while offset < blk.top as usize {
			let raw = RawGc(unsafe { NonNull::new_unchecked(base.add(offset).cast()) });
			let size = raw
				.header()
				.forwarded()
				.map_or_else(|| raw.layout(), RawGc::layout)
				.size()
				.next_multiple_of(GRANULE);
			let g = offset / GRANULE;
			if blk.mark[g / 64] & (1 << (g % 64)) == 0 {
				Self::poison_cell(raw, size);
			}
			offset += size;
		}
	}

	fn release_old_bumps(&mut self) -> usize {
		let poison = self.poison;
		let quarantined = &mut self.quarantined_bumps;
		self.old_bumps.retain(|b| {
			if bump(*b).mark.iter().any(|w| *w != 0) {
				return true;
			}
			if poison {
				quarantined.push(*b);
			} else {
				unsafe { free_bump(*b) };
			}
			false
		});
		self.old_bumps.len() * BLOCK_SIZE
	}

	#[expect(clippy::inline_always, reason = "bump fast path of alloc_raw")]
	#[inline(always)]
	fn alloc_small(&mut self, class: usize) -> RawGc {
		let run = &mut self.runs[class];
		if run.left != 0 {
			run.left -= 1;
			let raw = run.next;
			run.next = raw.wrapping_add(CLASS_SIZES[class] as usize);
			return RawGc(unsafe { NonNull::new_unchecked(raw.cast()) });
		}
		self.refill(class)
	}

	#[inline(never)]
	fn refill(&mut self, class: usize) -> RawGc {
		if let Some(b) = self.current[class]
			&& let Some(raw) = self.take_run_from(b, class)
		{
			return raw;
		}
		loop {
			let b = if let Some(b) = self.available[class].pop() {
				block(b).available = false;
				b
			} else {
				let b = new_block(class);
				self.blocks.push(b);
				b
			};
			self.current[class] = Some(b);
			if let Some(raw) = self.take_run_from(b, class) {
				return raw;
			}
		}
	}

	fn take_run_from(&mut self, b: NonNull<Block>, class: usize) -> Option<RawGc> {
		let blk = block(b);
		let (idx, len) = blk.take_run()?;
		if !blk.young {
			blk.young = true;
			self.young_blocks.push(b);
		}
		let raw = blocks::cell(b, idx);
		self.runs[class] = Run {
			next: raw
				.0
				.as_ptr()
				.cast::<u8>()
				.wrapping_add(CLASS_SIZES[class] as usize),
			left: len - 1,
		};
		Some(raw)
	}

	fn make_available(&mut self, b: NonNull<Block>) {
		let blk = block(b);
		if !blk.available {
			blk.available = true;
			self.available[blk.class as usize].push(b);
		}
	}

	fn poison_cell(raw: RawGc, size: usize) {
		unsafe {
			let payload = raw.0.as_ptr().cast::<u8>().add(size_of::<Header>());
			payload.write_bytes(0xDB, size - size_of::<Header>());
		}
		raw.header().set_vtable(&POISONED);
	}

	fn free(&mut self, raw: RawGc) {
		match blocks::owner(raw) {
			Owner::Small(b, idx) => {
				let blk = block(b);
				let (w, bit) = (idx / 64, 1u64 << (idx % 64));
				blk.drop[w] &= !bit;
				if self.poison {
					Self::poison_cell(raw, blk.cell_size as usize);
					blk.quarantine[w] |= bit;
				} else {
					blk.alloc[w] &= !bit;
					#[allow(clippy::cast_possible_truncation)]
					let w = w as u32;
					blk.cursor = blk.cursor.min(w);
					self.make_available(b);
				}
			}
			Owner::Large => {
				if self.poison {
					Self::poison_cell(raw, raw.layout().size());
					self.quarantined_large.push(raw);
				} else {
					unsafe { free_large(raw) };
				}
			}
			Owner::Bump => unreachable!("nursery objects are never freed individually"),
		}
	}

	fn mark(&mut self, raw: RawGc) {
		if unsafe { blocks::mark(raw) } {
			self.worklist.push(raw);
		}
	}

	#[inline]
	fn visit_slot(&mut self, slot: NonNull<RawGc>) {
		let raw = unsafe { *slot.as_ptr() };
		if let Some(b) = young_bump(raw) {
			self.evacuate_young(slot, raw, b);
			return;
		}
		#[cfg(feature = "gc-move-stress")]
		if self.evacuating {
			self.evacuate(slot);
			return;
		}
		self.mark(raw);
	}

	#[cfg(feature = "gc-move-stress")]
	fn evacuate(&mut self, slot: NonNull<RawGc>) {
		let raw = unsafe { *slot.as_ptr() };
		if let Some(to) = raw.header().forwarded() {
			unsafe { *slot.as_ptr() = to };
			return;
		}
		let Owner::Small(b, idx) = blocks::owner(raw) else {
			self.mark(raw);
			return;
		};
		let blk = block(b);
		let (w, bit) = (idx / 64, 1u64 << (idx % 64));
		if blk.mark[w] & bit != 0 {
			return;
		}
		if blk.alloc[w] & blk.quarantine[w] & bit != 0 || raw.header().vtable().non_moving {
			self.mark(raw);
			return;
		}
		let size = blk.cell_size as usize;
		let class = blk.class as usize;
		let has_drop = blk.drop[w] & bit != 0;
		let to = self.alloc_small(class);
		let Owner::Small(nb, nidx) = blocks::owner(to) else {
			unreachable!("small classes allocate in blocks")
		};
		let (nw, nbit) = (nidx / 64, 1u64 << (nidx % 64));
		let nblk = block(nb);
		nblk.fresh[nw] &= !nbit;
		nblk.mark[nw] |= nbit;
		if has_drop {
			block(b).drop[w] &= !bit;
			nblk.drop[nw] |= nbit;
		}
		unsafe {
			std::ptr::copy_nonoverlapping(
				raw.0.as_ptr().cast::<u8>(),
				to.0.as_ptr().cast::<u8>(),
				size,
			);
		}
		raw.header().forward_to(to);
		self.copied += size;
		unsafe { *slot.as_ptr() = to };
		self.worklist.push(to);
	}

	fn mark_roots(&mut self, roots: &[RawGc], heap: &HeapInner) {
		for raw in roots {
			self.mark_root(*raw);
		}
		heap.globals().for_each(|raw| self.mark_root(raw));
	}

	fn drain_worklist(&mut self) -> usize {
		let mut slots = std::mem::take(&mut self.slots);
		let mut external = 0;
		while let Some(raw) = self.worklist.pop() {
			let Some(trace) = raw.header().vtable().trace else {
				continue;
			};
			let mut visitor = Visitor {
				slots: &mut slots,
				external: 0,
				epoch: self.str_epoch,
			};
			unsafe { trace(raw.0, &mut visitor) };
			external += visitor.external;
			for slot in slots.drain(..) {
				self.visit_slot(slot);
			}
		}
		self.slots = slots;
		external
	}

	fn sweep_block(
		&mut self,
		b: NonNull<Block>,
		minor: bool,
		pending: &mut Vec<RawGc>,
		drops: &mut u64,
	) -> usize {
		let size = block(b).cell_size as usize;
		let mut survived = 0;
		let mut freed = false;
		for w in 0..WORDS {
			let blk = block(b);
			let candidates = if minor {
				blk.fresh[w]
			} else {
				blk.alloc[w] & !blk.quarantine[w]
			};
			blk.fresh[w] = 0;
			if candidates == 0 {
				continue;
			}
			survived += (candidates & blk.mark[w]).count_ones() as usize;
			let dead = candidates & !blk.mark[w];
			if dead == 0 {
				continue;
			}
			let mut with_drop = dead & blk.drop[w];
			let mut plain = dead & !blk.drop[w];
			if self.poison {
				while plain != 0 {
					let raw = blocks::cell(b, w * 64 + plain.trailing_zeros() as usize);
					Self::poison_cell(raw, size);
					blk.quarantine[w] |= plain & plain.wrapping_neg();
					plain &= plain - 1;
				}
			} else if plain != 0 {
				blk.alloc[w] &= !plain;
				freed = true;
			}
			while with_drop != 0 {
				let raw = blocks::cell(b, w * 64 + with_drop.trailing_zeros() as usize);
				let vtable = raw.header().vtable();
				if vtable.send_drop {
					if let Some(drop) = vtable.drop {
						unsafe { drop(raw.0) };
					}
					*drops += 1;
					self.free(raw);
				} else {
					block(b).drop[w] &= !(with_drop & with_drop.wrapping_neg());
					pending.push(raw);
				}
				with_drop &= with_drop - 1;
			}
		}
		if freed {
			block(b).cursor = 0;
			self.make_available(b);
		}
		survived * size
	}

	fn sweep_large(
		&mut self,
		raw: RawGc,
		pending: &mut Vec<RawGc>,
		drops: &mut u64,
	) -> Option<usize> {
		if unsafe { large_marked(raw) } {
			return Some(raw.layout().size());
		}
		let vtable = raw.header().vtable();
		match vtable.drop {
			Some(drop) if vtable.send_drop => {
				unsafe { drop(raw.0) };
				*drops += 1;
				self.free(raw);
			}
			Some(_) => pending.push(raw),
			None => self.free(raw),
		}
		None
	}

	fn minor(&mut self, roots: &[RawGc], heap: &HeapInner, pending: &mut Vec<RawGc>) -> u64 {
		self.mark_roots(roots, heap);
		#[cfg(feature = "gc-move-stress")]
		{
			self.evacuating = true;
		}
		let mut remembered = std::mem::take(&mut self.remembered);
		let mut slots = std::mem::take(&mut self.slots);
		for cell in remembered.drain(..) {
			unsafe {
				cell.trace(&mut Visitor {
					slots: &mut slots,
					external: 0,
					epoch: self.str_epoch,
				});
			}
			for slot in slots.drain(..) {
				self.visit_slot(slot);
			}
		}
		self.remembered = remembered;
		self.slots = slots;
		let external = self.drain_worklist();
		#[cfg(feature = "gc-move-stress")]
		{
			self.evacuating = false;
		}

		let mut drops = 0;
		let retained = self.finish_nursery();
		let mut promoted = 0;
		for b in std::mem::take(&mut self.young_blocks) {
			block(b).young = false;
			promoted += self.sweep_block(b, true, pending, &mut drops);
		}
		for raw in std::mem::take(&mut self.young_large) {
			if let Some(size) = self.sweep_large(raw, pending, &mut drops) {
				promoted += size;
				self.old_large.push(raw);
			}
		}
		promoted += std::mem::take(&mut self.copied);
		if promoted * 5 > self.young_bytes * 2 {
			self.copying = false;
		} else if promoted * 5 < self.young_bytes {
			self.copying = true;
		}
		promoted += retained;
		if promoted * 2 > self.young_bytes {
			self.nursery = (self.nursery * 2).min(self.nursery_cap);
		} else if promoted * 8 < self.young_bytes {
			self.nursery = (self.nursery / 2).max(self.min_nursery);
		}
		self.old_bytes += promoted;
		self.old_external += external;
		self.young_bytes = 0;
		self.peak_live_bytes = self.peak_live_bytes.max(self.old_bytes);
		drops
	}

	fn full(&mut self, roots: &[RawGc], heap: &HeapInner, pending: &mut Vec<RawGc>) -> u64 {
		let before = self.old_bytes + self.young_bytes;
		self.remembered.clear();
		for b in &self.blocks {
			block(*b).mark = [0; WORDS];
		}
		for raw in self.old_large.iter().chain(&self.young_large) {
			unsafe { unmark_large(*raw) };
		}
		for b in &self.old_bumps {
			bump(*b).mark = [0; WORDS];
		}
		self.mark_roots(roots, heap);
		#[cfg(feature = "gc-move-stress")]
		{
			self.evacuating = true;
		}
		let external = self.drain_worklist();
		#[cfg(feature = "gc-move-stress")]
		{
			self.evacuating = false;
		}
		self.copied = 0;

		let mut drops = 0;
		let mut live = self.finish_nursery();
		live += self.release_old_bumps();
		self.young_blocks.clear();
		for b in self.blocks.clone() {
			block(b).young = false;
			live += self.sweep_block(b, false, pending, &mut drops);
		}
		let large = std::mem::take(&mut self.old_large)
			.into_iter()
			.chain(std::mem::take(&mut self.young_large))
			.collect::<Vec<_>>();
		for raw in large {
			if let Some(size) = self.sweep_large(raw, pending, &mut drops) {
				live += size;
				self.old_large.push(raw);
			}
		}
		self.release_empty_blocks();

		self.old_bytes = live;
		self.old_external = external;
		self.young_bytes = 0;
		self.full_gcs += 1;
		self.peak_live_bytes = self.peak_live_bytes.max(live);
		#[allow(
			clippy::cast_precision_loss,
			clippy::cast_possible_truncation,
			clippy::cast_sign_loss
		)]
		let grown = ((live + external) as f64 * self.growth) as usize;
		self.nursery_cap = grown.max(self.min_heap);
		self.old_threshold = if live * 2 > before {
			grown.saturating_mul(2)
		} else {
			grown
		}
		.max(self.min_heap);
		drops
	}

	fn release_empty_blocks(&mut self) {
		if self.poison {
			return;
		}
		let current = self.current;
		self.blocks.retain(|b| {
			let blk = block(*b);
			if blk.is_empty() && current[blk.class as usize] != Some(*b) {
				unsafe { free_block(*b) };
				false
			} else {
				true
			}
		});
		for list in &mut self.available {
			list.clear();
		}
		for b in self.blocks.clone() {
			let blk = block(b);
			blk.available = false;
			if blk.has_free() {
				self.make_available(b);
			}
		}
	}
}
