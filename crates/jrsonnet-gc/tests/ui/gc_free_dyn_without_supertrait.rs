trait Handler {
	fn call(&self);
}
jrsonnet_gc::gc_free_dyn!(dyn Handler);

fn main() {}
