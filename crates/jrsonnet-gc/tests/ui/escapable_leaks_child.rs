use jrsonnet_gc::*;

fn main() {
	with_scope(|s| {
		let mut leak = None;
		let kept = {
			scope!(let c, s, escapable);
			leak = Some(c.alloc(2u32));
			let v = c.alloc(1u32);
			c.escape::<Member<u32>>(v)
		};
		with_scope(|_| collect());
		assert_eq!(*kept, 1);
		assert_eq!(*leak.unwrap(), 2);
	});
}
