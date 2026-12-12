use jrsonnet_evaluator::{
	LocalObj, LocalObjBuilder, function::builtin, gc::WithCapacityExt as _, rustc_hash::FxHashSet,
	val::LocalArr,
};
use jrsonnet_gc::{IStr, Scope};

#[builtin]
pub fn builtin_object_fields_ex(
	s: &Scope<'_>,
	obj: LocalObj<'_>,
	hidden: bool,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Vec<IStr> {
	obj.fields_ex(
		s,
		hidden,
		#[cfg(feature = "exp-preserve-order")]
		preserve_order,
	)
}

#[builtin]
pub fn builtin_object_fields(
	s: &Scope<'_>,
	o: LocalObj<'_>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Vec<IStr> {
	builtin_object_fields_ex(
		s,
		o,
		false,
		#[cfg(feature = "exp-preserve-order")]
		preserve_order,
	)
}

#[builtin]
pub fn builtin_object_fields_all(
	s: &Scope<'_>,
	o: LocalObj<'_>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> Vec<IStr> {
	builtin_object_fields_ex(
		s,
		o,
		true,
		#[cfg(feature = "exp-preserve-order")]
		preserve_order,
	)
}

pub fn builtin_object_values_ex<'s>(
	s: &mut Scope<'s>,
	o: LocalObj<'s>,
	include_hidden: bool,

	#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
) -> LocalArr<'s> {
	o.values_ex(
		s,
		include_hidden,
		#[cfg(feature = "exp-preserve-order")]
		preserve_order,
	)
}
#[builtin]
pub fn builtin_object_values<'s>(
	s: &mut Scope<'s>,
	o: LocalObj<'s>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> LocalArr<'s> {
	builtin_object_values_ex(
		s,
		o,
		false,
		#[cfg(feature = "exp-preserve-order")]
		preserve_order,
	)
}
#[builtin]
pub fn builtin_object_values_all<'s>(
	s: &mut Scope<'s>,
	o: LocalObj<'s>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> LocalArr<'s> {
	builtin_object_values_ex(
		s,
		o,
		true,
		#[cfg(feature = "exp-preserve-order")]
		preserve_order,
	)
}

pub fn builtin_object_keys_values_ex<'s>(
	s: &mut Scope<'s>,
	o: LocalObj<'s>,
	include_hidden: bool,

	#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
) -> LocalArr<'s> {
	o.key_values_ex(
		s,
		include_hidden,
		#[cfg(feature = "exp-preserve-order")]
		preserve_order,
	)
}
#[builtin]
pub fn builtin_object_keys_values<'s>(
	s: &mut Scope<'s>,
	o: LocalObj<'s>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> LocalArr<'s> {
	builtin_object_keys_values_ex(
		s,
		o,
		false,
		#[cfg(feature = "exp-preserve-order")]
		preserve_order,
	)
}
#[builtin]
pub fn builtin_object_keys_values_all<'s>(
	s: &mut Scope<'s>,
	o: LocalObj<'s>,

	#[default(false)]
	#[cfg(feature = "exp-preserve-order")]
	preserve_order: bool,
) -> LocalArr<'s> {
	builtin_object_keys_values_ex(
		s,
		o,
		true,
		#[cfg(feature = "exp-preserve-order")]
		preserve_order,
	)
}

#[builtin]
pub fn builtin_object_has_ex(
	s: &Scope<'_>,
	obj: LocalObj<'_>,
	fname: jrsonnet_evaluator::val::StrValue<'_>,
	hidden: bool,
) -> bool {
	fname
		.lookup()
		.is_some_and(|f| obj.has_field_ex(s, f, hidden))
}

#[builtin]
pub fn builtin_object_has(
	s: &Scope<'_>,
	o: LocalObj<'_>,
	f: jrsonnet_evaluator::val::StrValue<'_>,
) -> bool {
	f.lookup().is_some_and(|f| o.has_field(s, f))
}

#[builtin]
pub fn builtin_object_has_all(
	s: &Scope<'_>,
	o: LocalObj<'_>,
	f: jrsonnet_evaluator::val::StrValue<'_>,
) -> bool {
	f.lookup().is_some_and(|f| o.has_field_include_hidden(s, f))
}

#[builtin]
pub fn builtin_object_remove_key<'s>(
	s: &mut Scope<'s>,
	obj: LocalObj<'s>,
	key: IStr,
) -> LocalObj<'s> {
	let mut omit = FxHashSet::with_capacity(1);
	omit.insert(key);

	let mut out = LocalObjBuilder::new();
	out.with_super(obj).with_fields_omitted(s, omit);
	out.build(s)
}
