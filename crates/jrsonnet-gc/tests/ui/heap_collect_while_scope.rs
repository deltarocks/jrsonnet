use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let a = s.alloc(1u32);
	heap.collect();
	assert_eq!(*a, 1);
}
