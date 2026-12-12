use std::{
	alloc::Layout,
	cell::{Cell, UnsafeCell},
	fmt, mem,
	ops::Deref,
	ptr::{self, NonNull},
};

use crate::{
	barrier::CellEpoch,
	cells::AlreadySet,
	gcbox::{GcBox, GcPointee, Header, RawGc, VTable},
	root::{RootClone, Rootable},
	scope::Scope,
	trace::{DropKind, Trace, Visitor},
};

/// Gc object consisting of a header `H`, followed by a fixed number of
/// write-once slots of `T`, all in a single allocation.
///
/// The number of slots is chosen at allocation time, see
/// [`Scope::alloc_slots`]. The type is unsized, so it is only used behind gc
/// pointers: `Local<InlineSlots<H, T>>`, `Member<InlineSlots<H, T>>`. It
/// dereferences to the header.
///
/// [`Scope::alloc_slots`]: crate::Scope::alloc_slots
#[repr(C)]
pub struct InlineSlots<H, T> {
	len: usize,
	epoch: CellEpoch,
	dirty: Cell<(u32, u32)>,
	head: H,
	slots: [UnsafeCell<Option<T>>],
}

impl<H: Trace, T: Trace> InlineSlots<H, T> {
	pub(crate) const VTABLE: &'static VTable = &VTable {
		layout: Layout::new::<Header>(),
		trace: if H::NEEDS_TRACE || T::NEEDS_TRACE {
			Some(trace_slots::<H, T>)
		} else {
			None
		},
		drop: if mem::needs_drop::<H>() || mem::needs_drop::<T>() {
			assert!(
				!(mem::needs_drop::<H>() && matches!(H::DROP, DropKind::None))
					&& !(mem::needs_drop::<T>() && matches!(T::DROP, DropKind::None)),
				"gc type has drop glue but is declared #[gc(drop = none)]"
			);
			Some(drop_slots::<H, T>)
		} else {
			None
		},
		send_drop: (!mem::needs_drop::<H>() || matches!(H::DROP, DropKind::Send))
			&& (!mem::needs_drop::<T>() || matches!(T::DROP, DropKind::Send)),
		name: std::any::type_name::<Self>,
		dyn_size: Some(size_slots::<H, T>),
		non_moving: false,
	};

	pub(crate) fn box_layout(len: usize) -> Layout {
		let value = Layout::new::<usize>()
			.extend(Layout::new::<CellEpoch>())
			.and_then(|(l, _)| l.extend(Layout::new::<Cell<(u32, u32)>>()))
			.and_then(|(l, _)| l.extend(Layout::new::<H>()))
			.and_then(|(l, _)| l.extend(Layout::array::<UnsafeCell<Option<T>>>(len)?))
			.expect("inline slots layout overflow")
			.0
			.pad_to_align();
		Layout::new::<Header>()
			.extend(value)
			.expect("inline slots layout overflow")
			.0
			.pad_to_align()
	}

	fn fat_box(raw: RawGc, len: usize) -> *mut GcBox<Self> {
		ptr::slice_from_raw_parts_mut(raw.0.as_ptr().cast::<()>(), len) as *mut GcBox<Self>
	}

	unsafe fn len_of(raw: RawGc) -> usize {
		unsafe { (&raw const (*Self::fat_box(raw, 0)).value.len).read() }
	}

	pub(crate) unsafe fn init(
		raw: RawGc,
		vtable: &'static VTable,
		len: usize,
		head: H,
		init: &mut dyn FnMut(usize) -> Option<T>,
	) {
		let fat = Self::fat_box(raw, len);
		unsafe {
			(&raw mut (*fat).header).write(Header::new(vtable));
			(&raw mut (*fat).value.len).write(len);
			(&raw mut (*fat).value.epoch).write(CellEpoch::new());
			(&raw mut (*fat).value.dirty).write(Cell::new((0, 0)));
			(&raw mut (*fat).value.head).write(head);
			let slots = (&raw mut (*fat).value.slots).cast::<UnsafeCell<Option<T>>>();
			for i in 0..len {
				slots.add(i).write(UnsafeCell::new(init(i)));
			}
			debug_assert_eq!(Layout::for_value(&*fat), Self::box_layout(len));
		}
	}

	#[inline]
	fn written_at(&self, idx: usize) {
		#[allow(clippy::cast_possible_truncation)]
		let idx = idx as u32;
		if self.epoch.record(self, trace_dirty::<H, T>) {
			self.dirty.set((idx, idx + 1));
		} else {
			let (lo, hi) = self.dirty.get();
			self.dirty.set((lo.min(idx), hi.max(idx + 1)));
		}
	}
}

unsafe impl<H: Trace, T: Trace> GcPointee for InlineSlots<H, T> {
	#[inline]
	unsafe fn value_ptr(raw: RawGc) -> *const Self {
		unsafe {
			let fat = Self::fat_box(raw, Self::len_of(raw));
			&raw const (*fat).value
		}
	}
}

unsafe impl<H: Trace, T: Trace> Trace for InlineSlots<H, T> {
	const NEEDS_TRACE: bool = H::NEEDS_TRACE || T::NEEDS_TRACE;
	const HAS_CELLS: bool = H::HAS_CELLS || T::NEEDS_TRACE;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		self.head.trace(visitor);
		if T::NEEDS_TRACE {
			for slot in &self.slots {
				if let Some(v) = unsafe { &*slot.get() } {
					v.trace(visitor);
				}
			}
		}
	}
}

unsafe fn trace_slots<H: Trace, T: Trace>(ptr: NonNull<Header>, visitor: &mut Visitor<'_>) {
	unsafe { &*InlineSlots::<H, T>::value_ptr(RawGc(ptr)) }.trace(visitor);
}

unsafe fn drop_slots<H: Trace, T: Trace>(ptr: NonNull<Header>) {
	unsafe { ptr::drop_in_place(InlineSlots::<H, T>::value_ptr(RawGc(ptr)).cast_mut()) };
}

unsafe fn size_slots<H: Trace, T: Trace>(ptr: NonNull<Header>) -> Layout {
	InlineSlots::<H, T>::box_layout(unsafe { InlineSlots::<H, T>::len_of(RawGc(ptr)) })
}

unsafe fn trace_dirty<H: Trace, T: Trace>(cell: NonNull<()>, visitor: &mut Visitor<'_>) {
	let len = unsafe { cell.cast::<usize>().read() };
	let this = unsafe {
		&*(ptr::slice_from_raw_parts(cell.as_ptr().cast_const(), len) as *const InlineSlots<H, T>)
	};
	let (lo, hi) = this.dirty.get();
	let hi = (hi as usize).min(len);
	for slot in this.slots.get(lo as usize..hi).unwrap_or_default() {
		if let Some(v) = unsafe { &*slot.get() } {
			v.trace(visitor);
		}
	}
}

impl<H, T> Deref for InlineSlots<H, T> {
	type Target = H;
	fn deref(&self) -> &H {
		&self.head
	}
}

impl<H, T> InlineSlots<H, T> {
	/// Number of slots, both set and unset.
	pub fn len(&self) -> usize {
		self.slots.len()
	}

	/// Whether there are no slots.
	pub fn is_empty(&self) -> bool {
		self.slots.is_empty()
	}

	/// The header.
	pub fn head(&self) -> &H {
		&self.head
	}

	/// Borrows the heap form of the slot value, `None` if the slot is not
	/// set yet.
	///
	/// # Panics
	///
	/// If `idx` is out of bounds.
	pub fn get(&self, idx: usize) -> Option<&T> {
		unsafe { &*self.slots[idx].get() }.as_ref()
	}
}

impl<H: Trace, T: Rootable> InlineSlots<H, T> {
	/// Sets the slot value.
	///
	/// # Errors
	///
	/// If the slot is already set.
	///
	/// # Panics
	///
	/// If `idx` is out of bounds.
	pub fn set(&self, idx: usize, value: T::Rooted<'_>) -> Result<(), AlreadySet> {
		let slot = &self.slots[idx];
		if unsafe { &*slot.get() }.is_some() {
			return Err(AlreadySet);
		}
		let value = unsafe { T::unroot(value) };
		unsafe { *slot.get() = Some(value) };
		self.written_at(idx);
		Ok(())
	}
}

impl<H: Trace, T: Rootable> InlineSlots<H, T> {
	/// Sets the slot value, overwriting the value already set.
	///
	/// # Safety
	///
	/// No reference returned by [`get`](Self::get) for this slot should be
	/// alive.
	///
	/// # Panics
	///
	/// If `idx` is out of bounds.
	pub unsafe fn replace(&self, idx: usize, value: T::Rooted<'_>) {
		let slot = &self.slots[idx];
		let value = unsafe { T::unroot(value) };
		unsafe { *slot.get() = Some(value) };
		self.written_at(idx);
	}
}

impl<H, T: RootClone> InlineSlots<H, T> {
	/// Copies the slot value out, rooting it in `scope`, `None` if the slot
	/// is not set yet.
	///
	/// # Panics
	///
	/// If `idx` is out of bounds.
	pub fn get_rooted<'s>(&self, idx: usize, scope: &Scope<'s>) -> Option<T::Rooted<'s>> {
		self.get(idx).map(|v| v.root(scope))
	}
}

impl<H: fmt::Debug, T: fmt::Debug> fmt::Debug for InlineSlots<H, T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("InlineSlots")
			.field("head", &self.head)
			.field(
				"slots",
				&self
					.slots
					.iter()
					.map(|s| unsafe { &*s.get() }.as_ref())
					.collect::<Vec<_>>(),
			)
			.finish_non_exhaustive()
	}
}
