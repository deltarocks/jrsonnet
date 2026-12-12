mod common;

use jrsonnet_evaluator::{
	ContextInitializer, FileImportResolver, InitialContextBuilder, LocalVal, Result, Source, State,
	Thunk,
	function::{CallLocation, LocalFunc, builtin, builtin::Builtin},
	trace::PathResolver,
	typed::FromUntyped,
};
use jrsonnet_gc::{Scope, with_scope};
use jrsonnet_stdlib::ContextInitializer as StdContextInitializer;

#[builtin]
fn a() -> u32 {
	1
}

#[test]
fn basic_function() -> Result<()> {
	let a: a = a {};
	let v = with_scope(|s| -> Result<u32> {
		let v = a.call(s, CallLocation::native(), &[])?;
		u32::from_untyped(s, v)
	})?;

	ensure_eq!(v, 1);
	Ok(())
}

#[builtin]
fn native_add(a: u32, b: u32) -> u32 {
	a + b
}
struct NativeAddContextInitializer;
impl ContextInitializer for NativeAddContextInitializer {
	fn populate<'s>(
		&self,
		_s: &mut Scope<'s>,
		_for_file: Source,
		builder: &mut InitialContextBuilder<'s>,
	) {
		builder.bind(
			"nativeAdd",
			Thunk::evaluated(LocalVal::function(native_add {})),
		);
	}

	fn as_any(&self) -> &dyn std::any::Any {
		self
	}
}

#[test]
fn call_from_code() -> Result<()> {
	let mut s = State::builder();
	s.context_initializer((
		StdContextInitializer::new(PathResolver::new_cwd_fallback()),
		NativeAddContextInitializer,
	))
	.import_resolver(FileImportResolver::default());
	let s = s.build();

	let v = s.evaluate_snippet(
		"snip".to_owned(),
		"
            assert nativeAdd(1, 2) == 3;
            assert nativeAdd(100, 200) == 300;
            null
        ",
	)?;
	ensure_val_eq!(v, ::jrsonnet_evaluator::Val::Null);
	Ok(())
}

#[builtin(fields(
    a: u32
))]
fn curried_add(this: &curried_add, b: u32) -> u32 {
	this.a + b
}

#[builtin]
fn curry_add<'s>(s: &mut Scope<'s>, a: u32) -> LocalFunc<'s> {
	LocalFunc::builtin(s, curried_add { a })
}
struct CurryAddContextInitializer;
impl ContextInitializer for CurryAddContextInitializer {
	fn populate<'s>(
		&self,
		_s: &mut Scope<'s>,
		_for_file: Source,
		builder: &mut InitialContextBuilder<'s>,
	) {
		builder.bind(
			"curryAdd",
			Thunk::evaluated(LocalVal::function(curry_add {})),
		);
	}

	fn as_any(&self) -> &dyn std::any::Any {
		self
	}
}

#[test]
fn nonstatic_builtin() -> Result<()> {
	let mut s = State::builder();
	s.context_initializer((
		StdContextInitializer::new(PathResolver::new_cwd_fallback()),
		CurryAddContextInitializer,
	))
	.import_resolver(FileImportResolver::default());
	let s = s.build();

	let v = s.evaluate_snippet(
		"snip".to_owned(),
		"
            local a = curryAdd(1);
            local b = curryAdd(4);

            assert a(2) == 3;
            assert a(200) == 201;

            assert b(2) == 6;
            assert b(200) == 204;
            null
        ",
	)?;
	ensure_val_eq!(v, ::jrsonnet_evaluator::Val::Null);
	Ok(())
}
