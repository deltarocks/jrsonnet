use jrsonnet_gc::*;

fn main() {
	let n = with_scope(|s| {
		let kept = {
			scope!(let c, s, escapable);
			let v = c.alloc(1u32);
			c.escape::<Member<u32>>(v)
		};
		with_scope(|_| collect());
		*kept
	});
	assert_eq!(n, 1);
}
