use std::{collections::HashMap, hash::BuildHasher};

use jrsonnet_gc::{IStr, Scope};
use jrsonnet_ir::{SourceFifo, SourcePath};

use crate::{
	LocalVal, Result, Thunk, Val, ensure_sufficient_stack,
	function::{CallLocation, PreparedFuncVal},
	in_description_frame, with_state,
};

#[derive(Clone)]
pub enum TlaArg {
	String(IStr),
	LocalVal(Val),
	Import(String),
	ImportStr(String),
	InlineCode(String),
}
impl TlaArg {
	pub fn evaluate_tailstrict<'s>(&self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		ensure_sufficient_stack(|| match self {
			Self::String(str) => Ok(LocalVal::string(str.clone())),
			Self::LocalVal(val) => Ok(val.to_val(s)),
			Self::Import(p) => with_state(|state| {
				let resolved = state.resolve_from_default(&p.as_str())?;
				state.import_resolved_in(s, resolved)
			}),
			Self::ImportStr(p) => with_state(|state| {
				let resolved = state.resolve_from_default(&p.as_str())?;
				state.import_resolved_str(resolved).map(LocalVal::string)
			}),
			Self::InlineCode(p) => with_state(|state| {
				let resolved =
					SourcePath::new(SourceFifo("<inline code>".to_owned(), p.as_bytes().into()));
				state.import_resolved_in(s, resolved)
			}),
		})
	}
	pub fn evaluate<'s>(&self, s: &mut Scope<'s>) -> Result<Thunk<'s>> {
		match self {
			Self::String(str) => Ok(Thunk::evaluated(LocalVal::string(str.clone()))),
			Self::LocalVal(val) => Ok(Thunk::evaluated(val.to_val(s))),
			Self::Import(p) => with_state(|state| {
				let resolved = state.resolve_from_default(&p.as_str())?;
				Ok(Thunk::memoized(s, (resolved,), |s, (resolved,)| {
					with_state(|state| state.import_resolved_in(s, resolved))
				}))
			}),
			Self::ImportStr(p) => with_state(|state| {
				let resolved = state.resolve_from_default(&p.as_str())?;
				Ok(Thunk::memoized(s, (resolved,), |_s, (resolved,)| {
					with_state(|state| state.import_resolved_str(resolved).map(LocalVal::string))
				}))
			}),
			Self::InlineCode(p) => {
				let resolved =
					SourcePath::new(SourceFifo("<inline code>".to_owned(), p.as_bytes().into()));
				Ok(Thunk::memoized(s, (resolved,), |s, (resolved,)| {
					with_state(|state| state.import_resolved_in(s, resolved))
				}))
			}
		}
	}
}

pub fn apply_tla_in<'s, H: BuildHasher>(
	s: &mut Scope<'s>,
	args: &HashMap<IStr, TlaArg, H>,
	val: LocalVal<'s>,
) -> Result<LocalVal<'s>> {
	Ok(if let LocalVal::Func(func) = val {
		in_description_frame(
			|| "during TLA call".to_owned(),
			|| {
				let mut names = Vec::with_capacity(args.len());
				let mut values = Vec::with_capacity(args.len());
				for (name, value) in args {
					names.push(name.clone());
					values.push(value.evaluate(s)?);
				}
				let prepared = PreparedFuncVal::new(func, 0, &names)?;
				prepared.call(s, CallLocation::native(), &[], &values)
			},
		)?
	} else {
		val
	})
}
