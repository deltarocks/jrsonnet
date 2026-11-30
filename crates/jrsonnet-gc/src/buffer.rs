use std::{alloc::Layout, cell::Cell, ptr::NonNull};

use crate::{
	gcbox::{Header, RawGc, VTable},
	thread,
	trace::Visitor,
};

#[repr(C)]
struct BufHead {
	header: Header,
	size: usize,
}

pub(crate) const ALIGN: usize = 16;
const DATA_OFFSET: usize = size_of::<BufHead>().next_multiple_of(ALIGN);

pub(crate) static VTABLE: VTable = VTable {
	layout: Layout::new::<Header>(),
	trace: None,
	drop: None,
	send_drop: true,
	name: || "gc buffer",
	dyn_size: Some(size_of_buffer),
	non_moving: true,
};

pub(crate) fn layout(size: usize) -> Layout {
	Layout::from_size_align(DATA_OFFSET + size, ALIGN).expect("gc buffer layout overflow")
}

unsafe fn size_of_buffer(ptr: NonNull<Header>) -> Layout {
	layout(unsafe { (*ptr.cast::<BufHead>().as_ptr()).size })
}

pub(crate) unsafe fn init(raw: RawGc, size: usize) {
	unsafe {
		raw.0.cast::<BufHead>().write(BufHead {
			header: Header::new(&raw const VTABLE),
			size,
		});
	}
}

pub(crate) fn data(raw: RawGc) -> NonNull<u8> {
	unsafe { raw.0.cast::<u8>().add(DATA_OFFSET) }
}

pub(crate) fn size(raw: RawGc) -> usize {
	unsafe { (*raw.0.cast::<BufHead>().as_ptr()).size }
}

pub(crate) unsafe fn shrink(raw: RawGc, size: usize) {
	let head = unsafe { &mut *raw.0.cast::<BufHead>().as_ptr() };
	assert!(size <= head.size, "gc buffer can only shrink");
	head.size = size;
}

pub(crate) fn alloc(size: usize) -> RawGc {
	let heap = thread::current_heap().expect("gc buffer allocated without an active heap");
	unsafe { heap.as_ref() }.alloc_buffer(size)
}

pub struct GcAlloc {
	buf: Cell<Option<RawGc>>,
}

impl GcAlloc {
	pub(crate) const fn new() -> Self {
		Self {
			buf: Cell::new(None),
		}
	}

	pub(crate) fn buf(&self) -> Option<RawGc> {
		self.buf.get()
	}

	pub(crate) fn trace(&self, visitor: &mut Visitor<'_>) {
		if self.buf.get().is_some() {
			visitor.visit_raw(NonNull::from(&self.buf).cast());
		}
	}

	fn alloc_buf(&self, layout: Layout) -> Option<NonNull<[u8]>> {
		assert!(
			layout.align() <= ALIGN,
			"gc buffer alignment is limited to {ALIGN}"
		);
		let heap = thread::current_heap()?;
		let raw = unsafe { heap.as_ref() }.alloc_buffer(layout.size());
		self.buf.set(Some(raw));
		Some(NonNull::slice_from_raw_parts(data(raw), layout.size()))
	}

	unsafe fn free_buf(&self, ptr: NonNull<u8>) {
		if self.buf.get().is_some_and(|raw| data(raw) == ptr) {
			self.buf.set(None);
		}
		if let Some(heap) = thread::current_heap() {
			let raw = RawGc(unsafe { ptr.sub(DATA_OFFSET) }.cast());
			unsafe { heap.as_ref() }.free_buffer(raw);
		}
	}
}

unsafe impl std::alloc::Allocator for GcAlloc {
	fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, std::alloc::AllocError> {
		self.alloc_buf(layout).ok_or(std::alloc::AllocError)
	}

	unsafe fn deallocate(&self, ptr: NonNull<u8>, _layout: Layout) {
		unsafe { self.free_buf(ptr) };
	}
}

unsafe impl allocator_api2::alloc::Allocator for GcAlloc {
	fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, allocator_api2::alloc::AllocError> {
		self.alloc_buf(layout)
			.ok_or(allocator_api2::alloc::AllocError)
	}

	unsafe fn deallocate(&self, ptr: NonNull<u8>, _layout: Layout) {
		unsafe { self.free_buf(ptr) };
	}
}
