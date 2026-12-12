use std::{
	alloc::{Layout, alloc, dealloc, handle_alloc_error},
	ptr::NonNull,
};

use crate::gcbox::{Header, RawGc};

pub(crate) const BLOCK_SIZE: usize = 1 << 15;
pub(crate) const GRANULE: usize = 16;
pub(crate) const WORDS: usize = BLOCK_SIZE / GRANULE / 64;
pub(crate) const MAX_SMALL: usize = 4096;
pub(crate) const CLASS_SIZES: [u32; 26] = [
	16, 32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 640, 768, 896, 1024,
	1280, 1536, 2048, 2560, 3072, 4096,
];
pub(crate) const CLASSES: usize = CLASS_SIZES.len();
const LARGE_OFFSET: usize = 64;

const BLOCK_LAYOUT: Layout = match Layout::from_size_align(BLOCK_SIZE, BLOCK_SIZE) {
	Ok(layout) => layout,
	Err(_) => panic!("invalid block layout"),
};

#[allow(clippy::cast_possible_truncation)]
const CLASS_OF_GRANULES: [u8; MAX_SMALL / GRANULE + 1] = {
	let mut table = [0u8; MAX_SMALL / GRANULE + 1];
	let mut granules = 0;
	while granules < table.len() {
		let mut class = 0;
		while (CLASS_SIZES[class] as usize) < granules * GRANULE {
			class += 1;
		}
		table[granules] = class as u8;
		granules += 1;
	}
	table
};

pub(crate) fn small_class(layout: Layout) -> Option<usize> {
	(layout.size() <= MAX_SMALL && layout.align() <= GRANULE)
		.then(|| CLASS_OF_GRANULES[layout.size().div_ceil(GRANULE)] as usize)
}

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
	Small,
	Large,
	Bump,
}

#[repr(C)]
pub(crate) struct Bump {
	kind: Kind,
	pub(crate) old: bool,
	pub(crate) pinned: bool,
	pub(crate) top: u32,
	pub(crate) mark: [u64; WORDS],
}

pub(crate) const BUMP_START: usize = size_of::<Bump>().next_multiple_of(GRANULE);

pub(crate) fn new_bump() -> NonNull<Bump> {
	let ptr = unsafe { alloc(BLOCK_LAYOUT) };
	let Some(ptr) = NonNull::new(ptr) else {
		handle_alloc_error(BLOCK_LAYOUT)
	};
	let block = ptr.cast::<Bump>();
	unsafe {
		block.write(Bump {
			kind: Kind::Bump,
			old: false,
			pinned: false,
			top: 0,
			mark: [0; WORDS],
		});
	}
	block
}

pub(crate) unsafe fn free_bump(block: NonNull<Bump>) {
	unsafe { dealloc(block.as_ptr().cast(), BLOCK_LAYOUT) };
}

#[inline]
pub(crate) fn young_bump(raw: RawGc) -> Option<NonNull<Bump>> {
	let base = base_of(raw);
	(unsafe { *base.as_ptr() } == Kind::Bump)
		.then(|| base.cast::<Bump>())
		.filter(|b| !unsafe { (*b.as_ptr()).old })
}

#[inline]
pub(crate) fn granule_of(block: NonNull<Bump>, raw: RawGc) -> usize {
	(raw.0.addr().get() - block.addr().get()) / GRANULE
}

#[repr(C)]
pub(crate) struct Block {
	kind: Kind,
	pub(crate) young: bool,
	pub(crate) available: bool,
	pub(crate) class: u8,
	pub(crate) cell_size: u32,
	magic: u32,
	pub(crate) cursor: u32,
	pub(crate) alloc: [u64; WORDS],
	pub(crate) mark: [u64; WORDS],
	pub(crate) drop: [u64; WORDS],
	pub(crate) fresh: [u64; WORDS],
	pub(crate) quarantine: [u64; WORDS],
}

#[repr(C)]
struct Large {
	kind: Kind,
	marked: bool,
	layout: Layout,
}

const FIRST_CELL: usize = size_of::<Block>().next_multiple_of(GRANULE);

#[allow(clippy::cast_possible_truncation)]
pub(crate) fn new_block(class: usize) -> NonNull<Block> {
	let ptr = unsafe { alloc(BLOCK_LAYOUT) };
	let Some(ptr) = NonNull::new(ptr) else {
		handle_alloc_error(BLOCK_LAYOUT)
	};
	let block = ptr.cast::<Block>();
	let cell_size = CLASS_SIZES[class];
	let cells = (BLOCK_SIZE - FIRST_CELL) / cell_size as usize;
	let mut padding = [0; WORDS];
	for (w, word) in padding.iter_mut().enumerate() {
		let start = w * 64;
		if start >= cells {
			*word = u64::MAX;
		} else if start + 64 > cells {
			*word = u64::MAX << (cells - start);
		}
	}
	unsafe {
		block.write(Block {
			kind: Kind::Small,
			young: false,
			available: false,
			class: class as u8,
			cell_size,
			magic: (u32::MAX / cell_size) + 1,
			cursor: 0,
			alloc: padding,
			mark: [0; WORDS],
			drop: [0; WORDS],
			fresh: [0; WORDS],
			quarantine: padding,
		});
	}
	block
}

pub(crate) unsafe fn free_block(block: NonNull<Block>) {
	unsafe { dealloc(block.as_ptr().cast(), BLOCK_LAYOUT) };
}

impl Block {
	pub(crate) fn take_run(&mut self) -> Option<(usize, u32)> {
		while (self.cursor as usize) < WORDS {
			let w = self.cursor as usize;
			let free = !self.alloc[w];
			if free != 0 {
				let low = free.trailing_zeros();
				let len = (free >> low).trailing_ones();
				let mask = (u64::MAX >> (64 - len)) << low;
				self.alloc[w] |= mask;
				self.fresh[w] |= mask;
				return Some((w * 64 + low as usize, len));
			}
			self.cursor += 1;
		}
		None
	}

	pub(crate) fn is_empty(&self) -> bool {
		self.alloc == self.quarantine
	}

	pub(crate) fn has_free(&self) -> bool {
		self.alloc.iter().any(|w| *w != u64::MAX)
	}
}

pub(crate) fn cell(block: NonNull<Block>, idx: usize) -> RawGc {
	let size = unsafe { (*block.as_ptr()).cell_size } as usize;
	RawGc(unsafe {
		block
			.cast::<u8>()
			.add(FIRST_CELL + idx * size)
			.cast::<Header>()
	})
}

fn base_of(raw: RawGc) -> NonNull<Kind> {
	raw.0
		.map_addr(|a| {
			std::num::NonZero::new(a.get() & !(BLOCK_SIZE - 1)).expect("gc object in null block")
		})
		.cast()
}

#[inline]
unsafe fn index_of(block: *const Block, raw: RawGc) -> usize {
	let offset = (raw.0.addr().get() - block.addr() - FIRST_CELL) as u64;
	let magic = u64::from(unsafe { (*block).magic });
	((offset * magic) >> 32) as usize
}

pub(crate) enum Owner {
	Small(NonNull<Block>, usize),
	Large,
	Bump,
}

pub(crate) fn owner(raw: RawGc) -> Owner {
	let base = base_of(raw);
	match unsafe { *base.as_ptr() } {
		Kind::Small => {
			let block = base.cast::<Block>();
			Owner::Small(block, unsafe { index_of(block.as_ptr(), raw) })
		}
		Kind::Large => Owner::Large,
		Kind::Bump => Owner::Bump,
	}
}

pub(crate) unsafe fn mark(raw: RawGc) -> bool {
	let base = base_of(raw);
	unsafe {
		match *base.as_ptr() {
			Kind::Small => {
				let block = base.cast::<Block>().as_ptr();
				let idx = index_of(block, raw);
				let word = &mut (*block).mark[idx / 64];
				let bit = 1 << (idx % 64);
				let fresh = *word & bit == 0;
				*word |= bit;
				fresh
			}
			Kind::Large => {
				let large = base.cast::<Large>().as_ptr();
				let fresh = !(*large).marked;
				(*large).marked = true;
				fresh
			}
			Kind::Bump => {
				let block = base.cast::<Bump>();
				let idx = granule_of(block, raw);
				let word = &mut (*block.as_ptr()).mark[idx / 64];
				let bit = 1 << (idx % 64);
				let fresh = *word & bit == 0;
				*word |= bit;
				fresh
			}
		}
	}
}

pub(crate) fn alloc_large(layout: Layout) -> RawGc {
	let offset = LARGE_OFFSET.max(layout.align());
	let full = Layout::from_size_align(offset + layout.size(), BLOCK_SIZE)
		.expect("large gc object layout overflow");
	let ptr = unsafe { alloc(full) };
	let Some(ptr) = NonNull::new(ptr) else {
		handle_alloc_error(full)
	};
	unsafe {
		ptr.cast::<Large>().write(Large {
			kind: Kind::Large,
			marked: false,
			layout: full,
		});
		RawGc(ptr.add(offset).cast())
	}
}

pub(crate) unsafe fn large_marked(raw: RawGc) -> bool {
	unsafe { (*base_of(raw).cast::<Large>().as_ptr()).marked }
}

pub(crate) unsafe fn unmark_large(raw: RawGc) {
	unsafe { (*base_of(raw).cast::<Large>().as_ptr()).marked = false };
}

pub(crate) unsafe fn free_large(raw: RawGc) {
	let base = base_of(raw).cast::<Large>();
	unsafe {
		let layout = (*base.as_ptr()).layout;
		dealloc(base.as_ptr().cast(), layout);
	}
}
