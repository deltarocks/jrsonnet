use std::any::Any;

use jrsonnet_gc::{GcFree, Scope, Trace};
use jrsonnet_ir::function::{FunctionSignature, ParamDefault, ParamName, ParamParse};

use super::CallLocation;
use crate::{LocalVal, Result, Thunk, Val};

#[macro_export]
macro_rules! params {
	(@name unnamed) => { ParamName::Unnamed };
	(@name named $name:literal) => { ParamName::Named(::jrsonnet_gc::IStr::from($name)) };
	($($(#[$meta:meta])* [$kind:ident $(($lit:literal))? => $default:expr]),* $(,)?) => {
		thread_local! {
			static PARAMS: FunctionSignature = FunctionSignature::new([
				$($(#[$meta])* ParamParse::new(params!(@name $kind $($lit)?), $default)),*
			].into());
		}
	};
}

#[macro_export]
macro_rules! names {
	($($name:ident: $val:literal),* $(,)?) => {
		struct Names {
			$($name: ::jrsonnet_gc::IStr,)*
		}
		thread_local! {
			static NAMES: Names = Names {
				$($name: ::jrsonnet_gc::IStr::from($val)),*
			};
		}
		$(pub fn $name() -> ::jrsonnet_gc::IStr {
			NAMES.with(|n| n.$name.clone())
		})*
	}
}

/// Description of function defined by native code
///
/// Prefer to use #[builtin] macro, instead of manual implementation of this trait
pub trait Builtin: 'static {
	/// Function name to be used in stack traces
	fn name(&self) -> &str;
	/// Parameter names for named calls
	fn params(&self) -> FunctionSignature;
	/// Call the builtin
	fn call<'s>(
		&self,
		s: &mut Scope<'s>,
		loc: CallLocation<'_>,
		args: &[Option<Thunk<'s>>],
	) -> Result<LocalVal<'s>>;

	fn as_any(&self) -> &dyn Any;
}

jrsonnet_gc::gc_dyn!(dyn Builtin);

/// Builtins without captured state, which may be referenced without allocation
pub trait StaticBuiltin: Builtin + Sized {
	const INSTANCE: &'static &'static dyn Builtin;
}

#[derive(Trace)]
#[gc(drop = deferred, no_root)]
pub struct NativeCallback {
	#[gc(leaf)]
	pub(crate) params: FunctionSignature,
	#[gc(leaf)]
	handler: Box<dyn NativeCallbackHandler>,
}
impl NativeCallback {
	#[deprecated = "prefer using builtins directly, use this interface only for bindings"]
	pub fn new(params: Vec<String>, handler: impl NativeCallbackHandler) -> Self {
		Self {
			params: FunctionSignature::new(
				params
					.into_iter()
					.map(|n| ParamParse::new(ParamName::Named(n.into()), ParamDefault::None))
					.collect(),
			),
			handler: Box::new(handler),
		}
	}
}

impl Builtin for NativeCallback {
	fn name(&self) -> &'static str {
		// TODO: standard natives gets their names from definition
		// But builitins should already have them
		"<native>"
	}

	fn params(&self) -> FunctionSignature {
		self.params.clone()
	}

	fn call<'s>(
		&self,
		s: &mut Scope<'s>,
		_loc: CallLocation<'_>,
		args: &[Option<Thunk<'s>>],
	) -> Result<LocalVal<'s>> {
		let mut owned = Vec::with_capacity(args.len());
		for arg in args {
			let arg = arg.as_ref().expect("legacy natives have no default params");
			let value = arg.evaluate(s)?;
			owned.push(Val::from_val(s, &value));
		}
		let result = self.handler.call(&owned)?;
		Ok(result.to_val(s))
	}

	fn as_any(&self) -> &dyn Any {
		self
	}
}

pub trait NativeCallbackHandler: GcFree + 'static {
	fn call(&self, args: &[Val]) -> Result<Val>;
}
jrsonnet_gc::gc_free_dyn!(dyn NativeCallbackHandler);
