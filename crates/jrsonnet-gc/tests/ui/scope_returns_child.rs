use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	heap.scope(|s| {
		let leaked = {
			scope!(let c, s);
			c.alloc(1u32)
		};
		assert_eq!(*leaked, 1);
	});
}
