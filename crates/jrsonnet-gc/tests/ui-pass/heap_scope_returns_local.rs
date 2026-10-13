use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	let v = heap.scope(|s| *s.alloc(1u32));
	assert_eq!(v, 1);
}
