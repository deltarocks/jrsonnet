use jrsonnet_evaluator::{
	Error, LocalVal, Result, Thunk,
	function::{LocalFunc, NativeFn},
	typed::{ComplexValType, FromUntyped, Typed, ValType},
};
use jrsonnet_gc::Scope;

type PreparedKeyF<'s> = NativeFn!((Thunk<'s>) -> LocalVal<'s>);

#[derive(Default, Clone)]
pub enum KeyF<'s> {
	#[default]
	Identity,
	Prepared(PreparedKeyF<'s>),
	PrepareFailure(Error),
}
impl<'s> KeyF<'s> {
	pub fn is_identity(&self) -> bool {
		matches!(self, Self::Identity)
	}
	fn new(val: LocalFunc<'s>) -> Self {
		if val.is_identity() {
			Self::Identity
		} else {
			PreparedKeyF::try_from(val).map_or_else(Self::PrepareFailure, Self::Prepared)
		}
	}
	pub fn eval(&self, s: &mut Scope<'s>, val: impl Into<Thunk<'s>>) -> Result<LocalVal<'s>> {
		match self {
			KeyF::Identity => val.into().evaluate(s),
			KeyF::Prepared(p) => p.call(s, val.into()),
			KeyF::PrepareFailure(e) => Err(e.clone()),
		}
	}
}

impl Typed for KeyF<'_> {
	const TYPE: &'static ComplexValType = &ComplexValType::Simple(ValType::Func);
}
impl<'s> FromUntyped<'s> for KeyF<'s> {
	fn from_untyped(s: &mut Scope<'s>, untyped: LocalVal<'s>) -> Result<Self> {
		LocalFunc::from_untyped(s, untyped).map(Self::new)
	}
}
