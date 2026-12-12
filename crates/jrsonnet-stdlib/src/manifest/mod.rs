mod ini;
mod python;
mod toml;
mod xml;
mod yaml;

pub use ini::IniFormat;
use jrsonnet_evaluator::{
	LocalObj, LocalVal, Result,
	function::builtin,
	manifest::{JsonFormat, YamlStreamFormat, escape_string_json},
};
use jrsonnet_gc::{IStr, Scope};
pub use python::{PythonFormat, PythonVarsFormat};
pub use toml::TomlFormat;
pub use xml::XmlJsonmlFormat;
pub use yaml::YamlFormat;

#[builtin]
pub fn builtin_escape_string_json(str_: IStr) -> Result<String> {
	Ok(escape_string_json(&str_))
}

#[builtin]
pub fn builtin_escape_string_python(str: IStr) -> Result<String> {
	Ok(escape_string_json(&str))
}

#[builtin]
pub fn builtin_manifest_json_ex<'s>(
	s: &mut Scope<'s>,
	value: LocalVal<'s>,
	indent: String,
	newline: Option<IStr>,
	key_val_sep: Option<IStr>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Result<String> {
	let newline = newline.as_deref().unwrap_or("\n");
	let key_val_sep = key_val_sep.as_deref().unwrap_or(": ");
	value.manifest(
		s,
		JsonFormat::std_to_json(
			indent,
			newline,
			key_val_sep,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		),
	)
}

#[builtin]
pub fn builtin_manifest_json<'s>(
	s: &mut Scope<'s>,
	value: LocalVal<'s>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Result<String> {
	builtin_manifest_json_ex(
		s,
		value,
		"    ".to_owned(),
		None,
		None,
		#[cfg(feature = "exp-preserve-order")]
		preserve_order,
	)
}

#[builtin]
pub fn builtin_manifest_json_minified<'s>(
	s: &mut Scope<'s>,
	value: LocalVal<'s>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Result<String> {
	value.manifest(
		s,
		JsonFormat::minify(
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		),
	)
}

#[builtin]
pub fn builtin_manifest_yaml_doc<'s>(
	s: &mut Scope<'s>,
	value: LocalVal<'s>,
	#[default(false)] indent_array_in_object: bool,
	#[default(true)] quote_keys: bool,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Result<String> {
	value.manifest(
		s,
		YamlFormat::std_to_yaml(
			indent_array_in_object,
			quote_keys,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		),
	)
}

#[builtin]
#[allow(clippy::fn_params_excessive_bools)]
pub fn builtin_manifest_yaml_stream<'s>(
	s: &mut Scope<'s>,
	value: LocalVal<'s>,
	#[default(false)] indent_array_in_object: bool,
	#[default(true)] c_document_end: bool,
	#[default(true)] quote_keys: bool,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Result<String> {
	value.manifest(
		s,
		YamlStreamFormat::std_yaml_stream(
			YamlFormat::std_to_yaml(
				indent_array_in_object,
				quote_keys,
				#[cfg(feature = "exp-preserve-order")]
				preserve_order,
			),
			c_document_end,
		),
	)
}

#[builtin]
pub fn builtin_manifest_toml_ex<'s>(
	s: &mut Scope<'s>,
	value: LocalObj<'s>,
	indent: String,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Result<String> {
	LocalVal::Obj(value).manifest(
		s,
		TomlFormat::std_to_toml(
			indent,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		),
	)
}

#[builtin]
pub fn builtin_manifest_toml<'s>(
	s: &mut Scope<'s>,
	value: LocalObj<'s>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Result<String> {
	builtin_manifest_toml_ex(
		s,
		value,
		"  ".to_owned(),
		#[cfg(feature = "exp-preserve-order")]
		preserve_order,
	)
}

#[builtin]
pub fn builtin_to_string<'s>(s: &mut Scope<'s>, a: LocalVal<'s>) -> Result<IStr> {
	a.to_string(s)
}

#[builtin]
pub fn builtin_manifest_python<'s>(
	s: &mut Scope<'s>,
	v: LocalVal<'s>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Result<String> {
	v.manifest(
		s,
		PythonFormat::std(
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		),
	)
}
#[builtin]
pub fn builtin_manifest_python_vars<'s>(
	s: &mut Scope<'s>,
	conf: LocalVal<'s>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Result<String> {
	conf.manifest(
		s,
		PythonVarsFormat::std(
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		),
	)
}

#[builtin]
pub fn builtin_escape_string_xml(str_: String) -> String {
	xml::escape_string_xml(str_.as_str())
}

#[builtin]
pub fn builtin_manifest_xml_jsonml<'s>(s: &mut Scope<'s>, value: LocalVal<'s>) -> Result<String> {
	value.manifest(s, XmlJsonmlFormat::std_to_xml())
}

#[builtin]
pub fn builtin_manifest_ini<'s>(
	s: &mut Scope<'s>,
	ini: LocalVal<'s>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Result<String> {
	ini.manifest(
		s,
		IniFormat::std(
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		),
	)
}
