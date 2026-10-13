use std::{alloc::Layout, cell::Cell, ptr::NonNull};

use allocator_api2::alloc::{AllocError, Allocator};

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

const ALIGN: usize = 16;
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

fn data(raw: RawGc) -> NonNull<u8> {
	unsafe { raw.0.cast::<u8>().add(DATA_OFFSET) }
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

	pub(crate) fn trace(&self, visitor: &mut Visitor<'_>) {
		if self.buf.get().is_some() {
			visitor.visit_raw(NonNull::from(&self.buf).cast());
		}
	}
}

unsafe impl Allocator for GcAlloc {
	fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
		assert!(
			layout.align() <= ALIGN,
			"gc buffer alignment is limited to {ALIGN}"
		);
		let heap = thread::current_heap().ok_or(AllocError)?;
		let raw = unsafe { heap.as_ref() }.alloc_buffer(layout.size());
		self.buf.set(Some(raw));
		Ok(NonNull::slice_from_raw_parts(data(raw), layout.size()))
	}

	unsafe fn deallocate(&self, ptr: NonNull<u8>, _layout: Layout) {
		if self.buf.get().is_some_and(|raw| data(raw) == ptr) {
			self.buf.set(None);
		}
		if let Some(heap) = thread::current_heap() {
			let raw = RawGc(unsafe { ptr.sub(DATA_OFFSET) }.cast());
			unsafe { heap.as_ref() }.free_buffer(raw);
		}
	}
}
