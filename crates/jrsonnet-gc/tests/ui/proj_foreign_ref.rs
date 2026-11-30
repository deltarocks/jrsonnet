use jrsonnet_gc::{Leaf, Local, Proj, with_scope};

#[derive(Leaf)]
#[leaf(non_moving)]
struct Text(String);

fn main() {
	with_scope(|s| {
		let text = s.alloc(Text("a".to_owned()));
		let other = Local::into_ref(s.alloc(Text("b".to_owned())));
		let p = Proj::new(text).project(|_| other.0.as_str());
		drop(p);
	});
}
