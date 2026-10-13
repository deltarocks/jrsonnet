use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	let l;
	{
		scope!(let s, &mut heap);
		l = s.alloc(1u32);
	}
	assert_eq!(*l, 1);
}
