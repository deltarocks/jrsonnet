use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(no_root)]
struct NoRoot(u32);

#[derive(Trace)]
#[gc(no_root)]
struct Holder {
	c: GcCell<NoRoot>,
	m: Member<u32>,
}

fn main() {}
