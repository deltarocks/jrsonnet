#![allow(
	clippy::implicit_hasher,
	reason = "those methods exist exactly because with_capacity is only present for default BuildHasher"
)]

use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

pub trait WithCapacityExt {
	fn new() -> Self;
	fn with_capacity(capacity: usize) -> Self;
}
impl<V> WithCapacityExt for FxHashSet<V> {
	fn with_capacity(capacity: usize) -> Self {
		Self::with_capacity_and_hasher(capacity, FxBuildHasher)
	}

	fn new() -> Self {
		Self::with_hasher(FxBuildHasher)
	}
}
impl<K, V> WithCapacityExt for FxHashMap<K, V> {
	fn with_capacity(capacity: usize) -> Self {
		Self::with_capacity_and_hasher(capacity, FxBuildHasher)
	}

	fn new() -> Self {
		Self::with_hasher(FxBuildHasher)
	}
}
