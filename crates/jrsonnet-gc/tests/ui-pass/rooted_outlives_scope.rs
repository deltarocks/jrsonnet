use jrsonnet_gc::*;

#[derive(Trace)]
enum Val {
	Num(f64),
	Boxed(Member<f64>),
}

fn main() {
	let mut heap = Heap::new(Config::default()).unwrap();
	scope!(let s, &mut heap);
	let v;
	{
		v = ValRooted::Boxed(s.alloc(1.0f64));
	}
	let _ = (v, ValRooted::Num(0.0));
}
