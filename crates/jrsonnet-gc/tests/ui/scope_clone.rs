use jrsonnet_gc::*;

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let s2 = s.clone();
	let _ = s2;
}
