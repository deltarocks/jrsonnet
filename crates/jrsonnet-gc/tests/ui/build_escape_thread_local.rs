use std::cell::RefCell;

use jrsonnet_gc::{Fresh, Leaf, with_scope};

#[derive(Leaf)]
struct Num(u32);

thread_local! {
	static SLOT: RefCell<Option<Fresh<'static, Num>>> = const { RefCell::new(None) };
}

fn main() {
	with_scope(|s| {
		s.build(|b| {
			SLOT.with(|slot| *slot.borrow_mut() = Some(b.value(Num(2))));
			b.value(Num(1))
		});
	});
}
