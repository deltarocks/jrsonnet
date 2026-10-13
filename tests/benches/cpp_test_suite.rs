use std::{
	collections::HashMap,
	fs,
	fs::read_dir,
	hint::black_box,
	path::{Path, PathBuf},
};

use criterion::{Criterion, criterion_group, criterion_main};
use jrsonnet_evaluator::{
	FileImportResolver, State, apply_tla, manifest::JsonFormat, stack::limit_stack_depth,
	trace::PathResolver,
};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn bench_entry(c: &mut Criterion, path: &Path) {
	let name = path
		.file_name()
		.expect("file path")
		.to_str()
		.expect("name is utf-8")
		.to_owned();
	let code = fs::read_to_string(path).expect("read bench source");

	c.bench_function(&name, |b| {
		let _stack = limit_stack_depth(200_000);

		let mut s = State::builder();
		s.context_initializer(jrsonnet_stdlib::ContextInitializer::new(
			PathResolver::Absolute,
		))
		.import_resolver(FileImportResolver::new(vec![]));
		let s = s.build();
		let _entered = s.enter();

		// Parse + analysis happen once; each iter only measures
		// evaluation + manifestation.
		let prepared = s
			.prepare_snippet(name.clone(), code.clone())
			.expect("prepared");

		b.iter(|| {
			let imported = s.evaluate_prepared_snippet(&prepared).expect("evaluated");
			let res = apply_tla(&HashMap::new(), imported).expect("tla applied");
			black_box(
				res.manifest(JsonFormat::cli(
					3,
					#[cfg(feature = "exp-preserve-order")]
					false,
				))
				.expect("manifested"),
			);
		});
	});
}
fn criterion_benchmark(c: &mut Criterion) {
	if let Some(go_jsonnet) = std::env::var_os("GO_JSONNET_FOR_TESTS").map(PathBuf::from) {
		for entry in read_dir(go_jsonnet.join("builtin-benchmarks")).expect("dir exists") {
			let entry = entry.expect("entry is valid");
			assert!(entry.metadata().expect("entry is valid").is_file());
			bench_entry(c, &entry.path());
		}
	}
	if let Some(cpp_jsonnet) = std::env::var_os("CPP_JSONNET_FOR_TESTS").map(PathBuf::from) {
		for entry in read_dir(cpp_jsonnet.join("perf_tests")).expect("dir exists") {
			let entry = entry.expect("entry is valid");
			assert!(entry.metadata().expect("entry is valid").is_file());
			bench_entry(c, &entry.path());
		}
		for entry in read_dir(cpp_jsonnet.join("benchmarks")).expect("dir exists") {
			let entry = entry.expect("entry is valid");
			if entry.path().extension().is_none_or(|e| e != "jsonnet") {
				continue;
			}
			assert!(entry.metadata().expect("entry is valid").is_file());
			bench_entry(c, &entry.path());
		}
	}
}

criterion_group!(benches, criterion_benchmark);
criterion_main!(benches);
