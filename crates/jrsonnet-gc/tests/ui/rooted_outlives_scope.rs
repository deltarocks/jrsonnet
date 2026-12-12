use jrsonnet_gc::*;

#[derive(Trace)]
enum Val {
	Num(f64),
	Boxed(Member<f64>),
}

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	let v;
	{
		scope!(let s, &mut heap);
		v = ValRooted::Boxed(s.alloc(1.0f64));
	}
	let _ = v;
}
