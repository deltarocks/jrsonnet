use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let mut leak = None;
	{
		scope!(let c, s);
		leak = Some(c.alloc(1u32));
	}
	let _other = s.alloc(2u32);
	assert_eq!(*leak.unwrap(), 1);
}
