use std::{
	cell::{Cell, RefCell},
	ptr::NonNull,
	sync::OnceLock,
};

use crate::{
	heap::{Config, HeapError, HeapInner, Stats},
	scope::{Scope, ScopeStorage},
};

static DEFAULT_CONFIG: OnceLock<Config> = OnceLock::new();

struct ThreadSlot {
	heap: Cell<Option<NonNull<HeapInner>>>,
	owned_by_handle: Cell<bool>,
	config: RefCell<Option<Config>>,
	leak: Cell<bool>,
}

impl Drop for ThreadSlot {
	fn drop(&mut self) {
		let Some(heap) = self.heap.take() else {
			return;
		};
		if self.owned_by_handle.get() {
			return;
		}
		unsafe {
			if self.leak.get() {
				HeapInner::leak(heap);
			} else {
				HeapInner::destroy(heap);
			}
		}
	}
}

thread_local! {
	static SLOT: ThreadSlot = const {
		ThreadSlot {
			heap: Cell::new(None),
			owned_by_handle: Cell::new(false),
			config: RefCell::new(None),
			leak: Cell::new(false),
		}
	};
}

fn with_slot<R>(f: impl FnOnce(&ThreadSlot) -> Result<R, HeapError>) -> Result<R, HeapError> {
	SLOT.try_with(f).map_err(|_| HeapError::ThreadExiting)?
}

pub(crate) fn current_or_new_heap() -> Result<NonNull<HeapInner>, HeapError> {
	with_slot(thread_heap)
}

fn thread_heap(slot: &ThreadSlot) -> Result<NonNull<HeapInner>, HeapError> {
	if let Some(heap) = slot.heap.get() {
		return Ok(heap);
	}
	let config = slot
		.config
		.borrow_mut()
		.take()
		.or_else(|| DEFAULT_CONFIG.get().cloned())
		.unwrap_or_default();
	let heap = HeapInner::create(&config)?;
	slot.heap.set(Some(heap));
	Ok(heap)
}

pub(crate) fn install_owned(config: &Config) -> Result<NonNull<HeapInner>, HeapError> {
	with_slot(|slot| {
		if slot.heap.get().is_some() {
			return Err(HeapError::ThreadBusy);
		}
		let heap = HeapInner::create(config)?;
		slot.heap.set(Some(heap));
		slot.owned_by_handle.set(true);
		Ok(heap)
	})
}

pub(crate) fn release_owned(heap: NonNull<HeapInner>) {
	let detached = SLOT
		.try_with(|slot| {
			if slot.heap.get() != Some(heap) {
				return false;
			}
			slot.owned_by_handle.set(false);
			if unsafe { heap.as_ref() }.depth() > 0 {
				return true;
			}
			slot.heap.set(None);
			false
		})
		.unwrap_or(false);
	if !detached {
		unsafe { HeapInner::destroy(heap) };
	}
}

pub fn set_default_config(config: Config) -> Result<(), Config> {
	DEFAULT_CONFIG.set(config)
}

pub fn configure_thread(config: Config) -> Result<(), HeapError> {
	with_slot(|slot| {
		if slot.heap.get().is_some() {
			return Err(HeapError::AlreadyInitialized);
		}
		*slot.config.borrow_mut() = Some(config);
		Ok(())
	})
}

pub fn try_with_scope<R>(f: impl for<'s> FnOnce(&mut Scope<'s>) -> R) -> Result<R, HeapError> {
	let heap = with_slot(thread_heap)?;
	let heap = unsafe { heap.as_ref() };
	let mut storage = ScopeStorage::root(heap);
	let mut scope = storage.enter();
	Ok(f(&mut scope))
}

pub fn with_scope<R>(f: impl for<'s> FnOnce(&mut Scope<'s>) -> R) -> R {
	match try_with_scope(f) {
		Ok(r) => r,
		Err(e) => panic!("{e}"),
	}
}

pub(crate) fn current_heap() -> Option<NonNull<HeapInner>> {
	SLOT.try_with(|slot| slot.heap.get()).ok().flatten()
}

pub fn collect() {
	if let Some(heap) = current_heap() {
		unsafe { heap.as_ref() }.collect();
	}
}

pub fn stats() -> Option<Stats> {
	current_heap().map(|heap| unsafe { heap.as_ref() }.stats())
}

pub fn leak_on_exit() {
	let _ = SLOT.try_with(|slot| slot.leak.set(true));
}

pub fn teardown_thread() -> Result<(), HeapError> {
	with_slot(|slot| {
		let Some(heap) = slot.heap.get() else {
			return Ok(());
		};
		if slot.owned_by_handle.get() {
			return Err(HeapError::OwnedByHandle);
		}
		if unsafe { heap.as_ref() }.depth() > 0 {
			return Err(HeapError::InScope);
		}
		slot.heap.set(None);
		unsafe { HeapInner::destroy(heap) };
		Ok(())
	})
}

/// Utils for embedding jrsonnet in non-rust.
///
/// Jrsonnet golang bindings require that it is possible to move jsonnet
/// VM between OS threads, and this is not possible due to usage of
/// `thread_local`. Instead, there is two methods added, one should be
/// called at the end of current thread work, and one that should be
/// used when using other thread.
pub mod interop {
	use std::ptr::{self, NonNull};

	use super::SLOT;
	use crate::heap::HeapInner;

	pub struct ThreadHeapState {
		heap: NonNull<HeapInner>,
		leak: bool,
	}

	pub unsafe fn exit_thread() -> *mut ThreadHeapState {
		SLOT.with(|slot| {
			let Some(heap) = slot.heap.get() else {
				return ptr::null_mut();
			};
			assert!(
				!slot.owned_by_handle.get(),
				"the heap of this thread is owned by a Heap handle"
			);
			let inner = unsafe { heap.as_ref() };
			assert!(
				inner.depth() == 0 && inner.is_idle(),
				"the heap of this thread is in use"
			);
			slot.heap.set(None);
			Box::into_raw(Box::new(ThreadHeapState {
				heap,
				leak: slot.leak.replace(false),
			}))
		})
	}

	pub unsafe fn reenter_thread(state: *mut ThreadHeapState) {
		if state.is_null() {
			return;
		}
		let state = unsafe { Box::from_raw(state) };
		SLOT.with(|slot| {
			assert!(
				slot.heap.get().is_none(),
				"this thread already has a gc heap"
			);
			slot.heap.set(Some(state.heap));
			slot.leak.set(state.leak);
			unsafe { state.heap.as_ref() }.enter_thread();
		});
	}
}
