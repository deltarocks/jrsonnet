use jrsonnet_gc::*;

fn main() {
	let _m: Member<u32> = Member {
		ptr: std::ptr::NonNull::dangling(),
		_marker: std::marker::PhantomData,
	};
}
