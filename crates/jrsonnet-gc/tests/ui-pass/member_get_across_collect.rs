use jrsonnet_gc::*;

#[derive(Trace)]
struct Holder {
	m: Member<u32>,
}

fn force(s: &mut Scope<'_>) {
	s.collect();
}

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let v = s.alloc(1u32);
	let h = s.alloc(HolderRooted { m: v });
	let before = *h.m.get(s);
	force(s);
	assert_eq!(*h.m.get(s), before);
}
