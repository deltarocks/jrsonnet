use jrsonnet_evaluator::{
	LocalVal, Result, bail,
	manifest::{ManifestFormat, ToStringFormat, escape_string_json_buf},
};
use jrsonnet_gc::{Scope, scope};

pub struct PythonFormat {
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
}

impl PythonFormat {
	pub fn std(#[cfg(feature = "exp-preserve-order")] preserve_order: bool) -> Self {
		Self {
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		}
	}
}

impl ManifestFormat for PythonFormat {
	fn manifest_buf<'s>(
		&self,
		s: &mut Scope<'s>,
		val: &LocalVal<'s>,
		buf: &mut String,
	) -> Result<()> {
		match val {
			LocalVal::Bool(true) => buf.push_str("True"),
			LocalVal::Bool(false) => buf.push_str("False"),
			LocalVal::Null => buf.push_str("None"),
			LocalVal::Str(str) => escape_string_json_buf(&str.to_string(), buf),
			LocalVal::Num(_) => ToStringFormat.manifest_buf(s, val, buf)?,
			#[cfg(feature = "exp-bigint")]
			LocalVal::BigInt(_) => ToStringFormat.manifest_buf(s, val, buf)?,
			LocalVal::Arr(arr) => {
				buf.push('[');
				for i in 0..arr.len32() {
					if i != 0 {
						buf.push_str(", ");
					}
					scope!(let c, s);
					let el = arr.get32(c, i)?.expect("in bounds");
					self.manifest_buf(c, &el, buf)?;
				}
				buf.push(']');
			}
			LocalVal::Obj(obj) => {
				obj.run_assertions(s)?;
				buf.push('{');
				let fields = obj.fields(
					s,
					#[cfg(feature = "exp-preserve-order")]
					self.preserve_order,
				);
				for (i, field) in fields.into_iter().enumerate() {
					if i != 0 {
						buf.push_str(", ");
					}
					escape_string_json_buf(&field, buf);
					buf.push_str(": ");
					scope!(let c, s);
					let value = obj.get(c, field)?.expect("field exists");
					self.manifest_buf(c, &value, buf)?;
				}
				buf.push('}');
			}
			LocalVal::Func(_) => bail!("tried to manifest function"),
		}
		Ok(())
	}
}

pub struct PythonVarsFormat {
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
}

impl PythonVarsFormat {
	pub fn std(#[cfg(feature = "exp-preserve-order")] preserve_order: bool) -> Self {
		Self {
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		}
	}
}

impl ManifestFormat for PythonVarsFormat {
	fn manifest_buf<'s>(
		&self,
		s: &mut Scope<'s>,
		val: &LocalVal<'s>,
		buf: &mut String,
	) -> Result<()> {
		let inner = PythonFormat {
			#[cfg(feature = "exp-preserve-order")]
			preserve_order: self.preserve_order,
		};
		let LocalVal::Obj(obj) = val else {
			bail!("python vars root should be object");
		};
		obj.run_assertions(s)?;

		let fields = obj.fields(
			s,
			#[cfg(feature = "exp-preserve-order")]
			self.preserve_order,
		);

		for field in fields {
			// Yep, no escaping
			buf.push_str(&field);
			buf.push_str(" = ");
			scope!(let c, s);
			let value = obj.get(c, field)?.expect("field exists");
			inner.manifest_buf(c, &value, buf)?;
			buf.push('\n');
		}
		Ok(())
	}
}
