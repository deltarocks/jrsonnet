use std::num::NonZeroU32;

use jrsonnet_evaluator::{State, Val, manifest::JsonFormat};
use jrsonnet_gc::{Config, configure_thread, stats};

fn eval(state: &State, code: &str) -> jrsonnet_evaluator::Result<String> {
	state
		.evaluate_snippet("<test>", code)?
		.manifest(JsonFormat::cli(
			0,
			#[cfg(feature = "exp-preserve-order")]
			false,
		))
}

#[test]
fn stress() {
	configure_thread(Config {
		stress_every: NonZeroU32::new(1),
		poison_freed: true,
		..Config::default()
	})
	.expect("heap is not used yet");
	let state = State::default();
	let cases = [
		("1 + 2", "3"),
		(
			"local a = {x: 1, y: self.x + 1}; [a.y, (a + {x: 5}).y]",
			"[2,6]",
		),
		("[x * 2 for x in [1, 2, 3] if x != 2]", "[2,6]"),
		(
			"[[x, y] for x in [1, 2] for y in [x, x * 10]]",
			"[[1,1],[1,10],[2,2],[2,20]]",
		),
		(
			"local f(n) = if n == 0 then [] else [n] + f(n - 1); f(5)",
			"[5,4,3,2,1]",
		),
		(
			"{[k]: k + 'x' for k in ['a', 'b']}",
			r#"{"a":"ax","b":"bx"}"#,
		),
		(
			"{[k]: self.base + k for k in ['a', 'b']} + {base:: 'z'}",
			r#"{"a":"za","b":"zb"}"#,
		),
		(
			"local o = {a: 1} + {b: super.a + 1, c:: 3}; [o.b, o.c, 'c' in o]",
			"[2,3,true]",
		),
		(
			"local fib(n) = if n < 2 then n else fib(n - 1) + fib(n - 2); fib(15)",
			"610",
		),
		("'%d-%s' % [1, 'x']", r#""1-x""#),
		("local x = [1, 2, 3]; x[1:]", "[2,3]"),
		("assert 1 == 1; 'ok'", r#""ok""#),
		("{assert self.a > 0, a: 1}", r#"{"a":1}"#),
		(
			"local f = function(a, b=2) a + b; [f(1), f(1, b=5)]",
			"[3,6]",
		),
		("[1, {a: [2]}] == [1, {a: [2]}]", "true"),
		("local l = {local u = self.v * 2, v: 3, w: u + 1}; l.w", "7"),
		(
			"local acc(n, a) = if n == 0 then a else acc(n - 1, a + [n]); acc(50, [])[49]",
			"1",
		),
		("[1, 2][5]", ""),
		("{a: {b: [1, {c: 'd'}]}}.a.b[1].c", r#""d""#),
		(
			"local s = 'abc'; [s[1], s + 1, 1 + s]",
			r#"["b","abc1","1abc"]"#,
		),
	];
	for (code, expected) in cases {
		if expected.is_empty() {
			assert!(eval(&state, code).is_err(), "{code} should fail");
			continue;
		}
		let got = eval(&state, code).unwrap_or_else(|e| panic!("{code}: {e}"));
		assert_eq!(got, expected, "{code}");
	}

	let err = eval(&state, "error 'boom'").expect_err("error statement");
	assert!(err.to_string().contains("boom"), "{err}");

	let owned = state
		.evaluate_snippet("<test>", "{a: [1, 2], f(x): x + 1}")
		.expect("evaluates");
	let obj = owned.as_obj().expect("object");
	jrsonnet_gc::collect();
	let a = obj.get("a".into()).expect("no error").expect("exists");
	assert_eq!(a.as_arr().expect("array").len(), 2);
	let Val::Func(f) = obj.get("f".into()).expect("no error").expect("exists") else {
		panic!("function expected");
	};
	let r = f.call(&[Val::num(41)], &[]).expect("call");
	assert_eq!(r.as_num(), Some(42.0));

	assert!(stats().expect("heap exists").gcs > 0);
}
