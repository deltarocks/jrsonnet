use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let l;
	{
		l = s.alloc(1u32);
	}
	assert_eq!(*l, 1);
}
