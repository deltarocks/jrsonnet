use std::{
	cell::Cell,
	fmt,
	marker::PhantomData,
	mem::{self, ManuallyDrop},
	ops::Deref,
	ptr::NonNull,
	slice,
};

use crate::{
	buffer::{self, GcAlloc},
	gcbox::RawGc,
	root::{RootClone, Rootable},
	scope::Scope,
	trace::{SendDrop, Trace, Visitor},
};

pub struct GcSlice<T> {
	buf: Cell<Option<RawGc>>,
	_marker: PhantomData<T>,
}

unsafe impl<T> SendDrop for GcSlice<T> {}

impl<T> GcSlice<T> {
	const fn check() {
		assert!(
			!mem::needs_drop::<T>(),
			"gc slice elements must not need drop"
		);
		assert!(
			size_of::<T>() != 0,
			"gc slice elements must not be zero-sized"
		);
		assert!(
			align_of::<T>() <= buffer::ALIGN,
			"gc slice elements are over-aligned"
		);
	}

	const fn empty() -> Self {
		Self {
			buf: Cell::new(None),
			_marker: PhantomData,
		}
	}

	unsafe fn from_heap_iter(items: impl ExactSizeIterator<Item = T>) -> Self {
		const { Self::check() };
		let len = items.len();
		if len == 0 {
			return Self::empty();
		}
		let raw = buffer::alloc(len * size_of::<T>());
		let data = buffer::data(raw).cast::<T>();
		let mut written = 0;
		for item in items.take(len) {
			unsafe { data.add(written).write(item) };
			written += 1;
		}
		assert_eq!(written, len, "iterator reported a wrong length");
		Self {
			buf: Cell::new(Some(raw)),
			_marker: PhantomData,
		}
	}

	pub(crate) fn from_vec(vec: Vec<T, GcAlloc>) -> Self {
		const { Self::check() };
		let mut vec = ManuallyDrop::new(vec);
		let len = vec.len();
		let Some(raw) = vec.allocator().buf().filter(|_| len != 0) else {
			return Self::empty();
		};
		assert_eq!(
			buffer::data(raw).cast::<T>().as_ptr(),
			vec.as_mut_ptr(),
			"gc vec buffer is not tracked by its allocator"
		);
		unsafe { buffer::shrink(raw, len * size_of::<T>()) };
		Self {
			buf: Cell::new(Some(raw)),
			_marker: PhantomData,
		}
	}

	fn as_slice(&self) -> &[T] {
		match self.buf.get() {
			None => &[],
			Some(raw) => unsafe {
				slice::from_raw_parts(
					buffer::data(raw).cast::<T>().as_ptr(),
					buffer::size(raw) / size_of::<T>(),
				)
			},
		}
	}
}

impl<T> Deref for GcSlice<T> {
	type Target = [T];
	fn deref(&self) -> &[T] {
		self.as_slice()
	}
}

unsafe impl<T: Trace> Trace for GcSlice<T> {
	const NEEDS_TRACE: bool = true;
	const HAS_CELLS: bool = T::HAS_CELLS;
	fn trace(&self, visitor: &mut Visitor<'_>) {
		if self.buf.get().is_some() {
			visitor.visit_raw(NonNull::from(&self.buf).cast());
		}
		if T::NEEDS_TRACE {
			for v in self.as_slice() {
				v.trace(visitor);
			}
		}
	}
}

unsafe impl<T: Rootable> Rootable for GcSlice<T> {
	type Rooted<'s> = Vec<T::Rooted<'s>>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		unsafe { Self::from_heap_iter(rooted.into_iter().map(|v| T::unroot(v))) }
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		Vec::<T>::visit_locals(rooted, f);
	}
}

impl<T: RootClone> RootClone for GcSlice<T> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		self.iter().map(|v| v.root(scope)).collect()
	}
	unsafe fn copy_unrooted(&self) -> Self {
		unsafe { Self::from_heap_iter(self.iter().map(|v| v.copy_unrooted())) }
	}
}

impl<T: fmt::Debug> fmt::Debug for GcSlice<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_list().entries(self.iter()).finish()
	}
}
