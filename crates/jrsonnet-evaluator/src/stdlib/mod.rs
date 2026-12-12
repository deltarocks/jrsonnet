// All builtins should return results
#![allow(clippy::unnecessary_wraps)]

use format::{format_arr, format_obj};
use jrsonnet_gc::Scope;

use crate::{LocalVal, Result, function::CallLocation, in_frame};

pub mod format;

pub fn std_format<'s>(s: &mut Scope<'s>, str: &str, vals: LocalVal<'s>) -> Result<String> {
	in_frame(
		CallLocation::native(),
		|| format!("std.format of {str}"),
		|| {
			Ok(match vals {
				LocalVal::Arr(vals) => {
					let mut items = Vec::with_capacity(vals.len());
					for i in 0..vals.len32() {
						items.push(vals.get32(s, i)?.expect("in bounds"));
					}
					format_arr(s, str, &items)?
				}
				LocalVal::Obj(obj) => format_obj(s, str, obj)?,
				o => format_arr(s, str, &[o])?,
			})
		},
	)
}
