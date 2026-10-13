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
mod cells;
mod gcbox;
mod global;
mod heap;
mod istr;
mod map;
mod member;
mod root;
mod scope;
mod slots;
mod thread;
mod trace;

#[doc(hidden)]
pub use gcbox::__private;

pub use backend::BACKEND;
pub use cells::{AlreadySet, GcCell, GcOnceCell, GcRef, GcVec};
pub use gcbox::{DynCoerce, DynPointee, DynVTable, GcPointee, RawGc};
pub use global::Global;
pub use hashbrown::Equivalent;
pub use heap::{Config, Heap, HeapError, Stats};
pub use istr::{HeapIBytes, HeapIStr, IBytes, IStr, intern_bytes, intern_str};
pub use jrsonnet_gc_derive::{Leaf, Trace};
pub use map::GcMap;
pub use member::{Member, OptMember};
pub use root::{RootClone, Rootable, Rooted, shrink};
pub use scope::{
	EscapableScope, EscapableStorage, IntoHeap, Local, ParentRef, Scope, ScopeParent, ScopeStorage,
};
pub use slots::InlineSlots;
pub use thread::{
	collect, configure_thread, interop, leak_on_exit, set_default_config, stats, teardown_thread,
	try_with_scope, with_scope,
};
pub use trace::{DropKind, NoGc, NonMoving, SendDrop, Trace, Visitor};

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
