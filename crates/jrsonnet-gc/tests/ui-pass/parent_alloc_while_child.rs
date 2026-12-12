use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let a = s.alloc(1u32);
	let b = s.alloc(2u32);
	{
		scope!(let c, s);
		let d = c.alloc(3u32);
		assert_eq!(*a + *b + *d, 6);
	}
	let e = s.alloc(4u32);
	assert_eq!(*a + *e, 5);
}
