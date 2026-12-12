use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(drop = deferred)]
struct Holder {
	name: std::rc::Rc<str>,
}

fn main() {}
