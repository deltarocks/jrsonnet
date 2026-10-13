use jrsonnet_gc::*;

#[derive(Leaf)]
struct Plain(u32);

fn main() {
	with_scope(|s| {
		let a = s.alloc(Plain(1));
		let b = s.alloc(vec![Plain(2)]);
		assert_eq!(a.0 + b[0].0, 3);
	});
}
