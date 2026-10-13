use jrsonnet_gc::*;

#[derive(Trace)]
struct Node {
	next: Option<Member<Node>>,
	id: u32,
}

fn link<'s>(s: &mut Scope<'s>, prev: Local<'s, Node>) -> Local<'s, Node> {
	s.alloc(NodeRooted {
		next: Some(prev),
		id: prev.id + 1,
	})
}

fn sum_in_child<'s>(s: &mut Scope<'s>, parent: Local<'s, u32>) -> u32 {
	scope!(let c, s);
	let child = c.alloc(2u32);
	*parent + *child
}

fn escape_to_parent<'s>(s: &mut Scope<'s>, parent: Local<'s, u32>) -> Local<'s, u32> {
	scope!(let c, s, escapable);
	let _garbage = c.alloc(0u32);
	let v = c.alloc(*parent + 10);
	c.escape::<Member<u32>>(v)
}

fn try_escape<'s>(s: &mut Scope<'s>, fail: bool) -> Result<Local<'s, u32>, String> {
	scope!(let c, s, escapable);
	let v = c.alloc(5u32);
	if fail {
		return Err("failed".into());
	}
	Ok(c.escape::<Member<u32>>(v))
}

fn main() {
	with_scope(|s| {
		let parent = s.alloc(1u32);
		assert_eq!(sum_in_child(s, parent), 3);
		let escaped = escape_to_parent(s, parent);
		assert!(try_escape(s, true).is_err());
		let ok = try_escape(s, false).unwrap();
		with_scope(|_| collect());
		collect();
		assert_eq!(*escaped, 11);
		assert_eq!(*parent, 1);
		assert_eq!(*ok, 5);

		let first = s.alloc(NodeRooted { next: None, id: 0 });
		let last = {
			scope!(let c, s, escapable);
			let mid = link(c, first);
			let end = {
				scope!(let c2, c, escapable);
				let end = link(c2, mid);
				c2.escape::<Member<Node>>(end)
			};
			c.escape::<Member<Node>>(end)
		};
		let depth = {
			scope!(let c, s);
			link(c, last).id
		};
		let again = {
			scope!(let c, s, escapable);
			let adopted = c.adopt::<Member<Node>>(first);
			c.escape::<Member<Node>>(adopted)
		};
		let mut sum = 0;
		for i in 0..10u32 {
			scope!(let c, s);
			sum += *c.alloc(i);
		}
		collect();
		assert_eq!(last.id, 2);
		assert_eq!(last.next.as_ref().map(|m| m.root(s).id), Some(1));
		assert_eq!(depth, 3);
		assert_eq!(sum, 45);
		assert!(Local::ptr_eq(again, first));
	});
}
