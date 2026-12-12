use jrsonnet_gc::{Leaf, with_scope};

#[derive(Leaf)]
struct Num(u32);

fn main() {
	with_scope(|s| {
		let mut out = None;
		s.build(|b| {
			out = Some(b.value(Num(2)));
			b.value(Num(1))
		});
		drop(out);
	});
}
