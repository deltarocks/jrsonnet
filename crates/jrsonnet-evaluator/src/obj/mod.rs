use std::{
	cell::{Cell, RefCell},
	cmp::Reverse,
	fmt::{self, Debug},
	hash::{Hash, Hasher},
	num::Saturating,
	ops::ControlFlow,
};

use jrsonnet_gc::{
	Equivalent, GcCellMap, Global, HeapIStr, IStr, InlineSlots, Leaf, Local, Member, OptMember,
	RootClone, Scope, Trace, fresh, scope,
};
use jrsonnet_ir::SourceSpan;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

mod oop;
mod static_shape;

pub use jrsonnet_ir::Visibility;
pub use oop::{LocalObjBuilder, OopObject};
pub use static_shape::{ObjShape, ObjShapeBuilder, ShapeField, StaticShapeOopObject};

use crate::{
	Context, HeapContext, LocalVal, Result, Thunk,
	arr::{LocalArr, PickObjectKeyValues, PickObjectValues, arridx},
	bail,
	error::{Error, ErrorBox, ErrorKind::*, suggest_object_fields},
	evaluate::operator::evaluate_add_op,
	val::{HeapThunk, HeapVal, ThunkValue},
};

#[cfg(not(feature = "exp-preserve-order"))]
pub mod ordering {
	#![allow(
		// This module works as stub for preserve-order feature
		clippy::unused_self,
	)]

	use jrsonnet_gc::Leaf;

	#[derive(Clone, Copy, Default, Debug, Leaf, PartialEq, Eq, PartialOrd, Ord)]
	pub struct FieldIndex(());
	impl FieldIndex {
		pub fn absolute(_v: u32) -> Self {
			Self(())
		}
		#[must_use]
		pub const fn next(self) -> Self {
			Self(())
		}
	}

	#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, PartialOrd, Ord)]
	pub struct SuperDepth(());
	impl SuperDepth {
		pub(super) fn deepen(self) {}
	}
}

#[cfg(feature = "exp-preserve-order")]
pub mod ordering {
	use jrsonnet_gc::Leaf;

	#[derive(Clone, Copy, Default, Debug, Leaf, PartialEq, Eq, PartialOrd, Ord)]
	pub struct FieldIndex(u32);
	impl FieldIndex {
		pub fn absolute(v: u32) -> Self {
			Self(v)
		}
		#[must_use]
		pub fn next(self) -> Self {
			Self(self.0 + 1)
		}
	}

	#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Debug)]
	pub struct SuperDepth(u32);
	impl SuperDepth {
		pub(super) fn deepen(&mut self) {
			self.0 += 1;
		}
	}
}

use ordering::{FieldIndex, SuperDepth};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct FieldSortKey(Reverse<SuperDepth>, FieldIndex);
impl FieldSortKey {
	pub fn new(depth: SuperDepth, index: FieldIndex) -> Self {
		Self(Reverse(depth), index)
	}
}

// 0 - add
//  12 - visibility
#[derive(Clone, Copy, Leaf)]
pub struct ObjFieldFlags(u8);
impl ObjFieldFlags {
	pub fn new(add: bool, visibility: Visibility) -> Self {
		let mut v = 0;
		if add {
			v |= 1;
		}
		v |= match visibility {
			Visibility::Normal => 0b000,
			Visibility::Hidden => 0b010,
			Visibility::Unhide => 0b100,
		};
		Self(v)
	}
	pub fn add(&self) -> bool {
		self.0 & 1 != 0
	}
	pub fn visibility(&self) -> Visibility {
		match (self.0 & 0b110) >> 1 {
			0b00 => Visibility::Normal,
			0b01 => Visibility::Hidden,
			0b10 => Visibility::Unhide,
			_ => unreachable!(),
		}
	}
}
impl Debug for ObjFieldFlags {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ObjFieldFlags")
			.field("add", &self.add())
			.field("visibility", &self.visibility())
			.finish()
	}
}

/// Thunk without bound `super`/`this`
/// object inheritance may be overriden multiple times, and will be fixed only on field read
pub trait Unbound: Debug + 'static {
	/// Create value bound to specified object context
	fn bind<'s>(&self, s: &mut Scope<'s>, sup_this: SupThis<'s>) -> Result<LocalVal<'s>>;
}

jrsonnet_gc::gc_dyn!(dyn Unbound);

/// Object fields may, or may not depend on `this`/`super`, this enum allows cheaper reuse of object-independent fields for native code
/// Standard jsonnet fields are always unbound
#[derive(Trace)]
#[gc(drop = deferred, rooted_derive(Clone))]
pub enum HeapMaybeUnbound {
	/// Value needs to be bound to `this`/`super`
	Unbound(Member<dyn Unbound>),
	/// Value is object-independent
	Bound(HeapThunk),
}

impl Debug for MaybeUnbound<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "MaybeUnbound")
	}
}

impl HeapMaybeUnbound {
	/// Attach object context to value, if required
	pub fn evaluate<'s>(&self, s: &mut Scope<'s>, sup_this: SupThis<'s>) -> Result<LocalVal<'s>> {
		match self {
			Self::Unbound(v) => v.root(s).bind(s, sup_this),
			Self::Bound(v) => v.read(s).finish(s),
		}
	}
}

impl<'s> MaybeUnbound<'s> {
	pub const fn value(val: LocalVal<'s>) -> Self {
		Self::Bound(Thunk::LocalVal(val))
	}
	pub fn unbound<'r, R>(s: &mut Scope<'s>, value: R) -> Self
	where
		R: jrsonnet_gc::IntoHeap<'r>,
		dyn Unbound: jrsonnet_gc::DynCoerce<R::Heap>,
	{
		Self::Unbound(s.alloc_dyn::<dyn Unbound, R>(value))
	}
}

#[allow(clippy::module_name_repetitions)]
#[derive(Trace)]
#[gc(drop = deferred, rooted_derive(Clone), leaves(ObjFieldFlags, SourceSpan))]
pub struct HeapObjMember {
	flags: ObjFieldFlags,
	pub invoke: HeapMaybeUnbound,
	pub location: Option<SourceSpan>,
}

impl Debug for HeapObjMember {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ObjMember")
			.field("flags", &self.flags)
			.field("location", &self.location)
			.finish_non_exhaustive()
	}
}

pub trait ObjectAssertion: Debug + 'static {
	fn run<'s>(&self, s: &mut Scope<'s>, sup_this: SupThis<'s>) -> Result<()>;
}

jrsonnet_gc::gc_dyn!(dyn ObjectAssertion);

// Field => This

#[derive(PartialEq, Eq, Hash, Trace)]
#[gc(leaves(CoreIdx))]
struct CacheKey {
	name: HeapIStr,
	core: CoreIdx,
}

#[derive(Hash)]
struct CacheQuery<'a> {
	name: &'a IStr,
	core: CoreIdx,
}

impl Equivalent<CacheKey> for CacheQuery<'_> {
	fn equivalent(&self, key: &CacheKey) -> bool {
		key.name == *self.name && key.core == self.core
	}
}

#[derive(Trace)]
#[gc(drop = deferred, rooted_names(HeapVal = LocalVal))]
enum HeapCacheValue {
	Cached(Result<Option<HeapVal>, Member<ErrorBox>>),
	Pending(#[gc(leaf)] Cell<bool>),
}

pub type EnumFieldsHandler<'a> =
	dyn FnMut(SuperDepth, FieldIndex, IStr, EnumFields) -> ControlFlow<()> + 'a;

#[derive(Debug)]
pub enum EnumFields {
	Normal(Visibility),
	Omit(Skip),
}

#[derive(Clone)]
pub enum GetFor<'s> {
	// Return value
	Final(LocalVal<'s>),
	// Continue iterating over cores, add current value to sum stack
	SuperPlus(LocalVal<'s>),
	// Ignore the field value, stop at this layer instead
	Omit(Skip),
	NotFound,
}

#[derive(Clone)]
pub enum FieldVisibility {
	Found(Visibility),
	Omit(Skip),
	NotFound,
}

#[derive(Clone)]
pub enum HasFieldIncludeHidden {
	Exists,
	NotFound,
	Omit(Skip),
}

type Skip = Saturating<usize>;

pub trait ObjectCore: Debug + 'static {
	// If callback returns false, iteration stops, and this call returns false.
	fn enum_fields_core(
		&self,
		s: &Scope<'_>,
		super_depth: &mut SuperDepth,
		handler: &mut EnumFieldsHandler<'_>,
	) -> bool;

	fn has_field_include_hidden_core(&self, s: &Scope<'_>, name: IStr) -> HasFieldIncludeHidden;

	fn get_for_core<'s>(
		&self,
		s: &mut Scope<'s>,
		key: IStr,
		sup_this: SupThis<'s>,
		omit_only: bool,
	) -> Result<GetFor<'s>>;
	fn field_visibility_core(&self, s: &Scope<'_>, field: IStr) -> FieldVisibility;

	fn run_assertions_core<'s>(&self, s: &mut Scope<'s>, sup_this: SupThis<'s>) -> Result<()>;

	fn has_assertion(&self) -> bool {
		false
	}

	fn bound_field<'a>(&'a self, _s: &'a Scope<'_>, _key: &IStr) -> BoundField<'a> {
		BoundField::Unknown
	}
}

jrsonnet_gc::gc_dyn!(dyn ObjectCore);

pub enum BoundField<'a> {
	Missing,
	Thunk(&'a HeapThunk),
	Unknown,
}

impl<'a> BoundField<'a> {
	pub fn of(binding: &'a HeapMaybeUnbound, flags: ObjFieldFlags) -> Self {
		match binding {
			HeapMaybeUnbound::Bound(thunk) if !flags.add() => Self::Thunk(thunk),
			_ => Self::Unknown,
		}
	}
}

#[derive(Trace)]
#[gc(drop = deferred, no_root, leaves(CoreIdx))]
pub struct ObjHead {
	#[gc(leaf)]
	asserting: Cell<bool>,
	#[gc(leaf)]
	assertions_ran: Cell<bool>,
	has_assertions: bool,
	value_cache: GcCellMap<CacheKey, HeapCacheValue, FxBuildHasher>,
	bound_locals: GcCellMap<CoreIdx, (u64, HeapContext), FxBuildHasher>,
}

impl Debug for ObjHead {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ObjHead")
			.field("has_assertions", &self.has_assertions)
			.finish_non_exhaustive()
	}
}

pub type ObjValueInner = InlineSlots<ObjHead, Member<dyn ObjectCore>>;

fn alloc_obj<'s>(
	s: &mut Scope<'s>,
	cores: &[Local<'s, dyn ObjectCore>],
	has_assertions: bool,
) -> LocalObj<'s> {
	LocalObj(s.build_slots(
		cores.len(),
		|b| {
			fresh!(
				b,
				ObjHead {
					asserting: b.value(Cell::new(false)),
					assertions_ran: b.value(Cell::new(!has_assertions)),
					has_assertions: b.value(has_assertions),
					value_cache: b.default(),
					bound_locals: b.default(),
				}
			)
		},
		|b, i| Some(b.unroot::<Member<dyn ObjectCore>>(cores[i])),
	))
}

thread_local! {
	static IN_ASSERTION: Cell<bool> = Cell::default();
	static EMPTY_OBJ: RefCell<Option<Global<ObjValueInner>>> = const { RefCell::new(None) };
}
fn is_asserting() -> bool {
	IN_ASSERTION.get()
}
struct AssertionGuard<'s> {
	obj: LocalObj<'s>,
	toplevel: bool,
}
impl Drop for AssertionGuard<'_> {
	fn drop(&mut self) {
		let was_asserting = self.obj.0.asserting.replace(false);
		debug_assert!(was_asserting);
		if self.toplevel {
			let was_toplevel_assertion = IN_ASSERTION.replace(false);
			debug_assert!(was_toplevel_assertion);
		}
	}
}
/// Returns `None` if already asserting
fn asserting(obj: LocalObj<'_>) -> Option<AssertionGuard<'_>> {
	if obj.0.asserting.replace(true) {
		return None;
	}
	Some(AssertionGuard {
		obj,
		toplevel: !IN_ASSERTION.replace(true),
	})
}

#[allow(clippy::module_name_repetitions)]
#[derive(Trace)]
#[gc(rooted = LocalObj, rooted_derive(Clone, Copy))]
pub struct HeapObj(Member<ObjValueInner>);

impl Debug for LocalObj<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		Debug::fmt(&*self.0, f)
	}
}

impl PartialEq for LocalObj<'_> {
	fn eq(&self, other: &Self) -> bool {
		Local::ptr_eq(self.0, other.0)
	}
}
impl Eq for LocalObj<'_> {}
impl Hash for LocalObj<'_> {
	fn hash<H: Hasher>(&self, state: &mut H) {
		state.write_usize(Local::addr(self.0));
	}
}

#[derive(Trace, Debug)]
#[gc(leaves(CoreIdx), rooted_names(HeapObj = LocalObj))]
pub(crate) struct StandaloneSuperCore {
	sup: CoreIdx,
	this: HeapObj,
}
impl Debug for HeapObj {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("ObjValue")
	}
}
impl ObjectCore for StandaloneSuperCore {
	fn enum_fields_core(
		&self,
		s: &Scope<'_>,
		super_depth: &mut SuperDepth,
		handler: &mut EnumFieldsHandler<'_>,
	) -> bool {
		inner_of(&self.this, s).enum_fields_idx(s, super_depth, handler, self.sup)
	}

	fn has_field_include_hidden_core(&self, s: &Scope<'_>, name: IStr) -> HasFieldIncludeHidden {
		if inner_of(&self.this, s).has_field_include_hidden_idx(s, name, self.sup) {
			HasFieldIncludeHidden::Exists
		} else {
			HasFieldIncludeHidden::NotFound
		}
	}

	fn get_for_core<'s>(
		&self,
		s: &mut Scope<'s>,
		key: IStr,
		_sup_this: SupThis<'s>,
		omit_only: bool,
	) -> Result<GetFor<'s>> {
		if omit_only {
			return Ok(GetFor::NotFound);
		}
		let this = self.this.root(s);
		let v = this.get_idx(s, key, self.sup)?;
		Ok(v.map_or(GetFor::NotFound, GetFor::Final))
	}

	fn field_visibility_core(&self, s: &Scope<'_>, field: IStr) -> FieldVisibility {
		inner_of(&self.this, s)
			.field_visibility_idx(s, field, self.sup)
			.map_or(FieldVisibility::NotFound, FieldVisibility::Found)
	}

	fn run_assertions_core<'s>(&self, s: &mut Scope<'s>, _sup_this: SupThis<'s>) -> Result<()> {
		self.this.root(s).run_assertions(s)
	}
}

fn inner_of<'a>(obj: &'a HeapObj, s: &'a Scope<'_>) -> ObjInner<'a> {
	ObjInner(obj.0.get(s))
}

#[derive(Debug, Leaf)]
struct OmitFieldsCore {
	omit: FxHashSet<IStr>,
	prev_layers: usize,
}
impl ObjectCore for OmitFieldsCore {
	fn enum_fields_core(
		&self,
		_s: &Scope<'_>,
		super_depth: &mut SuperDepth,
		handler: &mut EnumFieldsHandler<'_>,
	) -> bool {
		let mut fi = FieldIndex::default();
		for f in &self.omit {
			if handler(
				*super_depth,
				fi,
				f.clone(),
				EnumFields::Omit(Saturating(self.prev_layers)),
			) == ControlFlow::Break(())
			{
				return false;
			}
			fi = fi.next();
		}
		true
	}

	fn has_field_include_hidden_core(&self, _s: &Scope<'_>, name: IStr) -> HasFieldIncludeHidden {
		if self.omit.contains(&name) {
			return HasFieldIncludeHidden::Omit(Saturating(self.prev_layers));
		}
		HasFieldIncludeHidden::NotFound
	}

	fn get_for_core<'s>(
		&self,
		_s: &mut Scope<'s>,
		key: IStr,
		_sup_this: SupThis<'s>,
		_omit_only: bool,
	) -> Result<GetFor<'s>> {
		if self.omit.contains(&key) {
			return Ok(GetFor::Omit(Saturating(self.prev_layers)));
		}
		Ok(GetFor::NotFound)
	}

	fn field_visibility_core(&self, _s: &Scope<'_>, field: IStr) -> FieldVisibility {
		if self.omit.contains(&field) {
			return FieldVisibility::Omit(Saturating(self.prev_layers));
		}
		FieldVisibility::NotFound
	}

	fn run_assertions_core<'s>(&self, _s: &mut Scope<'s>, _sup_this: SupThis<'s>) -> Result<()> {
		Ok(())
	}

	fn bound_field<'a>(&'a self, _s: &'a Scope<'_>, key: &IStr) -> BoundField<'a> {
		if self.omit.contains(key) {
			BoundField::Unknown
		} else {
			BoundField::Missing
		}
	}
}

#[derive(Hash, PartialEq, Eq, Leaf, Clone, Copy, Debug, Default)]
pub struct CoreIdx {
	idx: usize,
}
impl CoreIdx {
	fn super_exists(self) -> bool {
		self.idx != 0
	}
}

#[derive(Trace)]
#[gc(rooted_derive(Clone, Copy), leaves(CoreIdx), rooted_names(HeapObj = LocalObj))]
pub struct HeapSupThis {
	sup: CoreIdx,
	this: HeapObj,
}

#[derive(Trace)]
#[gc(rooted_derive(Clone, Copy), leaves(CoreIdx))]
pub struct HeapOptSupThis {
	sup: CoreIdx,
	this: OptMember<ObjValueInner>,
}

impl HeapOptSupThis {
	pub fn is_some(&self) -> bool {
		self.this.is_some()
	}
}

impl<'s> OptSupThis<'s> {
	pub fn new(sup_this: Option<SupThis<'s>>) -> Self {
		match sup_this {
			Some(SupThis { sup, this }) => Self {
				sup,
				this: Some(this.0),
			},
			None => Self {
				sup: CoreIdx::default(),
				this: None,
			},
		}
	}
	pub fn get(self) -> Option<SupThis<'s>> {
		self.this.map(|this| SupThis {
			sup: self.sup,
			this: LocalObj(this),
		})
	}
}

impl Debug for SupThis<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("SupThis")
			.field("sup", &self.sup)
			.finish_non_exhaustive()
	}
}

impl<'s> SupThis<'s> {
	/// Create a `SupThis` for a freshly constructed object (no super).
	pub fn new(this: LocalObj<'s>) -> Self {
		Self {
			sup: CoreIdx { idx: this.0.len() },
			this,
		}
	}
	pub const fn sup(self) -> CoreIdx {
		self.sup
	}
	pub fn has_super(self) -> bool {
		self.sup.super_exists()
	}
	/// Implementation of `"field" in super` operation,
	/// works faster than standalone super path.
	///
	/// In case of no `super` existence, returns false.
	pub fn field_in_super(self, s: &Scope<'_>, field: IStr) -> bool {
		self.this
			.inner()
			.has_field_include_hidden_idx(s, field, self.sup)
	}
	/// Implementation of `super.field` operation,
	/// works faster than standalone super path.
	///
	/// In case of no `super` existence, returns `NoSuperFound`
	pub fn get_super(self, s: &mut Scope<'s>, field: IStr) -> Result<Option<LocalVal<'s>>> {
		if !self.sup.super_exists() {
			bail!(NoSuperFound);
		}
		self.this.get_idx(s, field, self.sup)
	}
	/// `super` with `self` overriden for top-level lookups.
	/// Exists when super appears outside of `super.field`/`"field" in super` expressions
	/// Exclusive to jrsonnet.
	///
	/// Returns None if no `super` found
	pub fn standalone_super(self, s: &mut Scope<'s>) -> Option<LocalObj<'s>> {
		if !self.sup.super_exists() {
			return None;
		}
		let mut out = LocalObj::builder();
		let core = s.alloc_dyn::<dyn ObjectCore, _>(StandaloneSuperCoreRooted {
			sup: self.sup,
			this: self.this,
		});
		out.extend_with_core(s, core);
		Some(out.build(s))
	}
	pub const fn this(self) -> LocalObj<'s> {
		self.this
	}
}

#[derive(Clone, Copy)]
pub struct ObjInner<'a>(&'a ObjValueInner);

impl<'a> ObjInner<'a> {
	fn len_cores(self) -> CoreIdx {
		CoreIdx { idx: self.0.len() }
	}

	fn cores(
		self,
	) -> impl DoubleEndedIterator<Item = &'a Member<dyn ObjectCore>> + ExactSizeIterator {
		(0..self.0.len()).map(move |i| self.0.get(i).expect("object cores are initialized"))
	}

	fn iter_cores(self, idx: CoreIdx) -> impl Iterator<Item = &'a Member<dyn ObjectCore>> {
		self.cores().take(idx.idx).rev()
	}

	fn bound_field<'x>(self, s: &'x Scope<'_>, key: &IStr, idx: CoreIdx) -> Option<&'x HeapThunk>
	where
		'a: 'x,
	{
		for core in self.iter_cores(idx) {
			match core.get(s).bound_field(s, key) {
				BoundField::Missing => {}
				BoundField::Thunk(thunk) => return Some(thunk),
				BoundField::Unknown => return None,
			}
		}
		None
	}

	fn enum_fields_idx(
		self,
		s: &Scope<'_>,
		super_depth: &mut SuperDepth,
		handler: &mut EnumFieldsHandler<'_>,
		idx: CoreIdx,
	) -> bool {
		for core in self.iter_cores(idx) {
			if !core.get(s).enum_fields_core(s, super_depth, handler) {
				return false;
			}
			super_depth.deepen();
		}
		true
	}

	fn has_field_include_hidden_idx(&self, s: &Scope<'_>, name: IStr, core: CoreIdx) -> bool {
		let mut skip = Saturating(0usize);
		for ele in self.iter_cores(core) {
			match ele.get(s).has_field_include_hidden_core(s, name.clone()) {
				HasFieldIncludeHidden::Exists => {
					if skip.0 == 0 {
						return true;
					}
				}
				HasFieldIncludeHidden::Omit(new_skip) => {
					// +1 including this core
					skip = skip.max(new_skip + Saturating(1));
				}
				HasFieldIncludeHidden::NotFound => {}
			}
			skip -= 1;
		}
		false
	}

	fn field_visibility_idx(
		&self,
		s: &Scope<'_>,
		field: IStr,
		core: CoreIdx,
	) -> Option<Visibility> {
		let mut exists = false;
		let mut skip = Saturating(0usize);
		for ele in self.iter_cores(core) {
			let vis = ele.get(s).field_visibility_core(s, field.clone());
			match vis {
				FieldVisibility::Found(vis @ (Visibility::Unhide | Visibility::Hidden)) => {
					if skip.0 == 0 {
						return Some(vis);
					}
				}
				FieldVisibility::Found(Visibility::Normal) => {
					if skip.0 == 0 {
						exists = true;
					}
				}
				FieldVisibility::NotFound => {}
				FieldVisibility::Omit(new_skip) => {
					// +1 including this core
					skip = skip.max(new_skip + Saturating(1));
				}
			}
			skip -= 1;
		}
		exists.then_some(Visibility::Normal)
	}

	fn fields_visibility(&self, s: &Scope<'_>) -> FxHashMap<IStr, FieldVisibilityData> {
		let mut out = FxHashMap::default();

		let mut super_depth = SuperDepth::default();
		let mut omit_index = Saturating(0);
		for core in self.cores().rev() {
			core.get(s).enum_fields_core(
				s,
				&mut super_depth,
				&mut |depth, index, name, visibility| {
					let entry = out.entry(name);
					let data = entry.or_insert_with(|| FieldVisibilityData {
						exists_visible: None,
						key: FieldSortKey::new(depth, index),
						omitted_until: omit_index,
					});
					match visibility {
						EnumFields::Omit(new_skip) => {
							// +1 including this core
							data.omitted_until = data
								.omitted_until
								.max(omit_index + new_skip + Saturating(1));
						}
						EnumFields::Normal(Visibility::Normal) => {
							if data.omitted_until <= omit_index && data.exists_visible.is_none() {
								data.exists_visible = Some(Visibility::Normal);
							}
						}
						EnumFields::Normal(Visibility::Hidden) => {
							if data.omitted_until <= omit_index {
								data.exists_visible = Some(match data.exists_visible {
									// We're iterating in reverse, later unhide is preserved
									Some(Visibility::Unhide) => Visibility::Unhide,
									_ => Visibility::Hidden,
								});
							}
						}
						EnumFields::Normal(Visibility::Unhide) => {
							if data.omitted_until <= omit_index {
								data.exists_visible = Some(match data.exists_visible {
									// We're iterating in reverse, later hide is preserved
									Some(Visibility::Hidden) => Visibility::Hidden,
									_ => Visibility::Unhide,
								});
							}
						}
					}
					ControlFlow::Continue(())
				},
			);

			super_depth.deepen();
			omit_index += 1;
		}

		out.retain(|_, v| v.exists_visible.is_some());

		out
	}

	pub fn fields_with_visibility(
		&self,
		s: &Scope<'_>,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> Vec<(IStr, Visibility)> {
		#[cfg(feature = "exp-preserve-order")]
		if preserve_order {
			let (mut fields, mut keys): (Vec<_>, Vec<_>) = self
				.fields_visibility(s)
				.into_iter()
				.enumerate()
				.map(|(idx, (k, d))| {
					(
						(
							k,
							d.exists_visible.expect("non-existing fields filtered out"),
						),
						(d.sort_key(), idx),
					)
				})
				.unzip();
			keys.sort_unstable_by_key(|v| v.0);
			for i in 0..fields.len() {
				let x = fields[i].clone();
				let mut j = i;
				loop {
					let k = keys[j].1;
					keys[j].1 = j;
					if k == i {
						break;
					}
					fields[j] = fields[k].clone();
					j = k;
				}
				fields[j] = x;
			}
			return fields;
		}
		let mut fields: Vec<_> = self
			.fields_visibility(s)
			.into_iter()
			.map(|(k, d)| {
				(
					k,
					d.exists_visible.expect("non-existing fields filtered out"),
				)
			})
			.collect();
		fields.sort_unstable_by(|a, b| a.0.cmp(&b.0));
		fields
	}

	pub fn fields_ex(
		&self,
		s: &Scope<'_>,
		include_hidden: bool,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> Vec<IStr> {
		#[cfg(feature = "exp-preserve-order")]
		if preserve_order {
			let (mut fields, mut keys): (Vec<_>, Vec<_>) = self
				.fields_visibility(s)
				.into_iter()
				.filter(|(_, d)| include_hidden || d.visible())
				.enumerate()
				.map(|(idx, (k, d))| (k, (d.sort_key(), idx)))
				.unzip();
			keys.sort_unstable_by_key(|v| v.0);
			// Reorder in-place by resulting indexes
			for i in 0..fields.len() {
				let x = fields[i].clone();
				let mut j = i;
				loop {
					let k = keys[j].1;
					keys[j].1 = j;
					if k == i {
						break;
					}
					fields[j] = fields[k].clone();
					j = k;
				}
				fields[j] = x;
			}
			return fields;
		}

		let mut fields: Vec<_> = self
			.fields_visibility(s)
			.into_iter()
			.filter(|(_, d)| include_hidden || d.visible())
			.map(|(k, _)| k)
			.collect();
		fields.sort_unstable();
		fields
	}

	pub fn fields(
		&self,
		s: &Scope<'_>,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> Vec<IStr> {
		self.fields_ex(
			s,
			false,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		)
	}

	/// Returns amount of visible object fields
	/// If object only contains hidden fields - may return zero.
	pub fn len(&self, s: &Scope<'_>) -> usize {
		self.fields_visibility(s)
			.values()
			.filter(|d| d.visible())
			.count()
	}
	pub fn len32(&self, s: &Scope<'_>) -> u32 {
		arridx(self.len(s))
	}
	pub fn is_empty(&self, s: &Scope<'_>) -> bool {
		self.0.is_empty() || self.len(s) == 0
	}

	/// For each field, calls callback.
	/// If callback returns false - ends iteration prematurely.
	///
	/// Returns false if ended prematurely
	pub fn enum_fields(&self, s: &Scope<'_>, handler: &mut EnumFieldsHandler<'_>) -> bool {
		let mut super_depth = SuperDepth::default();
		self.enum_fields_idx(s, &mut super_depth, handler, self.len_cores())
	}

	pub fn has_field_include_hidden(&self, s: &Scope<'_>, name: IStr) -> bool {
		self.has_field_include_hidden_idx(s, name, self.len_cores())
	}
	pub fn has_field(&self, s: &Scope<'_>, name: IStr) -> bool {
		match self.field_visibility_idx(s, name, self.len_cores()) {
			Some(Visibility::Unhide | Visibility::Normal) => true,
			Some(Visibility::Hidden) | None => false,
		}
	}
	pub fn has_field_ex(&self, s: &Scope<'_>, name: IStr, include_hidden: bool) -> bool {
		if include_hidden {
			self.has_field_include_hidden(s, name)
		} else {
			self.has_field(s, name)
		}
	}
}

impl<'s> LocalObj<'s> {
	pub(crate) const fn from_local(local: Local<'s, ObjValueInner>) -> Self {
		Self(local)
	}
	pub(crate) const fn local(self) -> Local<'s, ObjValueInner> {
		self.0
	}
	pub fn empty(s: &mut Scope<'s>) -> Self {
		EMPTY_OBJ.with_borrow_mut(|empty| {
			if let Some(obj) = empty.as_ref().and_then(|g| g.try_root(s)) {
				return Self(obj);
			}
			let obj = alloc_obj(s, &[], false);
			*empty = Some(Global::new(s, obj.0));
			obj
		})
	}
	pub fn builder() -> LocalObjBuilder<'s> {
		LocalObjBuilder::new()
	}
	pub fn builder_with_capacity(capacity: usize) -> LocalObjBuilder<'s> {
		LocalObjBuilder::with_capacity(capacity)
	}
	pub fn inner(self) -> ObjInner<'s> {
		ObjInner(Local::into_ref(self.0))
	}
	pub fn is_empty(self, s: &Scope<'_>) -> bool {
		self.inner().is_empty(s)
	}
	pub fn len(self, s: &Scope<'_>) -> usize {
		self.inner().len(s)
	}
	pub fn len32(self, s: &Scope<'_>) -> u32 {
		self.inner().len32(s)
	}
	pub fn enum_fields(self, s: &Scope<'_>, handler: &mut EnumFieldsHandler<'_>) -> bool {
		self.inner().enum_fields(s, handler)
	}
	pub fn has_field_include_hidden(self, s: &Scope<'_>, name: IStr) -> bool {
		self.inner().has_field_include_hidden(s, name)
	}
	pub fn has_field(self, s: &Scope<'_>, name: IStr) -> bool {
		self.inner().has_field(s, name)
	}
	pub fn has_field_ex(self, s: &Scope<'_>, name: IStr, include_hidden: bool) -> bool {
		self.inner().has_field_ex(s, name, include_hidden)
	}
	pub fn fields_with_visibility(
		self,
		s: &Scope<'_>,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> Vec<(IStr, Visibility)> {
		self.inner().fields_with_visibility(
			s,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		)
	}
	pub fn fields_ex(
		self,
		s: &Scope<'_>,
		include_hidden: bool,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> Vec<IStr> {
		self.inner().fields_ex(
			s,
			include_hidden,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		)
	}
	pub fn fields(
		self,
		s: &Scope<'_>,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> Vec<IStr> {
		self.inner().fields(
			s,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		)
	}

	pub(crate) fn extend_with_raw_member(
		self,
		s: &mut Scope<'s>,
		key: IStr,
		value: ObjMember<'s>,
	) -> Self {
		let mut out = LocalObjBuilder::with_capacity(1);
		out.with_super(self);
		let mut member = out.field(key);
		if value.flags.add() {
			member = member.add();
		}
		if let Some(loc) = value.location {
			member = member.with_location(loc);
		}
		let _ = member
			.with_visibility(value.flags.visibility())
			.binding(value.invoke);
		out.build(s)
	}
	pub fn extend_field<'a>(
		&'a mut self,
		s: &'a mut Scope<'s>,
		name: IStr,
	) -> ObjMemberBuilder<ExtendBuilder<'a, 's>> {
		ObjMemberBuilder::new(ExtendBuilder(self, s), name, FieldIndex::default())
	}

	pub fn extend(self) -> LocalObjBuilder<'s> {
		let mut out = LocalObjBuilder::new();
		out.with_super(self);
		out
	}

	#[must_use]
	pub fn extend_from(self, s: &mut Scope<'s>, sup: Self) -> Self {
		let mut cores = Vec::with_capacity(sup.0.len() + self.0.len());
		cores.extend(sup.inner().cores().map(|c| c.root(s)));
		cores.extend(self.inner().cores().map(|c| c.root(s)));

		let has_assertions = sup.0.has_assertions || self.0.has_assertions;
		alloc_obj(s, &cores, has_assertions)
	}

	pub(crate) fn cores_rooted(self, s: &Scope<'s>) -> Vec<Local<'s, dyn ObjectCore>> {
		self.inner().cores().map(|c| c.root(s)).collect()
	}
	pub(crate) fn has_assertions(self) -> bool {
		self.0.has_assertions
	}

	pub fn get(self, s: &mut Scope<'s>, key: IStr) -> Result<Option<LocalVal<'s>>> {
		self.get_idx(s, key, self.inner().len_cores())
	}

	fn get_idx(self, s: &mut Scope<'s>, key: IStr, core: CoreIdx) -> Result<Option<LocalVal<'s>>> {
		if self.0.is_empty() {
			return Ok(None);
		}
		let missing = if self.0.value_cache.is_empty() {
			true
		} else {
			let cached = self.0.value_cache.get_ref(&CacheQuery { name: &key, core });
			match cached.as_deref() {
				Some(HeapCacheValue::Cached(v)) => return v.root(s).map_err(|e| e.0.clone()),
				Some(HeapCacheValue::Pending(in_current_assertion)) => {
					// During assertions we may encounter field that triggered the first assertion. This field is pending,
					// but this time evaluation of this field would not trigger assertions in currently asserting object
					// again; thus the evaluation result will be different, as it won't trigger the assertion failure side
					// effect. The field vould be evaluated twice, yet the results should not be affected.
					if !is_asserting() || in_current_assertion.get() {
						bail!(InfiniteRecursionDetected);
					}
					in_current_assertion.set(true);
					false
				}
				None => true,
			}
		};
		if missing {
			if let Some(read) = self.inner().bound_field(s, &key, core).map(|t| t.read(s)) {
				self.run_assertions(s)?;
				return read.finish(s).map(Some);
			}
			// Should not default to is_asserting(), as evaluation of this field may trigger the other object
			// assertions which would hit the same field again.
			self.0.value_cache.insert_unique(
				CacheKeyRooted {
					name: key.clone(),
					core,
				},
				CacheValue::Pending(Cell::default()),
			);
		}
		let result = {
			scope!(let c, s, escapable);
			let r = self.get_idx_uncached(c, key.clone(), core);
			c.escape::<Result<Option<HeapVal>, Error>>(r)
		};
		self.0.value_cache.insert(
			CacheKeyRooted { name: key, core },
			CacheValue::Cached(result.clone().map_err(|e| s.alloc(ErrorBox(e)))),
		);
		result
	}

	fn get_idx_uncached(
		self,
		s: &mut Scope<'s>,
		key: IStr,
		core: CoreIdx,
	) -> Result<Option<LocalVal<'s>>> {
		self.run_assertions(s)?;
		let mut first_add = None;
		let mut add_stack: Vec<LocalVal<'s>> = Vec::new();
		let mut skip = Saturating(0);
		let inner = self.inner();
		for (idx, core) in inner.cores().take(core.idx).enumerate().rev() {
			let sup_this = SupThis {
				sup: CoreIdx { idx },
				this: self,
			};
			let core = core.root(s);
			match core.get_for_core(s, key.clone(), sup_this, skip.0 != 0)? {
				GetFor::Final(val) if first_add.is_none() => {
					if skip.0 == 0 {
						return Ok(Some(val));
					}
				}
				GetFor::Final(val) => {
					if skip.0 == 0 {
						add_stack.push(val);
						break;
					}
				}
				GetFor::SuperPlus(val) => {
					if skip.0 == 0 {
						if first_add.is_none() {
							first_add = Some(val);
						} else {
							add_stack.push(val);
						}
					}
				}
				GetFor::Omit(new_skip) => {
					skip = skip.max(new_skip + Saturating(1));
				}
				GetFor::NotFound => {}
			}
			skip -= 1;
		}
		let Some(first) = first_add else {
			if add_stack.is_empty() {
				return Ok(None);
			}
			return Ok(Some(add_stack.pop().expect("single element on stack")));
		};
		if add_stack.is_empty() {
			return Ok(Some(first));
		}
		add_stack.insert(0, first);
		let mut values = add_stack.into_iter().rev();
		let init = values.next().expect("at least 2 elements");

		values
			.try_fold(init, |a, b| evaluate_add_op(s, &a, &b))
			.map(Some)
	}

	pub fn get_or_bail(self, s: &mut Scope<'s>, key: IStr) -> Result<LocalVal<'s>> {
		let Some(value) = self.get(s, key.clone())? else {
			let suggestions = suggest_object_fields(s, self, key.clone());
			bail!(NoSuchField(key, suggestions))
		};
		Ok(value)
	}

	pub fn run_assertions(self, s: &mut Scope<'s>) -> Result<()> {
		if self.0.assertions_ran.get() {
			return Ok(());
		}
		let Some(_asserting) = asserting(self) else {
			return Ok(());
		};
		let inner = self.inner();
		for (idx, ele) in inner.cores().enumerate() {
			let sup_this = SupThis {
				sup: CoreIdx { idx },
				this: self,
			};
			scope!(let c, s);
			let ele = ele.root(c);
			ele.run_assertions_core(c, sup_this)?;
		}
		self.0.assertions_ran.set(true);
		Ok(())
	}

	pub fn get_lazy(self, s: &mut Scope<'s>, key: IStr) -> Option<Thunk<'s>> {
		if !self.has_field_ex(s, key.clone(), true) {
			return None;
		}
		Some(Thunk::lazy(
			s,
			ObjFieldThunkRooted {
				obj: self,
				key,
				bail: false,
			},
		))
	}
	pub fn get_lazy_or_bail(self, s: &mut Scope<'s>, key: IStr) -> Thunk<'s> {
		Thunk::lazy(
			s,
			ObjFieldThunkRooted {
				obj: self,
				key,
				bail: true,
			},
		)
	}

	#[allow(dead_code, reason = "used in object ...rest destructuring")]
	pub(crate) fn as_standalone(self, s: &mut Scope<'s>) -> Local<'s, dyn ObjectCore> {
		s.alloc_dyn::<dyn ObjectCore, _>(StandaloneSuperCoreRooted {
			sup: self.inner().len_cores(),
			this: self,
		})
	}
	pub fn ptr_eq(a: Self, b: Self) -> bool {
		Local::ptr_eq(a.0, b.0)
	}

	pub fn values_ex(
		self,
		s: &mut Scope<'s>,
		include_hidden: bool,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> LocalArr<'s> {
		let keys = self.fields_ex(
			s,
			include_hidden,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		);
		LocalArr::new(s, PickObjectValues::rooted(self, keys))
	}
	pub fn values(
		self,
		s: &mut Scope<'s>,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> LocalArr<'s> {
		self.values_ex(
			s,
			false,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		)
	}
	pub fn key_values_ex(
		self,
		s: &mut Scope<'s>,
		include_hidden: bool,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> LocalArr<'s> {
		let keys = self.fields_ex(
			s,
			include_hidden,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		);
		LocalArr::new(s, PickObjectKeyValues::rooted(self, keys))
	}
	pub fn key_values(
		self,
		s: &mut Scope<'s>,
		#[cfg(feature = "exp-preserve-order")] preserve_order: bool,
	) -> LocalArr<'s> {
		self.key_values_ex(
			s,
			false,
			#[cfg(feature = "exp-preserve-order")]
			preserve_order,
		)
	}

	pub(crate) fn bound_locals(
		self,
		s: &mut Scope<'s>,
		sup: CoreIdx,
		binder: u64,
		make: impl FnOnce(&mut Scope<'s>) -> Result<Context<'s>>,
	) -> Result<Context<'s>> {
		if let Some((addr, ctx)) = self.0.bound_locals.get(&sup, s)
			&& addr == binder
		{
			return Ok(ctx);
		}
		let ctx = make(s)?;
		self.0.bound_locals.insert(sup, (binder, ctx));
		Ok(ctx)
	}
}

#[derive(Trace, Debug)]
#[gc(drop = deferred, rooted_names(HeapObj = LocalObj))]
struct ObjFieldThunk {
	obj: HeapObj,
	#[gc(leaf)]
	key: IStr,
	bail: bool,
}
impl ThunkValue for ObjFieldThunk {
	fn get<'s>(&self, s: &mut Scope<'s>) -> Result<LocalVal<'s>> {
		let obj = self.obj.root(s);
		if self.bail {
			obj.get_or_bail(s, self.key.clone())
		} else {
			obj.get(s, self.key.clone())
				.transpose()
				.expect("field existence checked")
		}
	}
}

#[derive(Debug)]
struct FieldVisibilityData {
	omitted_until: Saturating<usize>,
	exists_visible: Option<Visibility>,
	#[allow(dead_code, reason = "used for exp-object-ordering, ZST otherwise")]
	key: FieldSortKey,
}
impl FieldVisibilityData {
	fn visible(&self) -> bool {
		self.exists_visible
			.expect("non-existing fields shall be dropped at the end of fn fields_visibility()")
			.is_visible()
	}
	#[allow(dead_code, reason = "used for exp-object-ordering, ZST otherwise")]
	fn sort_key(&self) -> FieldSortKey {
		self.key
	}
}

#[allow(clippy::module_name_repetitions)]
#[must_use = "value not added unless binding() was called"]
pub struct ObjMemberBuilder<Kind> {
	kind: Kind,
	name: IStr,
	add: bool,
	visibility: Visibility,
	original_index: FieldIndex,
	location: Option<SourceSpan>,
}

#[allow(clippy::missing_const_for_fn)]
impl<Kind> ObjMemberBuilder<Kind> {
	pub(crate) fn new(kind: Kind, name: IStr, original_index: FieldIndex) -> Self {
		Self {
			kind,
			name,
			original_index,
			add: false,
			visibility: Visibility::Normal,
			location: None,
		}
	}

	pub const fn with_add(mut self, add: bool) -> Self {
		self.add = add;
		self
	}
	pub fn add(self) -> Self {
		self.with_add(true)
	}
	pub fn with_visibility(mut self, visibility: Visibility) -> Self {
		self.visibility = visibility;
		self
	}
	pub fn hide(self) -> Self {
		self.with_visibility(Visibility::Hidden)
	}
	pub fn with_location(mut self, location: SourceSpan) -> Self {
		self.location = Some(location);
		self
	}
	fn build_member(self, binding: MaybeUnbound<'_>) -> (Kind, IStr, FieldIndex, ObjMember<'_>) {
		(
			self.kind,
			self.name,
			self.original_index,
			ObjMember {
				flags: ObjFieldFlags::new(self.add, self.visibility),
				invoke: binding,
				location: self.location,
			},
		)
	}
}

pub struct ExtendBuilder<'a, 's>(&'a mut LocalObj<'s>, &'a mut Scope<'s>);
impl<'s> ObjMemberBuilder<ExtendBuilder<'_, 's>> {
	pub fn value(self, value: impl Into<LocalVal<'s>>) {
		self.binding(MaybeUnbound::value(value.into()));
	}
	pub fn binding(self, binding: MaybeUnbound<'s>) {
		let (receiver, name, _, member) = self.build_member(binding);
		let ExtendBuilder(target, s) = receiver;
		*target = target.extend_with_raw_member(s, name, member);
	}
}
