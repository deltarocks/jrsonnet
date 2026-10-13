use jrsonnet_gc::*;

#[derive(Trace)]
#[gc(drop = send)]
struct Pair<A, B> {
	a: A,
	b: B,
}

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let p = s.alloc_as::<Pair<String, u32>>(PairRooted {
		a: String::new(),
		b: 1,
	});
	assert_eq!(p.b, 1);
}
