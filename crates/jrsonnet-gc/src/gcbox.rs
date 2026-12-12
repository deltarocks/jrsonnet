use std::{alloc::Layout, any::TypeId, cell::Cell, mem, ptr::NonNull};

use crate::trace::{DropKind, Trace, Visitor};

pub(crate) type TraceFn = unsafe fn(NonNull<Header>, &mut Visitor<'_>);
pub(crate) type DropFn = unsafe fn(NonNull<Header>);
pub(crate) type SizeFn = unsafe fn(NonNull<Header>) -> Layout;

#[derive(Clone, Copy)]
pub(crate) struct VTable {
	pub(crate) layout: Layout,
	pub(crate) trace: Option<TraceFn>,
	pub(crate) drop: Option<DropFn>,
	pub(crate) send_drop: bool,
	pub(crate) name: fn() -> &'static str,
	pub(crate) dyn_size: Option<SizeFn>,
	pub(crate) non_moving: bool,
}

impl VTable {
	pub(crate) const fn pinned(&self) -> bool {
		self.non_moving || self.drop.is_some()
	}
}

#[doc(hidden)]
#[repr(C)]
pub struct DynVTable<D: ?Sized> {
	base: VTable,
	cast: unsafe fn(RawGc) -> *const D,
	type_id: fn() -> TypeId,
}

impl<D: ?Sized> DynVTable<D> {
	pub(crate) const fn header_ptr(&'static self) -> *const VTable {
		std::ptr::from_ref(self).cast()
	}
}

#[diagnostic::on_unimplemented(
	message = "`{Self}` can't be pointed to by gc pointers",
	note = "sized types need `#[derive(Trace)]` or `#[derive(Leaf)]`, trait objects need `gc_dyn!`"
)]
/// Type which can be pointed to by gc pointers.
///
/// Implemented for every sized [`Trace`] type, for the trait objects
/// registered using [`gc_dyn!`](crate::gc_dyn), and for
/// [`InlineSlots`](crate::InlineSlots).
///
/// # Safety
///
/// Not intended to be implemented manually.
pub unsafe trait GcPointee: 'static {
	#[doc(hidden)]
	unsafe fn value_ptr(raw: RawGc) -> *const Self;
}

unsafe impl<T: Trace> GcPointee for T {
	#[inline]
	unsafe fn value_ptr(raw: RawGc) -> *const Self {
		unsafe { &raw const (*raw.cast::<T>().as_ptr()).value }
	}
}

#[diagnostic::on_unimplemented(
	message = "`{Self}` is not a gc trait object",
	note = "register it with `gc_dyn!({Self})`"
)]
/// Trait object type, which is registered using [`gc_dyn!`](crate::gc_dyn).
///
/// # Safety
///
/// Not intended to be implemented manually.
pub unsafe trait DynPointee: GcPointee {}

#[diagnostic::on_unimplemented(
	message = "`{Self}` is not a gc trait object",
	note = "register it with `gc_dyn!({Self})`"
)]
/// Trait object type, which the gc type `T` can be allocated as, see
/// [`Scope::alloc_dyn`](crate::Scope::alloc_dyn).
///
/// # Safety
///
/// Not intended to be implemented manually, use [`gc_dyn!`](crate::gc_dyn).
pub unsafe trait DynCoerce<T: Trace>: DynPointee {
	#[doc(hidden)]
	const VTABLE: &'static DynVTable<Self>;
}

impl RawGc {
	pub(crate) unsafe fn dyn_vtable<D: ?Sized + DynPointee>(self) -> &'static DynVTable<D> {
		debug_assert!(
			(self.header().vtable().name)() != "<freed>",
			"use of a freed gc object"
		);
		unsafe { &*self.header().vtable_ptr().cast::<DynVTable<D>>() }
	}

	pub(crate) unsafe fn is_type<D: ?Sized + DynPointee, T: Trace>(self) -> bool {
		(unsafe { self.dyn_vtable::<D>() }.type_id)() == TypeId::of::<T>()
	}
}

#[doc(hidden)]
pub mod __private {
	use super::{DynPointee, DynVTable, HasVTable, RawGc};
	use crate::trace::Trace;

	pub const fn dyn_vtable<T: Trace, D: ?Sized>(
		cast: unsafe fn(RawGc) -> *const D,
	) -> DynVTable<D> {
		DynVTable {
			base: *<T as HasVTable>::VTABLE,
			cast,
			type_id: std::any::TypeId::of::<T>,
		}
	}

	#[inline]
	pub unsafe fn value_ptr<T: Trace>(raw: RawGc) -> *const T {
		unsafe { &raw const (*raw.cast::<T>().as_ptr()).value }
	}

	#[inline]
	pub unsafe fn dyn_value_ptr<D: ?Sized + DynPointee>(raw: RawGc) -> *const D {
		unsafe { (raw.dyn_vtable::<D>().cast)(raw) }
	}
}

/// Registers a trait object type as a target of gc pointers.
///
/// After `gc_dyn!(dyn Trait)`, any gc type implementing `Trait` can be
/// allocated as `dyn Trait` using [`Scope::alloc_dyn`], resulting in
/// `Local<dyn Trait>`/`Member<dyn Trait>`. The trait should be `'static`.
///
/// ```
/// use jrsonnet_gc::{Leaf, Local, gc_dyn, with_scope};
///
/// trait Shape: 'static {
/// 	fn area(&self) -> u32;
/// }
/// gc_dyn!(dyn Shape);
///
/// #[derive(Leaf)]
/// struct Square(u32);
/// impl Shape for Square {
/// 	fn area(&self) -> u32 {
/// 		self.0 * self.0
/// 	}
/// }
///
/// with_scope(|s| {
/// 	let shape: Local<dyn Shape> = s.alloc_dyn(Square(3));
/// 	assert_eq!(shape.area(), 9);
/// 	assert!(shape.downcast::<Square>().is_ok());
/// });
/// ```
///
/// [`Scope::alloc_dyn`]: crate::Scope::alloc_dyn
#[macro_export]
macro_rules! gc_dyn {
	(dyn $($tr:tt)+) => {
		unsafe impl $crate::GcPointee for dyn $($tr)+ {
			#[inline]
			unsafe fn value_ptr(raw: $crate::RawGc) -> *const Self {
				unsafe { $crate::__private::dyn_value_ptr::<Self>(raw) }
			}
		}
		unsafe impl $crate::DynPointee for dyn $($tr)+ {}
		unsafe impl<__T: $($tr)+ + $crate::Trace> $crate::DynCoerce<__T> for dyn $($tr)+ {
			const VTABLE: &'static $crate::DynVTable<Self> = &$crate::__private::dyn_vtable::<__T, Self>({
				unsafe fn __cast<__T: $($tr)+ + $crate::Trace>(raw: $crate::RawGc) -> *const (dyn $($tr)+) {
					unsafe { $crate::__private::value_ptr::<__T>(raw) }
				}
				__cast::<__T>
			});
		}
	};
}

#[repr(C)]
pub(crate) struct Header {
	vtable: Cell<*const VTable>,
}

impl Header {
	pub(crate) const fn new(vtable: *const VTable) -> Self {
		Self {
			vtable: Cell::new(vtable),
		}
	}

	pub(crate) fn vtable_ptr(&self) -> *const VTable {
		self.vtable.get().map_addr(|a| a & !3)
	}

	pub(crate) fn vtable(&self) -> &'static VTable {
		unsafe { &*self.vtable_ptr() }
	}

	#[cfg(feature = "mmtk")]
	pub(crate) fn is_finalizing(&self) -> bool {
		self.vtable.get().addr() & 2 != 0
	}

	#[cfg(feature = "mmtk")]
	pub(crate) fn set_finalizing(&self) {
		let v = self.vtable.get();
		self.vtable.set(v.map_addr(|a| a | 2));
	}

	#[cfg(not(feature = "mmtk"))]
	pub(crate) fn set_vtable(&self, vtable: &'static VTable) {
		self.vtable.set(vtable);
	}

	#[cfg(not(feature = "mmtk"))]
	pub(crate) fn forwarded(&self) -> Option<RawGc> {
		let v = self.vtable.get();
		(v.addr() & 1 != 0).then(|| {
			RawGc(unsafe { NonNull::new_unchecked(v.map_addr(|a| a & !1).cast_mut().cast()) })
		})
	}

	#[cfg(not(feature = "mmtk"))]
	pub(crate) fn forward_to(&self, to: RawGc) {
		self.vtable.set(
			to.0.as_ptr()
				.cast_const()
				.cast::<VTable>()
				.map_addr(|a| a | 1),
		);
	}
}

#[repr(C)]
pub(crate) struct GcBox<T: ?Sized> {
	pub(crate) header: Header,
	pub(crate) value: T,
}

/// Untyped pointer to a gc object.
///
/// Opaque, it is only passed around by the implementations of
/// [`Rootable::visit_locals`](crate::Rootable::visit_locals).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(transparent)]
pub struct RawGc(pub(crate) NonNull<Header>);

impl RawGc {
	pub(crate) fn header(&self) -> &Header {
		unsafe { self.0.as_ref() }
	}

	pub(crate) const fn cast<T>(self) -> NonNull<GcBox<T>> {
		self.0.cast()
	}

	#[cfg(feature = "gc-move-stress")]
	pub(crate) fn assert_live(self) {
		let header = self.header();
		assert!(
			header.vtable.get().addr() & 1 == 0,
			"gc pointer to a moved object at {:p}: missing root or untraced slot",
			self.0
		);
		assert!(
			(header.vtable().name)() != "<freed>",
			"gc pointer to a freed object at {:p}",
			self.0
		);
	}

	pub(crate) fn layout(self) -> Layout {
		let vtable = self.header().vtable();
		vtable
			.dyn_size
			.map_or(vtable.layout, |size| unsafe { size(self.0) })
	}
}

pub(crate) trait HasVTable {
	const VTABLE: &'static VTable;
}

impl<T: Trace> HasVTable for T {
	const VTABLE: &'static VTable = &VTable {
		layout: Layout::new::<GcBox<T>>(),
		trace: if T::NEEDS_TRACE {
			Some(trace_box::<T>)
		} else {
			None
		},
		drop: if mem::needs_drop::<T>() {
			assert!(
				!matches!(T::DROP, DropKind::None),
				"gc type has drop glue but is declared #[gc(drop = none)]"
			);
			Some(drop_box::<T>)
		} else {
			None
		},
		send_drop: matches!(T::DROP, DropKind::Send),
		name: std::any::type_name::<T>,
		dyn_size: None,
		non_moving: T::NON_MOVING,
	};
}

unsafe fn trace_box<T: Trace>(ptr: NonNull<Header>, visitor: &mut Visitor<'_>) {
	let gc_box = unsafe { ptr.cast::<GcBox<T>>().as_ref() };
	gc_box.value.trace(visitor);
}

unsafe fn drop_box<T>(ptr: NonNull<Header>) {
	unsafe {
		std::ptr::drop_in_place(&raw mut (*ptr.cast::<GcBox<T>>().as_ptr()).value);
	}
}
