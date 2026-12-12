use jrsonnet_gc::*;

#[derive(Trace)]
struct Holder {
	m: Member<u32>,
}

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let v = s.alloc(1u32);
	let h = s.alloc(HolderRooted { m: v });
	assert_eq!(*h.m.get(s), 1);
}
