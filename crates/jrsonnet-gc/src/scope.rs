use std::{
	cell::Cell,
	fmt,
	marker::PhantomData,
	ops::{Deref, DerefMut},
};

use crate::{
	gcbox::{DynCoerce, DynPointee, GcBox, GcPointee, HasVTable, Header, RawGc, VTable},
	heap::{Heap, HeapInner, Stats},
	member::Member,
	root::{Rootable, relifetime},
	slots::InlineSlots,
	trace::Trace,
};

pub struct ParentRef<'b> {
	heap: &'b HeapInner,
	root: bool,
}

pub trait ScopeParent {
	fn parent_ref(&mut self) -> ParentRef<'_>;
}

impl ScopeParent for Heap {
	fn parent_ref(&mut self) -> ParentRef<'_> {
		ParentRef {
			heap: self.inner(),
			root: true,
		}
	}
}

impl ScopeParent for Scope<'_> {
	fn parent_ref(&mut self) -> ParentRef<'_> {
		ParentRef {
			heap: self.heap,
			root: false,
		}
	}
}

pub struct ScopeStorage<'b> {
	heap: &'b HeapInner,
	base: usize,
	root: bool,
	_marker: PhantomData<*const ()>,
}

impl<'b> ScopeStorage<'b> {
	pub fn new<P: ScopeParent + ?Sized>(parent: &'b mut P) -> Self {
		let parent = parent.parent_ref();
		Self::open(parent.heap, parent.root)
	}

	pub(crate) fn root(heap: &'b HeapInner) -> Self {
		Self::open(heap, true)
	}

	fn open(heap: &'b HeapInner, root: bool) -> Self {
		if root {
			heap.enter_root();
		}
		Self {
			heap,
			base: heap.roots_len(),
			root,
			_marker: PhantomData,
		}
	}

	pub fn enter(&mut self) -> Scope<'_> {
		Scope {
			heap: self.heap,
			_marker: PhantomData,
		}
	}
}

impl Drop for ScopeStorage<'_> {
	fn drop(&mut self) {
		self.heap.truncate_roots(self.base);
		if self.root {
			self.heap.exit_root();
		}
	}
}

pub struct EscapableStorage<'b, 's> {
	heap: &'s HeapInner,
	state: EscapeState,
	_parent: PhantomData<&'b mut Scope<'s>>,
}

struct EscapeState {
	base: usize,
	depth: u32,
	escaped: Cell<usize>,
}

impl<'b, 's> EscapableStorage<'b, 's> {
	pub fn new(parent: &'b mut Scope<'s>) -> Self {
		Self {
			heap: parent.heap,
			state: EscapeState {
				base: parent.heap.roots_len(),
				depth: parent.heap.depth(),
				escaped: Cell::new(0),
			},
			_parent: PhantomData,
		}
	}

	pub fn enter(&mut self) -> EscapableScope<'_, 's> {
		EscapableScope {
			scope: Scope {
				heap: self.heap,
				_marker: PhantomData,
			},
			state: &self.state,
			_parent: PhantomData,
		}
	}
}

impl Drop for EscapableStorage<'_, '_> {
	fn drop(&mut self) {
		self.heap
			.truncate_roots(self.state.base + self.state.escaped.get());
	}
}

pub struct EscapableScope<'c, 's> {
	scope: Scope<'c>,
	state: &'c EscapeState,
	_parent: PhantomData<Scope<'s>>,
}

impl<'s> EscapableScope<'_, 's> {
	pub fn escape<R: Rootable>(&self, value: R::Rooted<'_>) -> R::Rooted<'s> {
		let heap = self.scope.heap;
		let state = self.state;
		assert_eq!(
			heap.depth(),
			state.depth,
			"escape from inside a nested root scope"
		);
		R::visit_locals(&value, &mut |raw| {
			heap.escape_root(state.base + state.escaped.get(), raw);
			state.escaped.set(state.escaped.get() + 1);
		});
		unsafe { relifetime(value) }
	}
}

impl<'c> Deref for EscapableScope<'c, '_> {
	type Target = Scope<'c>;
	fn deref(&self) -> &Scope<'c> {
		&self.scope
	}
}

impl<'c> DerefMut for EscapableScope<'c, '_> {
	fn deref_mut(&mut self) -> &mut Scope<'c> {
		&mut self.scope
	}
}

impl ScopeParent for EscapableScope<'_, '_> {
	fn parent_ref(&mut self) -> ParentRef<'_> {
		ParentRef {
			heap: self.scope.heap,
			root: false,
		}
	}
}

type InvariantLocal<'s> = PhantomData<(fn(&'s ()) -> &'s (), *const ())>;

pub struct Scope<'s> {
	heap: &'s HeapInner,
	_marker: InvariantLocal<'s>,
}

#[diagnostic::on_unimplemented(
	message = "`{Self}` can't be moved into the gc heap",
	note = "derive `Trace` or `Leaf` for gc types",
	note = "for `#[derive(Trace)]` types holding gc pointers, allocate the generated rooted mirror (`FooRooted` for `Foo`, `Foo` for `HeapFoo`)"
)]
pub trait IntoHeap<'r>: Sized {
	type Heap: Rootable;
	fn into_rooted(self) -> <Self::Heap as Rootable>::Rooted<'r>;
}

impl<'s> Scope<'s> {
	pub fn alloc<'r, R: IntoHeap<'r>>(&mut self, value: R) -> Local<'s, R::Heap> {
		self.alloc_as::<R::Heap>(value.into_rooted())
	}

	pub fn alloc_as<T: Rootable>(&mut self, value: T::Rooted<'_>) -> Local<'s, T> {
		let raw = self.alloc_with::<T>(value, T::VTABLE);
		self.root_raw(raw)
	}

	pub fn alloc_dyn<'r, D, R>(&mut self, value: R) -> Local<'s, D>
	where
		R: IntoHeap<'r>,
		D: ?Sized + DynCoerce<R::Heap>,
	{
		let raw = self.alloc_with::<R::Heap>(value.into_rooted(), D::VTABLE.header_ptr());
		self.root_raw(raw)
	}

	pub unsafe fn alloc_heap<T: Trace>(&mut self, value: impl FnOnce(&Self) -> T) -> Local<'s, T> {
		let raw = unsafe { self.write_new(T::VTABLE, || value(self)) };
		self.root_raw(raw)
	}

	pub unsafe fn alloc_slots<H: Trace, T: Trace>(
		&mut self,
		len: usize,
		head: impl FnOnce(&Self) -> H,
		mut init: impl FnMut(&Self, usize) -> Option<T>,
	) -> Local<'s, InlineSlots<H, T>> {
		let vtable = InlineSlots::<H, T>::VTABLE;
		let raw = self
			.heap
			.alloc_raw(InlineSlots::<H, T>::box_layout(len), !vtable.pinned());
		let _no_gc = self.heap.no_gc();
		unsafe { InlineSlots::init(raw, vtable, len, head(self), &mut |i| init(self, i)) };
		self.heap.post_alloc(raw, vtable);
		self.root_raw(raw)
	}

	fn alloc_with<T: Rootable>(&self, value: T::Rooted<'_>, header: *const VTable) -> RawGc {
		unsafe { self.write_new(header, || T::unroot(value)) }
	}

	unsafe fn write_new<T: Trace>(
		&self,
		header: *const VTable,
		value: impl FnOnce() -> T,
	) -> RawGc {
		let vtable = unsafe { &*header };
		let raw = self.heap.alloc_raw(vtable.layout, !vtable.pinned());
		let _no_gc = self.heap.no_gc();
		unsafe {
			raw.cast::<T>().as_ptr().write(GcBox {
				header: Header::new(header),
				value: value(),
			});
		}
		self.heap.post_alloc(raw, vtable);
		raw
	}

	pub(crate) fn root_raw<T: ?Sized>(&self, raw: RawGc) -> Local<'s, T> {
		#[cfg(feature = "gc-move-stress")]
		raw.assert_live();
		self.heap.push_root(raw);
		Local {
			raw,
			_marker: PhantomData,
		}
	}

	pub fn adopt<R: Rootable>(&self, rooted: R::Rooted<'_>) -> R::Rooted<'s> {
		R::visit_locals(&rooted, &mut |raw| self.heap.push_root(raw));
		unsafe { relifetime(rooted) }
	}

	pub fn collect(&mut self) {
		self.heap.collect();
	}

	pub fn stats(&self) -> Stats {
		self.heap.stats()
	}

	pub fn roots_len(&self) -> usize {
		self.heap.roots_len()
	}

	pub(crate) const fn heap(&self) -> &'s HeapInner {
		self.heap
	}
}

pub struct Local<'s, T: ?Sized> {
	raw: RawGc,
	_marker: PhantomData<(&'s T, *const ())>,
}

impl<T: ?Sized> Local<'_, T> {
	pub(crate) const unsafe fn from_raw(raw: RawGc) -> Self {
		Self {
			raw,
			_marker: PhantomData,
		}
	}

	pub(crate) const fn raw(self) -> RawGc {
		self.raw
	}

	pub fn ptr_eq(a: Self, b: Local<'_, T>) -> bool {
		a.raw == b.raw
	}

	pub fn member_eq(a: Self, b: &Member<T>) -> bool {
		a.raw == b.raw()
	}

	pub fn addr(this: Self) -> usize {
		this.raw.0.as_ptr().addr()
	}
}

impl<'s, T: ?Sized + GcPointee> Local<'s, T> {
	pub fn into_ref(this: Self) -> &'s T {
		unsafe { &*T::value_ptr(this.raw) }
	}
}

impl<'s, D: ?Sized + DynPointee> Local<'s, D> {
	pub fn downcast<T: Trace>(self) -> Result<Local<'s, T>, Self> {
		if unsafe { self.raw.is_type::<D, T>() } {
			Ok(Local {
				raw: self.raw,
				_marker: PhantomData,
			})
		} else {
			Err(self)
		}
	}
}

impl<T: ?Sized> Clone for Local<'_, T> {
	fn clone(&self) -> Self {
		*self
	}
}
impl<T: ?Sized> Copy for Local<'_, T> {}

impl<T: ?Sized + GcPointee> Deref for Local<'_, T> {
	type Target = T;
	fn deref(&self) -> &T {
		unsafe { &*T::value_ptr(self.raw) }
	}
}

impl<T: ?Sized + GcPointee + fmt::Debug> fmt::Debug for Local<'_, T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Debug::fmt(&**self, f)
	}
}
