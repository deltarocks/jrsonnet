use std::{
	cell::Cell,
	fmt,
	marker::PhantomData,
	ops::{Deref, DerefMut},
};

use crate::{
	build::{Builder, Fresh},
	gcbox::{DynCoerce, DynPointee, GcBox, GcPointee, HasVTable, Header, RawGc, VTable},
	heap::{Heap, HeapInner, Stats},
	member::Member,
	root::{Rootable, relifetime},
	slots::InlineSlots,
	trace::Trace,
};

/// Opaque reference to the parent of a new scope, see [`ScopeParent`].
pub struct ParentRef<'b> {
	heap: &'b HeapInner,
	root: bool,
}

/// Something a nested scope can be opened in: a [`Heap`], a [`Scope`] or an
/// [`EscapableScope`].
///
/// The parent is mutably borrowed for as long as the child scope is alive, so
/// it is not possible to allocate in the parent in the meantime.
pub trait ScopeParent {
	/// Borrows the parent for the new scope.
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

/// Backing storage of a nested [`Scope`].
///
/// Remembers the position of the root stack at the moment of creation, and
/// unroots everything rooted after it on drop. Usually it is not used
/// directly, but through the [`scope!`](crate::scope) macro.
pub struct ScopeStorage<'b> {
	heap: &'b HeapInner,
	base: usize,
	root: bool,
	_marker: PhantomData<*const ()>,
}

impl<'b> ScopeStorage<'b> {
	/// Opens a scope nested in `parent`.
	///
	/// # Panics
	///
	/// If `parent` is a [`Heap`], and the garbage collection is in progress.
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

	/// Returns the scope handle, whose locals live as long as the borrow of
	/// this storage.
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

/// Backing storage of an [`EscapableScope`].
///
/// Same as [`ScopeStorage`], but the values passed to
/// [`EscapableScope::escape`] are kept rooted in the parent scope after the
/// storage is dropped. Usually used through
/// [`scope!(let s, parent, escapable)`](crate::scope).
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
	/// Opens an escapable scope nested in `parent`.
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

	/// Returns the scope handle, whose locals live as long as the borrow of
	/// this storage.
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

/// Nested scope, which can pass values to its parent scope.
///
/// `'c` is the lifetime of this scope, `'s` is the lifetime of the parent.
/// Dereferences to [`Scope<'c>`](Scope) for everything else.
pub struct EscapableScope<'c, 's> {
	scope: Scope<'c>,
	state: &'c EscapeState,
	_parent: PhantomData<Scope<'s>>,
}

impl<'s> EscapableScope<'_, 's> {
	/// Roots `value` in the parent scope, and returns it with the parent
	/// lifetime, so it survives the end of this scope.
	///
	/// The heap type `R` usually needs to be specified explicitly:
	/// `s.escape::<Member<T>>(local)`.
	///
	/// # Panics
	///
	/// If called from inside of a root scope (e.g. [`with_scope`]), which was
	/// entered after this scope was created.
	///
	/// [`with_scope`]: crate::with_scope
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

/// Handle scope: the place where [`Local`]s are rooted.
///
/// Everything allocated or rooted through the scope is kept alive (and
/// usable) for the lifetime `'s`, and is unrooted all at once when the scope
/// ends. Scopes form a stack: the outermost one is obtained from
/// [`with_scope`](crate::with_scope) or [`Heap::scope`], nested ones are
/// opened with the [`scope!`](crate::scope) macro.
///
/// Methods which may run the garbage collection (allocation, [`collect`])
/// take `&mut self`, methods which only read the heap take `&self`. Thus a
/// reference borrowed from the heap using the scope (e.g. [`Member::get`])
/// can't be held across a collection.
///
/// [`collect`]: Scope::collect
pub struct Scope<'s> {
	heap: &'s HeapInner,
	_marker: InvariantLocal<'s>,
}

#[diagnostic::on_unimplemented(
	message = "`{Self}` can't be moved into the gc heap",
	note = "derive `Trace` or `Leaf` for gc types",
	note = "for `#[derive(Trace)]` types holding gc pointers, allocate the generated rooted mirror (`FooRooted` for `Foo`, `Foo` for `HeapFoo`)"
)]
/// Rooted value, which can be moved into the gc heap.
///
/// This is the reverse of [`Rootable`]: it maps the rooted form back to its
/// heap type, which lets [`Scope::alloc`] infer what is being allocated.
/// Implemented by `#[derive(Trace)]` for the generated rooted mirror, and by
/// `#[derive(Leaf)]` for the type itself.
pub trait IntoHeap<'r>: Sized {
	/// Heap form of this value.
	type Heap: Rootable;
	/// Converts the value to the rooted form of [`Self::Heap`].
	fn into_rooted(self) -> <Self::Heap as Rootable>::Rooted<'r>;
}

impl<'s> Scope<'s> {
	/// Moves `value` into the gc heap, and roots the new object in this scope.
	///
	/// May run the garbage collection.
	pub fn alloc<'r, R: IntoHeap<'r>>(&mut self, value: R) -> Local<'s, R::Heap> {
		self.alloc_as::<R::Heap>(value.into_rooted())
	}

	/// Same as [`alloc`](Self::alloc), but the heap type is specified
	/// explicitly, instead of being inferred from the rooted value.
	pub fn alloc_as<T: Rootable>(&mut self, value: T::Rooted<'_>) -> Local<'s, T> {
		let raw = self.alloc_with::<T>(value, T::VTABLE);
		self.root_raw(raw)
	}

	/// Moves `value` into the gc heap as the trait object `D`.
	///
	/// The trait should be registered using [`gc_dyn!`](crate::gc_dyn). The
	/// concrete type can be recovered with [`Local::downcast`] or
	/// [`Member::downcast_ref`].
	pub fn alloc_dyn<'r, D, R>(&mut self, value: R) -> Local<'s, D>
	where
		R: IntoHeap<'r>,
		D: ?Sized + DynCoerce<R::Heap>,
	{
		let raw = self.alloc_with::<R::Heap>(value.into_rooted(), D::VTABLE.header_ptr());
		self.root_raw(raw)
	}

	/// Allocates an object, which is constructed directly in the heap form.
	///
	/// # Safety
	///
	/// `value` is called after the memory for the object is reserved, it
	/// should not allocate or otherwise trigger the garbage collection. Every
	/// gc pointer in the returned value should point to an object, which is
	/// alive at the moment of the call.
	pub unsafe fn alloc_heap<T: Trace>(&mut self, value: impl FnOnce(&Self) -> T) -> Local<'s, T> {
		let raw = unsafe { self.write_new::<true, _>(T::VTABLE, || value(self)) };
		self.root_raw(raw)
	}

	pub fn build<T: Trace>(
		&mut self,
		f: impl for<'w> FnOnce(&Builder<'w, 's>) -> Fresh<'w, T>,
	) -> Local<'s, T> {
		unsafe { self.alloc_heap(|s| f(&Builder::new(s)).into_inner()) }
	}

	pub fn build_dyn<D, T>(
		&mut self,
		f: impl for<'w> FnOnce(&Builder<'w, 's>) -> Fresh<'w, T>,
	) -> Local<'s, D>
	where
		T: Trace,
		D: ?Sized + DynCoerce<T>,
	{
		unsafe { self.alloc_heap_dyn(|s| f(&Builder::new(s)).into_inner()) }
	}

	pub fn build_slots<H: Trace, T: Trace>(
		&mut self,
		len: usize,
		head: impl for<'w> FnOnce(&Builder<'w, 's>) -> Fresh<'w, H>,
		mut init: impl for<'w> FnMut(&Builder<'w, 's>, usize) -> Option<Fresh<'w, T>>,
	) -> Local<'s, InlineSlots<H, T>> {
		unsafe {
			self.alloc_slots(
				len,
				|s| head(&Builder::new(s)).into_inner(),
				|s, i| init(&Builder::new(s), i).map(Fresh::into_inner),
			)
		}
	}

	unsafe fn alloc_heap_dyn<D, T>(&mut self, value: impl FnOnce(&Self) -> T) -> Local<'s, D>
	where
		T: Trace,
		D: ?Sized + DynCoerce<T>,
	{
		let raw = unsafe { self.write_new::<true, _>(D::VTABLE.header_ptr(), || value(self)) };
		self.root_raw(raw)
	}

	/// Allocates [`InlineSlots`] with the header `head`, and `len` slots.
	///
	/// `init` is called for every slot index in order, `None` leaves the slot
	/// unset.
	///
	/// # Safety
	///
	/// Same as [`alloc_heap`](Self::alloc_heap), for both `head` and `init`.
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
		let no_gc = self.heap.no_gc();
		unsafe { InlineSlots::init(raw, vtable, len, head(self), &mut |i| init(self, i)) };
		no_gc.finish();
		self.heap.post_alloc(raw, vtable);
		self.root_raw(raw)
	}

	fn alloc_with<T: Rootable>(&self, value: T::Rooted<'_>, header: *const VTable) -> RawGc {
		unsafe { self.write_new::<false, _>(header, || T::unroot(value)) }
	}

	unsafe fn write_new<const USER_CODE: bool, T: Trace>(
		&self,
		header: *const VTable,
		value: impl FnOnce() -> T,
	) -> RawGc {
		let vtable = unsafe { &*header };
		let raw = self.heap.alloc_raw(vtable.layout, !vtable.pinned());
		let no_gc = (USER_CODE || cfg!(debug_assertions)).then(|| self.heap.no_gc());
		unsafe {
			raw.cast::<T>().as_ptr().write(GcBox {
				header: Header::new(header),
				value: value(),
			});
		}
		if let Some(no_gc) = no_gc {
			no_gc.finish();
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

	/// Roots a value, which is currently rooted elsewhere, in this scope too,
	/// and returns it with the lifetime of this scope.
	pub fn adopt<R: Rootable>(&self, rooted: R::Rooted<'_>) -> R::Rooted<'s> {
		R::visit_locals(&rooted, &mut |raw| self.heap.push_root(raw));
		unsafe { relifetime(rooted) }
	}

	/// Runs a full garbage collection.
	pub fn collect(&mut self) {
		self.heap.collect();
	}

	/// Statistics of the heap this scope belongs to.
	pub fn stats(&self) -> Stats {
		self.heap.stats()
	}

	/// Current size of the root stack of the heap, including the roots of the
	/// parent scopes.
	pub fn roots_len(&self) -> usize {
		self.heap.roots_len()
	}

	pub(crate) const fn heap(&self) -> &'s HeapInner {
		self.heap
	}
}

/// Pointer to a gc object, which is rooted in a [`Scope`] with the lifetime
/// `'s`.
///
/// It is `Copy`, dereferences to `T`, and is the rooted form of
/// [`Member<T>`]. To keep the object alive for longer than the scope, store
/// it into another gc object, [escape](EscapableScope::escape) it to the
/// parent scope, or create a [`Global`](crate::Global).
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

	/// Whether both locals point to the same object.
	pub fn ptr_eq(a: Self, b: Local<'_, T>) -> bool {
		a.raw == b.raw
	}

	/// Whether the local and the member point to the same object.
	pub fn member_eq(a: Self, b: &Member<T>) -> bool {
		a.raw == b.raw()
	}

	/// Address of the object, usable as its identity.
	pub fn addr(this: Self) -> usize {
		this.raw.0.as_ptr().addr()
	}
}

impl<'s, T: ?Sized + GcPointee> Local<'s, T> {
	/// Converts the local to a plain reference, which is valid for the whole
	/// scope lifetime.
	pub fn into_ref(this: Self) -> &'s T {
		unsafe { &*T::value_ptr(this.raw) }
	}
}

impl<'s, D: ?Sized + DynPointee> Local<'s, D> {
	/// Converts the pointer to a trait object into the pointer to its
	/// concrete type `T`, returns `self` back if the type doesn't match.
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
