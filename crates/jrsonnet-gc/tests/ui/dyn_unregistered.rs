use jrsonnet_gc::*;

trait Shape {
	fn area(&self) -> u32;
}

#[derive(Trace)]
struct Square(u32);

impl Shape for Square {
	fn area(&self) -> u32 {
		self.0 * self.0
	}
}

fn main() {
	with_scope(|s| {
		let _ = s.alloc_dyn::<dyn Shape, _>(Square(1));
	});
}
