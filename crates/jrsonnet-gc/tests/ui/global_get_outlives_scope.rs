use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	let g = heap.scope(|s| {
		let l = s.alloc(1u32);
		Global::new(s, l)
	});
	let r = {
		scope!(let s, &mut heap);
		g.get(s)
	};
	assert_eq!(*r, 1);
}
