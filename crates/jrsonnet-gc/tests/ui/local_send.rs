use jrsonnet_gc::*;

fn need_send<T: Send>(_: T) {}

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	need_send(s.alloc(1u32));
}
