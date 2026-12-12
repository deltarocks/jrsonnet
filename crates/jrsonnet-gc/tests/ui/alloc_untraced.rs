use jrsonnet_gc::*;

struct Plain(u32);

fn main() {
	with_scope(|s| {
		let _ = s.alloc(Plain(1));
		let _ = s.alloc(vec![Plain(2)]);
	});
}
