use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(drop = deferred)]
struct Holder {
	c: std::rc::Rc<str>,
	m: Member<u32>,
}

fn main() {}
