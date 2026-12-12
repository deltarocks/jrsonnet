use jrsonnet_gc::{GcFree, Member};

trait Handler: GcFree {
	fn call(&self);
}
jrsonnet_gc::gc_free_dyn!(dyn Handler);

struct Holder(Member<u32>);
impl Handler for Holder {
	fn call(&self) {}
}

fn main() {}
