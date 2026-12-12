use jrsonnet_gc::*;

fn need_copy<T: Copy>(_: T) {}

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	need_copy(s.alloc(1u32));
}
