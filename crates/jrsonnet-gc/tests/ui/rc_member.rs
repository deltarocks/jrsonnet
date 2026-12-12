use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(drop = deferred)]
struct Holder {
	c: std::rc::Rc<Member<u32>>,
}

fn main() {}
