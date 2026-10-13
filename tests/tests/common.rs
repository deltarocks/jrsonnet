use jrsonnet_evaluator::{
	ContextInitializer as ContextInitializerT, InitialContextBuilder, LocalObjBuilder, LocalVal,
	Result, Source, Thunk, bail,
	function::{LocalFunc, builtin},
};
use jrsonnet_gc::Scope;

#[macro_export]
macro_rules! ensure_eq {
	($a:expr, $b:expr $(,)?) => {{
		let a = &$a;
		let b = &$b;
		if a != b {
			::jrsonnet_evaluator::bail!("assertion failed: a != b\na={a:#?}\nb={b:#?}")
		}
	}};
}

#[macro_export]
macro_rules! ensure {
	($v:expr $(,)?) => {
		if !$v {
			::jrsonnet_evaluator::bail!("assertion failed: {}", stringify!($v))
		}
	};
}

#[macro_export]
macro_rules! ensure_val_eq {
	($a:expr, $b:expr) => {{
		if !::jrsonnet_evaluator::Val::equals(&$a, &$b)? {
			use jrsonnet_evaluator::manifest::JsonFormat;
			::jrsonnet_evaluator::bail!(
				"assertion failed: a != b\na={:#?}\nb={:#?}",
				$a.manifest(JsonFormat::default())?,
				$b.manifest(JsonFormat::default())?,
			)
		}
	}};
}

#[builtin]
#[allow(dead_code)]
fn assert_throw<'s>(s: &mut Scope<'s>, lazy: Thunk<'s>, message: String) -> Result<bool> {
	match lazy.evaluate(s) {
		Ok(_) => {
			bail!("expected argument to throw on evaluation, but it returned instead")
		}
		Err(e) => {
			let error = format!("{}", e.error());
			ensure_eq!(message, error);
		}
	}
	Ok(true)
}

#[builtin]
#[allow(dead_code)]
fn param_names(fun: LocalFunc<'_>) -> Vec<String> {
	fun.params()
		.iter()
		.map(|v| v.name().as_str().unwrap_or("<unnamed>").to_owned())
		.collect()
}

#[allow(dead_code)]
pub struct ContextInitializer;
impl ContextInitializerT for ContextInitializer {
	fn populate<'s>(
		&self,
		s: &mut Scope<'s>,
		_for_file: Source,
		builder: &mut InitialContextBuilder<'s>,
	) {
		let mut bobj = LocalObjBuilder::new();
		bobj.method("assertThrow", assert_throw {});
		bobj.method("paramNames", param_names {});
		bobj.field("expPreserveOrder")
			.value(cfg!(feature = "exp-preserve-order"));
		bobj.field("expBigint").value(cfg!(feature = "exp-bigint"));
		bobj.field("expRegexp").value(cfg!(feature = "exp-regex"));

		let obj = bobj.build(s);
		builder.bind("test", Thunk::evaluated(LocalVal::Obj(obj)));
	}

	fn as_any(&self) -> &dyn std::any::Any {
		self
	}
}
