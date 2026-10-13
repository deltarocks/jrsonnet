use jrsonnet_gc::*;

#[derive(Trace)]
struct Holder {
	c: std::cell::RefCell<Option<Member<u32>>>,
}

fn main() {}
