use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(drop = send)]
struct Holder {
	name: std::rc::Rc<str>,
}

fn main() {}
