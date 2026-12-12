use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let a = s.alloc(1u32);
	{
		scope!(let c, s);
		let b = s.alloc(2u32);
		let d = c.alloc(3u32);
		assert_eq!(*a + *b + *d, 6);
	}
}
