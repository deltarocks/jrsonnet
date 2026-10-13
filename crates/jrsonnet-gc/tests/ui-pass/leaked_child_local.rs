use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let kept = {
		scope!(let c, s, escapable);
		let v = c.alloc(1u32);
		c.escape::<Member<u32>>(v)
	};
	let _other = s.alloc(2u32);
	assert_eq!(*kept, 1);
}
