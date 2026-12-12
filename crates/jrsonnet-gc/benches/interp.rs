#[allow(dead_code)]
mod workload;

use std::num::NonZeroUsize;

use criterion::{Criterion, criterion_group, criterion_main};
use jrsonnet_gc::{BACKEND, Config};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn benches(c: &mut Criterion) {
	workload::harness::bench_cc(c);
	workload::harness::bench_gc(
		c,
		&format!("gc_{BACKEND}"),
		&Config {
			threads: NonZeroUsize::new(1),
			..Config::default()
		},
		false,
	);
	if !cfg!(feature = "mmtk") {
		workload::harness::bench_gc(
			c,
			&format!("gc_{BACKEND}_nocollect"),
			&Config {
				min_heap: usize::MAX >> 1,
				..Config::default()
			},
			true,
		);
	}
}

criterion_group!(group, benches);
criterion_main!(group);
