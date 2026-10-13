use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(leaf, drop = send)]
struct Leaf(u32);

impl Drop for Leaf {
	fn drop(&mut self) {}
}

#[derive(Trace)]
#[gc(drop = send)]
struct Holder {
	m: Member<u32>,
	leaf: Leaf,
}

fn main() {}
