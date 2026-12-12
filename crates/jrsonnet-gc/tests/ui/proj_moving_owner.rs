use jrsonnet_gc::{Leaf, Proj, with_scope};

#[derive(Leaf)]
struct Text(String);

fn main() {
	with_scope(|s| {
		let text = s.alloc(Text("a".to_owned()));
		let p = Proj::new(text).project(|t| t.0.as_str());
		drop(p);
	});
}
