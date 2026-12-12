use jrsonnet_gc::*;

#[derive(Leaf)]
struct Plain(u32);

#[derive(Trace)]
struct Wrap<T> {
	t: T,
}

fn main() {
	with_scope(|s| {
		let w = s.alloc(WrapRooted::<Plain> { t: Plain(1) });
		assert_eq!(w.t.0, 1);
	});
}
