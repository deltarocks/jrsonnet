//! Tracing garbage collector with handle-scope rooting.
//!
//! # Overview
//!
//! Every thread has at most one gc heap. It is either created lazily on first
//! use (see [`with_scope`], [`configure_thread`], [`set_default_config`]), or
//! owned explicitly through a [`Heap`] handle.
//!
//! Objects are reached through three kinds of pointers:
//!
//! - [`Local<'s, T>`](Local) - a pointer rooted in a [`Scope`]. It is `Copy`,
//!   dereferences to `T`, and stays valid for the scope lifetime `'s`.
//! - [`Member<T>`] (and the nullable [`OptMember<T>`]) - a pointer stored in
//!   a field of another gc object. It is not a root, the collector finds it by
//!   [tracing](Trace) the object that contains it.
//! - [`Global<T>`] - a persistent root, which is not bound to any scope.
//!
//! Because of that, every gc type exists in two forms: the *heap* form, which
//! holds [`Member`]s and lives inside of the gc heap, and the *rooted* form,
//! which holds [`Local`]s and lives on the stack. The [`Rootable`] trait ties
//! them together: [`Rooted<'s, T>`](Rooted) is the rooted form of the heap
//! type `T`. Values are moved into the heap with [`Scope::alloc`], and copied
//! back out with [`RootClone::root`].
//!
//! # Defining gc types
//!
//! - [`#[derive(Leaf)]`](derive@Leaf) - for plain data, which holds no gc
//!   pointers. The heap and the rooted forms are the same type.
//! - [`#[derive(Trace)]`](derive@Trace) - for types holding gc pointers. The
//!   derive is applied to the heap form, and generates the rooted mirror:
//!   `Foo` for `HeapFoo`, and `FooRooted` for `Foo`.
//! - [`gc_dyn!`] - registers a trait, so that `dyn Trait` can be pointed to by
//!   gc pointers, see [`Scope::alloc_dyn`].
//! - [`unsafe_leaf!`] - same as `#[derive(Leaf)]`, but for foreign types.
//!
//! Standard containers of gc types (`Option`, `Box`, `Vec`, tuples, map
//! values, ...) are gc types too. Contents of `Rc`, `Arc`, `RefCell`, `Cell`,
//! sets and map keys are not traced, thus they may only hold [`NoGc`] data.
//!
//! # Mutation
//!
//! Heap objects are immutable, except for the dedicated containers, which
//! notify the collector about writes: [`GcCell`], [`GcOnceCell`], [`GcCellVec`],
//! [`GcCellMap`] and [`InlineSlots`].
//!
//! # Example
//!
//! ```
//! use jrsonnet_gc::{Leaf, Member, Trace, with_scope};
//!
//! #[derive(Leaf)]
//! struct Num(u32);
//!
//! // Generates the rooted form `Pair<'s>`, where members are `Local<'s, Num>`.
//! #[derive(Trace)]
//! struct HeapPair {
//! 	a: Member<Num>,
//! 	b: Member<Num>,
//! }
//!
//! let sum = with_scope(|s| {
//! 	let a = s.alloc(Num(1));
//! 	let b = s.alloc(Num(2));
//! 	let pair = s.alloc(Pair { a, b });
//! 	pair.a.get(s).0 + pair.b.get(s).0
//! });
//! assert_eq!(sum, 3);
//! ```
//!
//! # Backends
//!
//! The default backend is a built-in generational mark-sweep collector. The
//! `mmtk` feature switches to MMTk sticky immix, the name of the active
//! backend is available as [`BACKEND`].
//!
//! The `gc-stress` and `gc-move-stress` features make collections (and object
//! moves) much more frequent, to catch missing roots in tests.

#![allow(
	clippy::missing_safety_doc,
	clippy::mut_from_ref,
	clippy::single_option_map,
	clippy::undocumented_unsafe_blocks,
	reason = "spike: soundness argument lives in the design write-up"
)]

extern crate self as jrsonnet_gc;

mod backend;
mod barrier;
mod buffer;
mod build;
mod cells;
mod gcbox;
mod global;
mod heap;
mod istr;
mod map;
mod member;
mod proj;
mod root;
mod scope;
mod slice;
mod slots;
mod thread;
mod trace;

pub use backend::BACKEND;
#[doc(hidden)]
pub use build::__private as __build;
pub use build::{Builder, Fresh};
pub use cells::{AlreadySet, GcCell, GcCellVec, GcOnceCell, GcRef};
#[doc(hidden)]
pub use gcbox::__private;
pub use gcbox::{DynCoerce, DynPointee, DynVTable, GcPointee, RawGc};
pub use global::Global;
pub use hashbrown::Equivalent;
pub use heap::{Config, Heap, HeapError, Stats};
pub use istr::{
	HeapIBytes, HeapIStr, HeapLStr, IBytes, IStr, LStr, intern_bytes, intern_str, lookup_str,
};
pub use jrsonnet_gc_derive::{Leaf, Trace};
pub use map::{GcCellMap, GcMap};
pub use member::{Member, OptMember};
pub use proj::{HeapProj, Proj};
pub use root::{RootClone, Rootable, Rooted, shrink};
pub use scope::{
	EscapableScope, EscapableStorage, IntoHeap, Local, ParentRef, Scope, ScopeParent, ScopeStorage,
};
pub use slice::GcSlice;
pub use slots::InlineSlots;
pub use thread::{
	collect, configure_thread, interop, leak_on_exit, set_default_config, stats, teardown_thread,
	try_with_scope, with_scope,
};
pub use trace::{DropKind, GcFree, NoGc, NonMoving, SendDrop, Trace, Visitor};

/// Opens a nested [`Scope`] in the current block.
///
/// `scope!(let s, parent)` binds `s` to a `&mut Scope`, which is a child of
/// `parent` (a [`Heap`], [`Scope`] or [`EscapableScope`]). Everything rooted
/// in the child scope is unrooted at the end of the enclosing block, and the
/// parent is not usable while the child is alive.
///
/// `scope!(let s, parent, escapable)` binds `s` to a `&mut EscapableScope`
/// instead, which allows to pass values to the parent scope using
/// [`EscapableScope::escape`].
///
/// ```
/// use jrsonnet_gc::{scope, with_scope};
///
/// with_scope(|s| {
/// 	for i in 0..10u32 {
/// 		// Temporaries of the iteration are unrooted at the end of it.
/// 		scope!(let s, s);
/// 		let v = s.alloc(i);
/// 		assert_eq!(*v, i);
/// 	}
/// });
/// ```
#[macro_export]
macro_rules! scope {
	(let $s:ident, $parent:expr) => {
		let mut __jrsonnet_gc_storage = $crate::ScopeStorage::new(&mut *$parent);
		let mut __jrsonnet_gc_scope = __jrsonnet_gc_storage.enter();
		let $s = &mut __jrsonnet_gc_scope;
	};
	(let $s:ident, $parent:expr, escapable) => {
		let mut __jrsonnet_gc_storage = $crate::EscapableStorage::new(&mut *$parent);
		let mut __jrsonnet_gc_scope = __jrsonnet_gc_storage.enter();
		let $s = &mut __jrsonnet_gc_scope;
	};
}
