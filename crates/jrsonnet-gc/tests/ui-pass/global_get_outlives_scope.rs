use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	let g = heap.scope(|s| {
		let l = s.alloc(1u32);
		Global::new(s, l)
	});
	scope!(let s, &mut heap);
	let r = g.get(s);
	assert_eq!(*r, 1);
}
