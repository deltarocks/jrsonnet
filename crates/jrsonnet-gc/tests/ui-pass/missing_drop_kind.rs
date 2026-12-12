use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(drop = send)]
struct Holder {
	items: Vec<u32>,
}

fn main() {}
