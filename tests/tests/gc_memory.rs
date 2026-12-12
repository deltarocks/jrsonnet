#![cfg(not(any(feature = "mmtk", feature = "gc-stress")))]

use std::thread;

use jrsonnet_evaluator::{State, trace::PathResolver};
use jrsonnet_gc::{Config, collect, configure_thread, stats};
use jrsonnet_stdlib::ContextInitializer;

fn peak_live_bytes(n: u32) -> u64 {
	thread::spawn(move || {
		configure_thread(Config {
			min_heap: 64 << 10,
			..Config::default()
		})
		.expect("fresh thread");
		let mut builder = State::builder();
		builder.context_initializer(ContextInitializer::new(PathResolver::new_cwd_fallback()));
		let state = builder.build();
		let code = format!(
			"std.foldl(function(acc, i) local o = {{a: i, b: self.a + 1, c: function() o}}; acc + o.c().b, std.range(1, {n}), 0)"
		);
		let value = state
			.evaluate_snippet("<cycles>", code)
			.expect("evaluates");
		assert!(value.as_num().is_some());
		drop(value);
		drop(state);
		collect();
		let stats = stats().expect("heap exists");
		assert!(stats.gcs > 1, "{stats:?}");
		assert_eq!(stats.globals, 0, "{stats:?}");
		stats.peak_live_bytes.expect("mark-sweep tracks peak")
	})
	.join()
	.expect("no panic")
}

#[test]
fn cyclic_garbage_is_collected() {
	let small = peak_live_bytes(20_000);
	let big = peak_live_bytes(80_000);
	assert!(
		big * 2 < small * 3,
		"peak live grew from {small} to {big} bytes"
	);
}
