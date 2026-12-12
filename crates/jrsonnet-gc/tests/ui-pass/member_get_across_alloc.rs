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
	let pinned = h.m.root(s);
	let _other = s.alloc(2u32);
	assert_eq!(*h.m.get(s), 1);
	assert_eq!(*pinned, 1);
}
