use jrsonnet_gc::*;

#[derive(Trace)]
struct Plain(u32);

#[derive(Trace)]
struct Holder {
	m: Member<Plain>,
}

fn main() {}
