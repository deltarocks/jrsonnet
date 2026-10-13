use std::{
	hash::{Hash, Hasher},
	sync::atomic::Ordering,
};

use mmtk::{
	util::{Address, ObjectReference},
	vm::slot::{MemorySlice, SimpleSlot},
};

use super::{HEAP_GENERATION, heap_inner};
use crate::{barrier::RememberedCell, trace::Visitor};

#[derive(Clone, Copy, Debug)]
pub(crate) struct CellSlice {
	pub(crate) cell: RememberedCell,
	pub(crate) generation: u64,
}

unsafe impl Send for CellSlice {}

impl PartialEq for CellSlice {
	fn eq(&self, other: &Self) -> bool {
		self.cell.cell == other.cell.cell && self.generation == other.generation
	}
}

impl Eq for CellSlice {}

impl Hash for CellSlice {
	fn hash<H: Hasher>(&self, state: &mut H) {
		self.cell.cell.hash(state);
		self.generation.hash(state);
	}
}

impl MemorySlice for CellSlice {
	type SlotType = SimpleSlot;
	type SlotIterator = std::vec::IntoIter<SimpleSlot>;

	fn iter_slots(&self) -> Self::SlotIterator {
		let mut slots = Vec::new();
		if self.generation != HEAP_GENERATION.load(Ordering::Acquire) {
			return Vec::new().into_iter();
		}
		unsafe {
			self.cell.trace(&mut Visitor {
				slots: &mut slots,
				external: 0,
				epoch: heap_inner().map_or(0, crate::heap::HeapInner::str_epoch),
			});
		}
		slots
			.into_iter()
			.map(|slot| SimpleSlot::from_address(Address::from_ptr(slot.as_ptr())))
			.collect::<Vec<_>>()
			.into_iter()
	}

	fn object(&self) -> Option<ObjectReference> {
		None
	}

	fn start(&self) -> Address {
		Address::from_ptr(self.cell.cell.as_ptr())
	}

	fn bytes(&self) -> usize {
		0
	}

	fn copy(_src: &Self, _tgt: &Self) {
		unreachable!("gc cells are never copied by mmtk")
	}
}
