use jrsonnet_gc::*;

struct Plain(u32);

#[derive(Trace)]
struct Wrap<T> {
	t: T,
}

fn main() {
	with_scope(|s| {
		let _ = s.alloc(WrapRooted::<Plain> { t: Plain(1) });
	});
}
