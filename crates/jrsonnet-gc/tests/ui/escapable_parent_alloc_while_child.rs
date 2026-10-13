use jrsonnet_gc::*;

fn main() {
	with_scope(|s| {
		let kept = {
			scope!(let c, s, escapable);
			let v = c.alloc(1u32);
			let _parent = s.alloc(3u32);
			c.escape::<Member<u32>>(v)
		};
		assert_eq!(*kept, 1);
	});
}
