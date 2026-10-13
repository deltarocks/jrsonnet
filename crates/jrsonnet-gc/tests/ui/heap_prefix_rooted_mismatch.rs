use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(rooted = Other)]
struct HeapThing(Member<u32>);

fn main() {}
