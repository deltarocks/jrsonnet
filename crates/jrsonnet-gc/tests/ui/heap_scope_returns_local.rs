use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	let l = heap.scope(|s| s.alloc(1u32));
	let _ = l;
}
