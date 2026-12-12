use jrsonnet_gc::*;

fn main() {
	with_scope(|s| {
		let mut leak = None;
		{
			scope!(let c, s);
			leak = Some(c.alloc(1u32));
		}
		with_scope(|_| collect());
		assert_eq!(*leak.unwrap(), 1);
	});
}
