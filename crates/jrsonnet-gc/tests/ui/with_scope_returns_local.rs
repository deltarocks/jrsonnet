fn main() {
	let leaked = jrsonnet_gc::with_scope(|s| s.alloc(1u32));
	assert_eq!(*leaked, 1);
}
