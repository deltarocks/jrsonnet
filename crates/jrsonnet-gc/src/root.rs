use std::{
	collections::{BTreeMap, HashMap},
	hash::{BuildHasher, Hash},
	mem::ManuallyDrop,
	ptr,
};

use crate::{
	gcbox::{GcPointee, RawGc},
	member::{Member, OptMember},
	scope::{IntoHeap, Local, Scope},
	trace::{NoGc, Trace},
};

#[diagnostic::on_unimplemented(
	message = "`{Self}` is not a gc type",
	note = "derive it with `#[derive(Trace)]`, or `#[derive(Leaf)]` if it holds no gc pointers"
)]
/// Heap form of a gc type, which has a corresponding rooted form.
///
/// The heap form holds gc pointers as [`Member`]s, the rooted form holds them
/// as [`Local`]s. For the types without gc pointers both forms are the same
/// type.
///
/// Implemented by `#[derive(Trace)]` and `#[derive(Leaf)]`.
///
/// # Safety
///
/// `unroot` and `visit_locals` should agree with the [`Trace`]
/// implementation: every gc pointer of the rooted form should be reported by
/// `visit_locals`, and should be traced after `unroot`.
pub unsafe trait Rootable: Trace + Sized {
	/// Rooted form of this type, valid for the scope lifetime `'s`.
	type Rooted<'s>;
	/// Converts the rooted form to the heap form.
	///
	/// # Safety
	///
	/// The result is not rooted. It should be stored into an object reachable
	/// by the collector before the garbage collection is able to run.
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self;
	/// Calls `f` for every gc pointer held by the rooted value.
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc));
}

#[diagnostic::on_unimplemented(
	message = "`{Self}` can't be copied out of the gc heap",
	note = "`#[gc(no_root)]` types don't implement `RootClone`; types containing them must be `#[gc(no_root)]` too",
	note = "`#[derive(Leaf)]` implements `RootClone` only for `Clone` types"
)]
/// Heap value, which can be copied out of the gc heap.
///
/// Implemented by `#[derive(Trace)]`, unless the type is declared
/// `#[gc(no_root)]`, and by `#[derive(Leaf)]` for the `Clone` types.
pub trait RootClone: Rootable {
	/// Copies the value out of the heap, rooting its gc pointers in `scope`.
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s>;
	/// Copies the heap form of the value, without rooting it.
	///
	/// # Safety
	///
	/// Same as [`Rootable::unroot`].
	#[must_use]
	unsafe fn copy_unrooted(&self) -> Self;
}

/// Rooted form of the heap type `T`, see [`Rootable`].
pub type Rooted<'s, T> = <T as Rootable>::Rooted<'s>;

/// Shortens the scope lifetime of a rooted value.
///
/// The compiler can't do that on its own for the [`Rooted`] projection, even
/// though the rooted values are always safe to use for a shorter lifetime.
pub fn shrink<'a, 'b: 'a, T: Rootable>(rooted: Rooted<'b, T>) -> Rooted<'a, T> {
	unsafe { relifetime::<Rooted<'b, T>, Rooted<'a, T>>(rooted) }
}

pub(crate) unsafe fn relifetime<A, B>(a: A) -> B {
	debug_assert_eq!(size_of::<A>(), size_of::<B>());
	let a = ManuallyDrop::new(a);
	unsafe { ptr::read((&raw const a).cast::<B>()) }
}

unsafe impl<T: ?Sized + GcPointee> Rootable for Member<T> {
	type Rooted<'s> = Local<'s, T>;
	unsafe fn unroot(rooted: Local<'_, T>) -> Self {
		unsafe { Self::from_raw(rooted.raw()) }
	}
	fn visit_locals(rooted: &Local<'_, T>, f: &mut dyn FnMut(RawGc)) {
		f(rooted.raw());
	}
}
impl<T: ?Sized + GcPointee> RootClone for Member<T> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Local<'s, T> {
		Self::root(self, scope)
	}
	#[inline]
	unsafe fn copy_unrooted(&self) -> Self {
		unsafe { Self::from_raw(self.raw()) }
	}
}

unsafe impl<T: ?Sized + GcPointee> Rootable for OptMember<T> {
	type Rooted<'s> = Option<Local<'s, T>>;
	unsafe fn unroot(rooted: Option<Local<'_, T>>) -> Self {
		unsafe { Self::from_raw(rooted.map(Local::raw)) }
	}
	fn visit_locals(rooted: &Option<Local<'_, T>>, f: &mut dyn FnMut(RawGc)) {
		if let Some(l) = rooted {
			f(l.raw());
		}
	}
}
impl<T: ?Sized + GcPointee> RootClone for OptMember<T> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Option<Local<'s, T>> {
		Self::root(self, scope)
	}
	#[inline]
	unsafe fn copy_unrooted(&self) -> Self {
		unsafe { Self::from_raw(self.raw()) }
	}
}

unsafe impl<T: Rootable> Rootable for Option<T> {
	type Rooted<'s> = Option<T::Rooted<'s>>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		rooted.map(|v| unsafe { T::unroot(v) })
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		if let Some(v) = rooted {
			T::visit_locals(v, f);
		}
	}
}
impl<T: RootClone> RootClone for Option<T> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		self.as_ref().map(|v| v.root(scope))
	}
	#[inline]
	unsafe fn copy_unrooted(&self) -> Self {
		self.as_ref().map(|v| unsafe { v.copy_unrooted() })
	}
}

unsafe impl<T: Rootable, E: Rootable> Rootable for Result<T, E> {
	type Rooted<'s> = Result<T::Rooted<'s>, E::Rooted<'s>>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		match rooted {
			Ok(v) => Ok(unsafe { T::unroot(v) }),
			Err(e) => Err(unsafe { E::unroot(e) }),
		}
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		match rooted {
			Ok(v) => T::visit_locals(v, f),
			Err(e) => E::visit_locals(e, f),
		}
	}
}
impl<T: RootClone, E: RootClone> RootClone for Result<T, E> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		match self {
			Ok(v) => Ok(v.root(scope)),
			Err(e) => Err(e.root(scope)),
		}
	}
	unsafe fn copy_unrooted(&self) -> Self {
		match self {
			Ok(v) => Ok(unsafe { v.copy_unrooted() }),
			Err(e) => Err(unsafe { e.copy_unrooted() }),
		}
	}
}

unsafe impl<T: Rootable> Rootable for Box<T> {
	type Rooted<'s> = Box<T::Rooted<'s>>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		Self::new(unsafe { T::unroot(*rooted) })
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		T::visit_locals(rooted, f);
	}
}
impl<T: RootClone> RootClone for Box<T> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		Box::new((**self).root(scope))
	}
	unsafe fn copy_unrooted(&self) -> Self {
		Box::new(unsafe { (**self).copy_unrooted() })
	}
}

unsafe impl<T: Rootable> Rootable for Box<[T]> {
	type Rooted<'s> = Box<[T::Rooted<'s>]>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		rooted
			.into_iter()
			.map(|v| unsafe { T::unroot(v) })
			.collect()
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		for v in rooted {
			T::visit_locals(v, f);
		}
	}
}
impl<T: RootClone> RootClone for Box<[T]> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		self.iter().map(|v| v.root(scope)).collect()
	}
	unsafe fn copy_unrooted(&self) -> Self {
		self.iter().map(|v| unsafe { v.copy_unrooted() }).collect()
	}
}

unsafe impl<T: Rootable> Rootable for Vec<T> {
	type Rooted<'s> = Vec<T::Rooted<'s>>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		rooted
			.into_iter()
			.map(|v| unsafe { T::unroot(v) })
			.collect()
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		for v in rooted {
			T::visit_locals(v, f);
		}
	}
}
impl<T: RootClone> RootClone for Vec<T> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		self.iter().map(|v| v.root(scope)).collect()
	}
	unsafe fn copy_unrooted(&self) -> Self {
		self.iter().map(|v| unsafe { v.copy_unrooted() }).collect()
	}
}

unsafe impl<T: Rootable, const N: usize> Rootable for [T; N] {
	type Rooted<'s> = [T::Rooted<'s>; N];
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		rooted.map(|v| unsafe { T::unroot(v) })
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		for v in rooted {
			T::visit_locals(v, f);
		}
	}
}
impl<T: RootClone, const N: usize> RootClone for [T; N] {
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		std::array::from_fn(|i| self[i].root(scope))
	}
	unsafe fn copy_unrooted(&self) -> Self {
		std::array::from_fn(|i| unsafe { self[i].copy_unrooted() })
	}
}

unsafe impl<K, V, S> Rootable for HashMap<K, V, S>
where
	K: NoGc + Eq + Hash,
	V: Rootable,
	S: BuildHasher + Default + 'static,
{
	type Rooted<'s> = HashMap<K, V::Rooted<'s>, S>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		rooted
			.into_iter()
			.map(|(k, v)| (k, unsafe { V::unroot(v) }))
			.collect()
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		for v in rooted.values() {
			V::visit_locals(v, f);
		}
	}
}
impl<K, V, S> RootClone for HashMap<K, V, S>
where
	K: NoGc + Eq + Hash + Clone,
	V: RootClone,
	S: BuildHasher + Default + 'static,
{
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		self.iter()
			.map(|(k, v)| (k.clone(), v.root(scope)))
			.collect()
	}
	unsafe fn copy_unrooted(&self) -> Self {
		self.iter()
			.map(|(k, v)| (k.clone(), unsafe { v.copy_unrooted() }))
			.collect()
	}
}

unsafe impl<K: NoGc + Ord, V: Rootable> Rootable for BTreeMap<K, V> {
	type Rooted<'s> = BTreeMap<K, V::Rooted<'s>>;
	unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
		rooted
			.into_iter()
			.map(|(k, v)| (k, unsafe { V::unroot(v) }))
			.collect()
	}
	fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
		for v in rooted.values() {
			V::visit_locals(v, f);
		}
	}
}
impl<K: NoGc + Ord + Clone, V: RootClone> RootClone for BTreeMap<K, V> {
	fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
		self.iter()
			.map(|(k, v)| (k.clone(), v.root(scope)))
			.collect()
	}
	unsafe fn copy_unrooted(&self) -> Self {
		self.iter()
			.map(|(k, v)| (k.clone(), unsafe { v.copy_unrooted() }))
			.collect()
	}
}

macro_rules! tuple_root {
	($($name:ident)+) => {
		unsafe impl<$($name: Rootable),+> Rootable for ($($name,)+) {
			type Rooted<'s> = ($($name::Rooted<'s>,)+);
			#[allow(non_snake_case)]
			unsafe fn unroot(rooted: Self::Rooted<'_>) -> Self {
				let ($($name,)+) = rooted;
				($(unsafe { $name::unroot($name) },)+)
			}
			#[allow(non_snake_case)]
			fn visit_locals(rooted: &Self::Rooted<'_>, f: &mut dyn FnMut(RawGc)) {
				let ($($name,)+) = rooted;
				$($name::visit_locals($name, f);)+
			}
		}
		impl<$($name: RootClone),+> RootClone for ($($name,)+) {
			#[allow(non_snake_case)]
			fn root<'s>(&self, scope: &Scope<'s>) -> Self::Rooted<'s> {
				let ($($name,)+) = self;
				($($name.root(scope),)+)
			}
			#[allow(non_snake_case)]
			unsafe fn copy_unrooted(&self) -> Self {
				let ($($name,)+) = self;
				($(unsafe { $name.copy_unrooted() },)+)
			}
		}
	};
}

crate::trace::for_tuples!(tuple_root);

impl<'r, T: ?Sized + GcPointee> IntoHeap<'r> for Local<'r, T> {
	type Heap = Member<T>;
	fn into_rooted(self) -> Local<'r, T> {
		self
	}
}

impl<'r, T: IntoHeap<'r>> IntoHeap<'r> for Option<T> {
	type Heap = Option<T::Heap>;
	fn into_rooted(self) -> Rooted<'r, Self::Heap> {
		self.map(T::into_rooted)
	}
}

impl<'r, T: IntoHeap<'r>, E: IntoHeap<'r>> IntoHeap<'r> for Result<T, E> {
	type Heap = Result<T::Heap, E::Heap>;
	fn into_rooted(self) -> Rooted<'r, Self::Heap> {
		self.map(T::into_rooted).map_err(E::into_rooted)
	}
}

impl<'r, T: IntoHeap<'r>> IntoHeap<'r> for Box<T> {
	type Heap = Box<T::Heap>;
	fn into_rooted(self) -> Rooted<'r, Self::Heap> {
		Box::new((*self).into_rooted())
	}
}

impl<'r, T: IntoHeap<'r>> IntoHeap<'r> for Box<[T]> {
	type Heap = Box<[T::Heap]>;
	fn into_rooted(self) -> Rooted<'r, Self::Heap> {
		self.into_iter().map(T::into_rooted).collect()
	}
}

impl<'r, T: IntoHeap<'r>> IntoHeap<'r> for Vec<T> {
	type Heap = Vec<T::Heap>;
	fn into_rooted(self) -> Rooted<'r, Self::Heap> {
		self.into_iter().map(T::into_rooted).collect()
	}
}

impl<'r, T: IntoHeap<'r>, const N: usize> IntoHeap<'r> for [T; N] {
	type Heap = [T::Heap; N];
	fn into_rooted(self) -> Rooted<'r, Self::Heap> {
		self.map(T::into_rooted)
	}
}

impl<'r, K, V, S> IntoHeap<'r> for HashMap<K, V, S>
where
	K: NoGc + Eq + Hash,
	V: IntoHeap<'r>,
	S: BuildHasher + Default + 'static,
{
	type Heap = HashMap<K, V::Heap, S>;
	fn into_rooted(self) -> Rooted<'r, Self::Heap> {
		self.into_iter()
			.map(|(k, v)| (k, v.into_rooted()))
			.collect()
	}
}

impl<'r, K: NoGc + Ord, V: IntoHeap<'r>> IntoHeap<'r> for BTreeMap<K, V> {
	type Heap = BTreeMap<K, V::Heap>;
	fn into_rooted(self) -> Rooted<'r, Self::Heap> {
		self.into_iter()
			.map(|(k, v)| (k, v.into_rooted()))
			.collect()
	}
}

macro_rules! tuple_into_heap {
	($($name:ident)+) => {
		impl<'r, $($name: IntoHeap<'r>),+> IntoHeap<'r> for ($($name,)+) {
			type Heap = ($($name::Heap,)+);
			#[allow(non_snake_case)]
			fn into_rooted(self) -> Rooted<'r, Self::Heap> {
				let ($($name,)+) = self;
				($($name.into_rooted(),)+)
			}
		}
	};
}

crate::trace::for_tuples!(tuple_into_heap);
