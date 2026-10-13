use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let s2: &mut Scope = &mut *s;
	let _ = s2.alloc(1u32);
}
