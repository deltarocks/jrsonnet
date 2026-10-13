use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(drop = send)]
struct Holder {
	c: GcCell<Option<Member<u32>>>,
	plain: std::cell::RefCell<Vec<u32>>,
}

fn main() {}
