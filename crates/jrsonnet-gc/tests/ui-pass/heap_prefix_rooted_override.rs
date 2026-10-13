use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(rooted = LocalThing, rooted_derive(Clone, Copy))]
struct HeapThing(Member<u32>);

fn main() {
	with_scope(|s| {
		let v = s.alloc(5u32);
		let thing: LocalThing<'_> = LocalThing(v);
		let _copy = thing;
		assert_eq!(*thing.0, 5);
	});
}
