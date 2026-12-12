use std::{cell::Cell, ptr::NonNull};

use crate::{
	backend::{Backend, BackendOps},
	thread,
	trace::{Trace, Visitor},
};

pub(crate) type CellTrace = unsafe fn(NonNull<()>, &mut Visitor<'_>);

#[derive(Clone, Copy, Debug)]
pub(crate) struct RememberedCell {
	pub(crate) cell: NonNull<()>,
	pub(crate) trace: CellTrace,
}

impl RememberedCell {
	pub(crate) unsafe fn trace(self, visitor: &mut Visitor<'_>) {
		unsafe { (self.trace)(self.cell, visitor) }
	}
}

unsafe fn trace_cell<C: Trace>(cell: NonNull<()>, visitor: &mut Visitor<'_>) {
	unsafe { cell.cast::<C>().as_ref() }.trace(visitor);
}

pub(crate) struct CellEpoch(Cell<u32>);

impl CellEpoch {
	#[inline]
	pub(crate) fn new() -> Self {
		Self(Cell::new(if Backend::GENERATIONAL {
			Backend::epoch()
		} else {
			0
		}))
	}

	#[inline]
	pub(crate) fn written<C: Trace>(&self, cell: &C) {
		self.record(cell, trace_cell::<C>);
	}

	#[inline]
	pub(crate) fn record<C: Trace + ?Sized>(&self, cell: &C, trace: CellTrace) -> bool {
		if !Backend::GENERATIONAL || !C::NEEDS_TRACE {
			return false;
		}
		let now = Backend::epoch();
		if self.0.get() == now {
			return false;
		}
		self.0.set(now);
		remember(RememberedCell {
			cell: NonNull::from(cell).cast(),
			trace,
		});
		true
	}
}

#[cold]
#[inline(never)]
fn remember(cell: RememberedCell) {
	let heap = thread::current_heap().expect("gc cell written without an active heap");
	unsafe { heap.as_ref() }.remember(cell);
}
