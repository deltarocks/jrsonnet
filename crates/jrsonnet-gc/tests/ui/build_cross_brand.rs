use jrsonnet_gc::{Leaf, with_scope};

#[derive(Leaf)]
struct Num(u32);

fn main() {
	with_scope(|s| {
		s.build(|outer| {
			let leaked = outer.value(Num(2));
			with_scope(|inner| {
				inner.build(|_| leaked);
			});
			outer.value(Num(1))
		});
	});
}
