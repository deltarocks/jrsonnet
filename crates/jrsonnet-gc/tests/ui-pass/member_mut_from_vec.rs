use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(drop = send)]
struct Holder {
	items: GcCellVec<Member<u32>>,
}

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let v = s.alloc(1u32);
	let h = s.alloc(HolderRooted { items: vec![v] });
	let popped: Option<Local<u32>> = h.items.pop(s);
	assert_eq!(*popped.unwrap(), 1);
}
