use std::{fmt, mem, ops::ControlFlow};

use jrsonnet_gc::{IStr, Local, OptMember, Scope, Trace};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{
	BoundField, EnumFields, EnumFieldsHandler, FieldVisibility, GetFor, HasFieldIncludeHidden,
	HeapObjMember, LocalObj, ObjMember, ObjMemberBuilder, ObjectAssertion, ObjectCore,
	OmitFieldsCore, SupThis, alloc_obj,
	ordering::{FieldIndex, SuperDepth},
};
use crate::{
	LocalVal, MaybeUnbound, Result, Thunk, bail,
	error::ErrorKind::*,
	function::{CallLocation, LocalFunc},
	gc::WithCapacityExt as _,
	in_frame,
};

#[allow(clippy::module_name_repetitions)]
#[derive(Trace)]
#[gc(drop = deferred, no_root, leaves(FieldIndex))]
pub struct OopObject {
	assertion: OptMember<dyn ObjectAssertion>,
	this_entries: FxHashMap<IStr, (HeapObjMember, FieldIndex)>,
}
impl fmt::Debug for OopObject {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("OopObject")
			.field("this_entries", &self.this_entries)
			.finish_non_exhaustive()
	}
}
impl OopObjectRooted<'_> {
	fn is_empty(&self) -> bool {
		self.assertion.is_none() && self.this_entries.is_empty()
	}
}

impl ObjectCore for OopObject {
	fn enum_fields_core(
		&self,
		_s: &Scope<'_>,
		super_depth: &mut SuperDepth,
		handler: &mut EnumFieldsHandler<'_>,
	) -> bool {
		for (name, (member, idx)) in &self.this_entries {
			if matches!(
				handler(
					*super_depth,
					*idx,
					name.clone(),
					EnumFields::Normal(member.flags.visibility()),
				),
				ControlFlow::Break(())
			) {
				return false;
			}
		}
		true
	}

	fn has_field_include_hidden_core(&self, _s: &Scope<'_>, name: IStr) -> HasFieldIncludeHidden {
		if self.this_entries.contains_key(&name) {
			HasFieldIncludeHidden::Exists
		} else {
			HasFieldIncludeHidden::NotFound
		}
	}

	fn get_for_core<'s>(
		&self,
		s: &mut Scope<'s>,
		key: IStr,
		sup_this: SupThis<'s>,
		omit_only: bool,
	) -> Result<GetFor<'s>> {
		if omit_only {
			return Ok(GetFor::NotFound);
		}
		match self.this_entries.get(&key) {
			Some((k, _)) => {
				let v = k.invoke.evaluate(s, sup_this)?;
				Ok(if k.flags.add() {
					GetFor::SuperPlus(v)
				} else {
					GetFor::Final(v)
				})
			}
			None => Ok(GetFor::NotFound),
		}
	}
	fn field_visibility_core(&self, _s: &Scope<'_>, name: IStr) -> FieldVisibility {
		self.this_entries
			.get(&name)
			.map_or(FieldVisibility::NotFound, |(f, _)| {
				FieldVisibility::Found(f.flags.visibility())
			})
	}

	fn run_assertions_core<'s>(&self, s: &mut Scope<'s>, sup_this: SupThis<'s>) -> Result<()> {
		if let Some(assertion) = self.assertion.root(s) {
			assertion.run(s, sup_this)?;
		}
		Ok(())
	}

	fn has_assertion(&self) -> bool {
		self.assertion.is_some()
	}

	fn bound_field<'a>(&'a self, _s: &'a Scope<'_>, key: &IStr) -> BoundField<'a> {
		match self.this_entries.get(key) {
			Some((member, _)) => BoundField::of(&member.invoke, member.flags),
			None => BoundField::Missing,
		}
	}
}

#[allow(clippy::module_name_repetitions)]
pub struct LocalObjBuilder<'s> {
	sup_obj: Option<LocalObj<'s>>,
	sup: Vec<Local<'s, dyn ObjectCore>>,
	has_assertions: bool,

	new: OopObjectRooted<'s>,
	next_field_index: FieldIndex,
}
impl<'s> LocalObjBuilder<'s> {
	pub fn new() -> Self {
		Self::with_capacity(0)
	}
	pub fn with_capacity(capacity: usize) -> Self {
		Self {
			sup_obj: None,
			sup: Vec::new(),
			has_assertions: false,
			new: OopObjectRooted {
				assertion: None,
				this_entries: FxHashMap::with_capacity(capacity),
			},
			next_field_index: FieldIndex::default(),
		}
	}
	pub fn reserve_fields(&mut self, capacity: usize) {
		self.new.this_entries.reserve(capacity);
	}
	pub fn with_super(&mut self, super_obj: LocalObj<'s>) -> &mut Self {
		self.has_assertions |= super_obj.has_assertions();
		self.sup_obj = Some(super_obj);
		self.sup.clear();
		self
	}

	pub fn assert(&mut self, assertion: Local<'s, dyn ObjectAssertion>) -> &mut Self {
		assert!(
			self.new.assertion.is_none(),
			"one OopObject can only have one assertion"
		);
		self.has_assertions = true;
		self.new.assertion = Some(assertion);
		self
	}
	pub fn assert_with<'r, R>(&mut self, s: &mut Scope<'s>, assertion: R) -> &mut Self
	where
		R: jrsonnet_gc::IntoHeap<'r>,
		dyn ObjectAssertion: jrsonnet_gc::DynCoerce<R::Heap>,
	{
		self.assert(s.alloc_dyn::<dyn ObjectAssertion, R>(assertion))
	}
	pub fn field(&mut self, name: impl Into<IStr>) -> ObjMemberBuilder<ValueBuilder<'_, 's>> {
		let field_index = self.next_field_index;
		self.next_field_index = self.next_field_index.next();
		ObjMemberBuilder::new(ValueBuilder(self), name.into(), field_index)
	}
	/// Preset for common method definiton pattern:
	/// Create a hidden field with the function value.
	///
	/// `.field(name).hide().value(LocalVal::function(value))`
	pub fn method(&mut self, name: impl Into<IStr>, value: impl Into<LocalFunc<'s>>) -> &mut Self {
		self.field(name).hide().value(LocalVal::Func(value.into()));
		self
	}
	pub fn try_method(
		&mut self,
		name: impl Into<IStr>,
		value: impl Into<LocalFunc<'s>>,
	) -> Result<&mut Self> {
		self.field(name)
			.hide()
			.try_value(LocalVal::Func(value.into()))?;
		Ok(self)
	}

	pub fn extend_with_core(&mut self, s: &mut Scope<'s>, core: Local<'s, dyn ObjectCore>) {
		self.commit(s);
		self.has_assertions |= core.has_assertion();
		self.sup.push(core);
	}

	fn materialize_sup(&mut self, s: &Scope<'s>) {
		if let Some(sup) = self.sup_obj.take() {
			let mut cores = sup.cores_rooted(s);
			cores.append(&mut self.sup);
			self.sup = cores;
		}
	}

	fn commit(&mut self, s: &mut Scope<'s>) {
		self.materialize_sup(s);
		if !self.new.is_empty() {
			let new = mem::replace(
				&mut self.new,
				OopObjectRooted {
					assertion: None,
					this_entries: FxHashMap::new(),
				},
			);
			let core = s.alloc_dyn::<dyn ObjectCore, _>(new);
			self.sup.push(core);
		}
		self.next_field_index = FieldIndex::default();
	}

	pub fn with_fields_omitted(&mut self, s: &mut Scope<'s>, omit: FxHashSet<IStr>) {
		self.commit(s);
		let prev_layers = self.sup.len();
		let core = s.alloc_dyn::<dyn ObjectCore, _>(OmitFieldsCore { omit, prev_layers });
		self.sup.push(core);
	}

	pub fn build(mut self, s: &mut Scope<'s>) -> LocalObj<'s> {
		self.commit(s);
		if self.sup.is_empty() {
			return LocalObj::empty(s);
		}
		let has_assertions = self.has_assertions;
		alloc_obj(s, &self.sup, has_assertions)
	}
}
impl Default for LocalObjBuilder<'_> {
	fn default() -> Self {
		Self::with_capacity(0)
	}
}

pub struct ValueBuilder<'v, 's>(&'v mut LocalObjBuilder<'s>);
impl<'s> ObjMemberBuilder<ValueBuilder<'_, 's>> {
	/// Inserts value, replacing if it is already defined
	pub fn value(self, value: impl Into<LocalVal<'s>>) {
		let (receiver, name, idx, member) = self.build_member(MaybeUnbound::value(value.into()));
		let entry = receiver.0.new.this_entries.entry(name);
		entry.insert_entry((member, idx));
	}
	/// Inserts thunk, replacing if it is already defined
	pub fn thunk(self, value: impl Into<Thunk<'s>>) {
		let (receiver, name, idx, member) = self.build_member(MaybeUnbound::Bound(value.into()));
		let entry = receiver.0.new.this_entries.entry(name);
		entry.insert_entry((member, idx));
	}

	/// Tries to insert value, returns an error if it was already defined
	pub fn try_value(self, value: impl Into<LocalVal<'s>>) -> Result<()> {
		self.binding(MaybeUnbound::value(value.into()))
	}
	pub fn try_thunk(self, value: impl Into<Thunk<'s>>) -> Result<()> {
		self.binding(MaybeUnbound::Bound(value.into()))
	}
	pub fn binding(self, binding: MaybeUnbound<'s>) -> Result<()> {
		let (receiver, name, idx, member) = self.build_member(binding);
		let location = member.location.clone();
		let old = receiver
			.0
			.new
			.this_entries
			.insert(name.clone(), (member, idx));
		if old.is_some() {
			in_frame(
				CallLocation(location.as_ref()),
				|| format!("field <{}> initializtion", name.clone()),
				|| bail!(DuplicateFieldName(name.clone())),
			)?;
		}
		Ok(())
	}
}

impl fmt::Debug for ObjMember<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ObjMember")
			.field("flags", &self.flags)
			.field("location", &self.location)
			.finish_non_exhaustive()
	}
}
