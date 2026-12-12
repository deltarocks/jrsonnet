use jrsonnet_gc::*;

struct Plain(u32);

#[derive(Trace)]
struct Holder {
	m: Member<Plain>,
}

fn main() {}
