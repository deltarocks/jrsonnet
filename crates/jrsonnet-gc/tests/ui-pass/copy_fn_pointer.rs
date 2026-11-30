use jrsonnet_gc::{Member, Scope, Trace, with_scope};

#[derive(Trace)]
struct Callback {
	target: Member<u32>,
	#[gc(copy)]
	call: for<'s> fn(&mut Scope<'s>) -> u32,
}

fn seven(_: &mut Scope<'_>) -> u32 {
	7
}

fn main() {
	with_scope(|s| {
		let target = s.alloc(1u32);
		let cb = s.alloc(CallbackRooted { target, call: seven });
		let call = cb.call;
		assert_eq!(call(s), 7);
	});
}
