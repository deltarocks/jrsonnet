use jrsonnet_gc::*;

#[derive(Clone)]
struct Raw(*const u8);
unsafe_leaf!(Raw);
unsafe impl SendDrop for Raw {}

#[derive(Trace)]
#[gc(leaf, no_root, drop = deferred)]
struct Handle(Raw);

impl Drop for Handle {
	fn drop(&mut self) {}
}

fn main() {}
