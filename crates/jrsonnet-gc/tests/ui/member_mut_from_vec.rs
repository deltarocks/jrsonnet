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
	let mut items = h.items.borrow();
	let stolen: Option<Member<u32>> = items.to_vec().pop();
	drop(stolen);
	let _ = &mut items;
}
