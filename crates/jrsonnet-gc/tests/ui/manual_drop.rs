use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(drop = deferred)]
struct Holder {
	m: Member<u32>,
}

impl Drop for Holder {
	fn drop(&mut self) {
		let _ = Member::ptr_eq(&self.m, &self.m);
	}
}

fn main() {}
