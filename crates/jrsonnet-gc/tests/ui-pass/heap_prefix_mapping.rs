use std::rc::Rc;

use jrsonnet_gc::*;

#[derive(Leaf, Clone, Debug, PartialEq)]
struct Span {
	file: Rc<str>,
	from: u32,
}

#[derive(Leaf)]
enum Expr {
	Lit(u32),
	Add(Box<Expr>, Box<Expr>),
	At(Span),
}

#[derive(Trace)]
#[gc(rooted_derive(Clone, Copy))]
struct HeapObj(Member<ObjInner>);

#[derive(Trace)]
#[gc(drop = deferred)]
struct ObjInner {
	name: String,
	label: &'static str,
	#[gc(leaf)]
	span: Span,
	expr: Rc<Expr>,
	parent: Option<HeapObj>,
}

#[derive(Trace)]
#[gc(drop = deferred, rooted_derive(Clone))]
enum HeapVal {
	Null,
	Str(String),
	Obj(HeapObj),
	Many(Vec<HeapVal>),
}

fn depth(v: &Val<'_>) -> usize {
	match v {
		Val::Many(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
		Val::Obj(_) | Val::Null | Val::Str(_) => 0,
	}
}

fn main() {
	with_scope(|s| {
		let span = Span {
			file: "a.jsonnet".into(),
			from: 3,
		};
		let expr = Rc::new(Expr::Add(
			Box::new(Expr::Lit(1)),
			Box::new(Expr::At(span.clone())),
		));
		let root = s.alloc(ObjInnerRooted {
			name: "root".into(),
			label: "r",
			span: span.clone(),
			expr: expr.clone(),
			parent: None,
		});
		let child = s.alloc(ObjInnerRooted {
			name: "child".into(),
			label: "c",
			span,
			expr,
			parent: Some(Obj(root)),
		});
		let v = Val::Many(vec![Val::Obj(Obj(child)), Val::Null, Val::Str("x".into())]);
		let cell = s.alloc_as::<GcCell<HeapVal>>(v.clone());
		let env = s.alloc((child, Rc::new(5u32), Some(root)));
		collect();
		assert_eq!(depth(&cell.get(s)), 1);
		assert_eq!(
			env.0.get(s).parent.as_ref().map(|p| p.0.get(s).name.as_str()),
			Some("root")
		);
		assert_eq!(*env.1, 5);
		assert_eq!(child.label, "c");
		assert!(matches!(&*child.expr, Expr::Add(..)));
		let _ = depth(&v);
	});
}
