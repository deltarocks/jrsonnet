use jrsonnet_gc::{Member, Trace};

#[derive(Trace)]
struct Holder {
	#[gc(copy)]
	member: Member<u32>,
}

fn main() {}
