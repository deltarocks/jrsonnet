//! jsonnet interpreter implementation
#![cfg_attr(nightly, feature(thread_local))]

// For jrsonnet-macros
extern crate self as jrsonnet_evaluator;

mod arr;
pub mod async_import;
mod ctx;
pub mod error;
mod evaluate;
pub mod function;
pub mod gc;
mod import;
mod integrations;
pub mod lir;
pub mod manifest;
mod obj;
mod owned;
pub mod stack;
pub mod stdlib;
pub mod tla;
pub mod trace;
pub mod typed;
pub mod val;

use std::{
	any::Any,
	cell::{RefCell, RefMut},
	clone::Clone,
	collections::hash_map::Entry,
	marker::PhantomData,
	rc::Rc,
};

use bumpalo::Bump;
pub use ctx::*;
pub use error::{Error, ErrorKind::*, Result, ResultExt, StackTraceElement, SyntaxError};
pub use evaluate::ensure_sufficient_stack;
use function::CallLocation;
pub use import::*;
pub use integrations::serde::{SerializeVal, ValSeed};
use jrsonnet_gc::{GcSlice, Global, IBytes, IStr, Local, RootClone as _, Scope, scope, with_scope};
use jrsonnet_ir::Expr;
pub use jrsonnet_ir::{
	NumValue, Source, SourceDefaultIgnoreJpath, SourcePath, SourceSpan, SourceUrl, SourceVirtual,
};
#[doc(hidden)]
pub use jrsonnet_macros;
pub use jrsonnet_macros::Thunk;
pub use obj::*;
pub use owned::{Arr, Func, MemberBuilder, Obj, ObjBuilder, Val, apply_tla};
pub use rustc_hash;
use rustc_hash::FxHashMap;
use stack::check_depth;
pub use tla::apply_tla_in;
pub use val::{LocalVal, Thunk};

pub mod analyze;
use self::analyze::analyze_root;
use crate::{
	gc::WithCapacityExt as _,
	lir::{Code, Lir},
	val::{HeapThunk, HeapVal},
};

pub(crate) fn parse_jsonnet<'a>(
	code: &'a str,
	source: &Source,
	arena: &'a Bump,
) -> Result<Expr<'a>, SyntaxError> {
	jrsonnet_ir_parser::parse(code, arena).map_err(|e| SyntaxError {
		message: e.message,
		location: SourceSpan(source.clone(), e.location.0, e.location.1),
	})
}

/// During import, this trait will be called to create initial context for file.
/// It may initialize global variables, stdlib for example.
pub trait ContextInitializer {
	/// For composability: extend builder. May panic if this initialization is not supported,
	/// and the context may only be created via `initialize`.
	fn populate<'s>(
		&self,
		s: &mut Scope<'s>,
		for_file: Source,
		builder: &mut InitialContextBuilder<'s>,
	);
	/// Allows upcasting from abstract to concrete context initializer.
	/// jrsonnet by itself doesn't use this method, it is allowed for it to panic.
	fn as_any(&self) -> &dyn Any;
}
impl<T> ContextInitializer for &T
where
	T: ContextInitializer,
{
	fn populate<'s>(
		&self,
		s: &mut Scope<'s>,
		for_file: Source,
		builder: &mut InitialContextBuilder<'s>,
	) {
		(*self).populate(s, for_file, builder);
	}

	fn as_any(&self) -> &dyn Any {
		(*self).as_any()
	}
}

/// Context initializer which adds nothing.
impl ContextInitializer for () {
	fn populate<'s>(
		&self,
		_s: &mut Scope<'s>,
		_for_file: Source,
		_builder: &mut InitialContextBuilder<'s>,
	) {
	}
	fn as_any(&self) -> &dyn Any {
		self
	}
}

impl<T> ContextInitializer for Option<T>
where
	T: ContextInitializer + 'static,
{
	fn populate<'s>(
		&self,
		s: &mut Scope<'s>,
		for_file: Source,
		builder: &mut InitialContextBuilder<'s>,
	) {
		if let Some(ctx) = self {
			ctx.populate(s, for_file, builder);
		}
	}

	fn as_any(&self) -> &dyn Any {
		self
	}
}

macro_rules! impl_context_initializer {
	($($gen:ident)*) => {
		#[allow(non_snake_case)]
		impl<$($gen: ContextInitializer + 'static,)*> ContextInitializer for ($($gen,)*) {
			fn populate<'s>(&self, s: &mut Scope<'s>, for_file: Source, builder: &mut InitialContextBuilder<'s>) {
				let ($($gen,)*) = self;
				$($gen.populate(s, for_file.clone(), builder);)*
			}
			fn as_any(&self) -> &dyn Any {
				self
			}
		}
	};
	($($cur:ident)* @ $c:ident $($rest:ident)*) => {
		impl_context_initializer!($($cur)*);
		impl_context_initializer!($($cur)* $c @ $($rest)*);
	};
	($($cur:ident)* @) => {
		impl_context_initializer!($($cur)*);
	}
}
impl_context_initializer! {
	A @ B C D E F G
}

struct FileData {
	string: Option<IStr>,
	bytes: Option<IBytes>,
	evaluated: Option<Global<HeapVal>>,

	evaluating: bool,
}
impl FileData {
	fn new_string(data: IStr) -> Self {
		Self {
			string: Some(data),
			bytes: None,
			evaluated: None,
			evaluating: false,
		}
	}
	fn new_bytes(data: IBytes) -> Self {
		Self {
			string: None,
			bytes: Some(data),
			evaluated: None,
			evaluating: false,
		}
	}
	pub(crate) fn get_string(&mut self) -> Option<IStr> {
		if self.string.is_none() {
			self.string = Some(
				self.bytes
					.as_ref()
					.expect("either string or bytes should be set")
					.clone()
					.cast_str()?,
			);
		}
		Some(self.string.clone().expect("just set"))
	}
}

pub struct EvaluationStateInternals {
	/// Internal state
	file_cache: RefCell<FxHashMap<SourcePath, FileData>>,
	/// Context initializer, which will be used for imports and everything
	/// [`NoopContextInitializer`] is used by default, most likely you want to have `jrsonnet-stdlib`
	context_initializer: Rc<dyn ContextInitializer>,
	/// Used to resolve file locations/contents
	import_resolver: Rc<dyn ImportResolver>,
}

/// Maintains stack trace and import resolution
#[derive(Clone)]
pub struct State(Rc<EvaluationStateInternals>);

thread_local! {
	pub static DEFAULT_STATE: State = State::builder().build();
	pub static STATE: RefCell<Option<State>> = const {RefCell::new(None)};
}
pub struct StateEnterGuard(PhantomData<()>);
impl Drop for StateEnterGuard {
	fn drop(&mut self) {
		STATE.with_borrow_mut(|v| *v = None);
	}
}

pub struct NestedStateGuard(Option<State>);
impl Drop for NestedStateGuard {
	fn drop(&mut self) {
		let previous = self.0.take();
		STATE.with_borrow_mut(|v| *v = previous);
	}
}

pub fn with_state<V>(v: impl FnOnce(State) -> V) -> V {
	if let Some(state) = STATE.with_borrow(Clone::clone) {
		v(state)
	} else {
		let s = DEFAULT_STATE.with(Clone::clone);
		v(s)
	}
}

impl State {
	pub fn enter(&self) -> StateEnterGuard {
		self.try_enter().expect("entered state already exists")
	}
	pub fn try_enter(&self) -> Option<StateEnterGuard> {
		STATE.with_borrow_mut(|v| {
			if v.is_none() {
				*v = Some(self.clone());
				Some(StateEnterGuard(PhantomData))
			} else {
				None
			}
		})
	}
	pub fn enter_nested(&self) -> NestedStateGuard {
		NestedStateGuard(STATE.with_borrow_mut(|v| v.replace(self.clone())))
	}
	/// Should only be called with path retrieved from [`resolve_path`], may panic otherwise
	pub fn import_resolved_str(&self, path: SourcePath) -> Result<IStr> {
		let mut file_cache = self.file_cache();
		let mut file = file_cache.entry(path.clone());

		let file = match file {
			Entry::Occupied(ref mut d) => d.get_mut(),
			Entry::Vacant(v) => {
				let data = self.import_resolver().load_file_contents(&path)?;
				v.insert(FileData::new_string(
					std::str::from_utf8(&data)
						.map_err(|_| ImportBadFileUtf8(path.clone()))?
						.into(),
				))
			}
		};
		Ok(file
			.get_string()
			.ok_or_else(|| ImportBadFileUtf8(path.clone()))?)
	}
	/// Should only be called with path retrieved from [`resolve_path`], may panic otherwise
	pub fn import_resolved_bin(&self, path: SourcePath) -> Result<IBytes> {
		let mut file_cache = self.file_cache();
		let mut file = file_cache.entry(path.clone());

		let file = match file {
			Entry::Occupied(ref mut d) => d.get_mut(),
			Entry::Vacant(v) => {
				let data = self.import_resolver().load_file_contents(&path)?;
				v.insert(FileData::new_bytes(data.as_slice().into()))
			}
		};
		if let Some(str) = &file.bytes {
			return Ok(str.clone());
		}
		if file.bytes.is_none() {
			file.bytes = Some(
				file.string
					.as_ref()
					.expect("either string or bytes should be set")
					.clone()
					.cast_bytes(),
			);
		}
		Ok(file.bytes.as_ref().expect("just set").clone())
	}
	/// Should only be called with path retrieved from [`resolve_path`], may panic otherwise
	pub fn import_resolved_in<'s>(
		&self,
		s: &mut Scope<'s>,
		path: SourcePath,
	) -> Result<LocalVal<'s>> {
		let mut file_cache = self.file_cache();
		let mut file = file_cache.entry(path.clone());

		let file = match file {
			Entry::Occupied(ref mut d) => d.get_mut(),
			Entry::Vacant(v) => {
				let data = self.import_resolver().load_file_contents(&path)?;
				v.insert(FileData::new_string(
					std::str::from_utf8(&data)
						.map_err(|_| ImportBadFileUtf8(path.clone()))?
						.into(),
				))
			}
		};
		if let Some(val) = &file.evaluated {
			return Ok(val.get(s).root(s));
		}
		let code = file
			.get_string()
			.ok_or_else(|| ImportBadFileUtf8(path.clone()))?;
		let file_name = Source::new(path.clone(), code.clone());
		if file.evaluating {
			bail!(InfiniteRecursionDetected)
		}
		let arena = Bump::new();
		let parsed = parse_jsonnet(&code, &file_name, &arena).map_err(|e| {
			let span = e.location.clone();
			let mut err = Error::from(ImportSyntaxError {
				path: file_name.clone(),
				error: Box::new(e),
			});
			err.trace_mut().0.push(StackTraceElement {
				location: Some(span),
				desc: "parse imported".to_string(),
			});
			err
		})?;
		file.evaluating = true;
		// Dropping file cache guard here, as evaluation may use this map too
		drop(file_cache);
		let res = {
			scope!(let c, s, escapable);
			let (externals, thunks) = self.create_default_context(c, file_name.clone()).build();
			let report = analyze_root(&parsed, file_name, externals);
			drop(arena);
			let r = if report.errored {
				Err(StaticAnalysisError(report.diagnostics_list).into())
			} else {
				debug_assert_eq!(report.root_shape.n_locals as usize, thunks.len());
				debug_assert!(report.root_shape.captures.is_empty());
				let ctx = Context::root(c, thunks);
				let code = c.alloc(report.code);
				evaluate::evaluate(c, ctx, Lir::new(code).project(Code::root))
			};
			c.escape::<Result<HeapVal, Error>>(r)
		};

		let mut file_cache = self.file_cache();
		let mut file = file_cache.entry(path);

		let Entry::Occupied(file) = &mut file else {
			unreachable!("this file was just here")
		};
		let file = file.get_mut();
		file.evaluating = false;
		match res {
			Ok(v) => {
				let evaluated = s.alloc(v.clone());
				file.evaluated = Some(Global::new(s, evaluated));
				Ok(v)
			}
			Err(e) => Err(e),
		}
	}

	/// Has same semantics as `import 'path'` called from `from` file
	pub fn import_from_in<'s>(
		&self,
		s: &mut Scope<'s>,
		from: &SourcePath,
		path: impl AsPathLike,
	) -> Result<LocalVal<'s>> {
		let resolved = self.resolve_from(from, &path)?;
		self.import_resolved_in(s, resolved)
	}
	pub fn import_in<'s>(&self, s: &mut Scope<'s>, path: impl AsPathLike) -> Result<LocalVal<'s>> {
		let resolved = self.resolve_from_default(&path)?;
		self.import_resolved_in(s, resolved)
	}

	/// Creates context with all passed global variables
	pub fn create_default_context<'s>(
		&self,
		s: &mut Scope<'s>,
		source: Source,
	) -> InitialContextBuilder<'s> {
		self.create_default_context_with(s, source, &())
	}

	/// Creates context with all passed global variables, calling custom modifier
	pub fn create_default_context_with<'s>(
		&self,
		s: &mut Scope<'s>,
		source: Source,
		context_initializer: &dyn ContextInitializer,
	) -> InitialContextBuilder<'s> {
		let default_initializer = self.context_initializer();
		let mut builder = InitialContextBuilder::new();
		default_initializer.populate(s, source.clone(), &mut builder);
		context_initializer.populate(s, source, &mut builder);

		builder
	}
}

/// Internals
impl State {
	fn file_cache(&self) -> RefMut<'_, FxHashMap<SourcePath, FileData>> {
		self.0.file_cache.borrow_mut()
	}
}
/// Executes code creating a new stack frame, to be replaced with try{}
pub fn in_frame<T>(
	e: CallLocation<'_>,
	frame_desc: impl FnOnce() -> String,
	f: impl FnOnce() -> Result<T>,
) -> Result<T> {
	let _guard = check_depth()?;

	f().with_description_src(e, frame_desc)
}

/// Executes code creating a new stack frame, to be replaced with try{}
pub fn in_description_frame<T>(
	frame_desc: impl FnOnce() -> String,
	f: impl FnOnce() -> Result<T>,
) -> Result<T> {
	let _guard = check_depth()?;

	f().with_description(frame_desc)
}

pub struct InitialUnderscore(pub Val);
impl ContextInitializer for InitialUnderscore {
	fn populate<'s>(
		&self,
		s: &mut Scope<'s>,
		_for_file: Source,
		builder: &mut InitialContextBuilder<'s>,
	) {
		builder.bind("_", Thunk::evaluated(self.0.to_val(s)));
	}

	fn as_any(&self) -> &dyn Any {
		self
	}
}

pub struct PreparedSnippet {
	code: Global<Code>,
	externals: Global<GcSlice<HeapThunk>>,
}

/// Raw methods evaluate passed values but don't perform TLA execution
impl State {
	fn prepare_parts<'s>(
		&self,
		s: &mut Scope<'s>,
		name: IStr,
		code: IStr,
		context_initializer: &dyn ContextInitializer,
	) -> Result<(Local<'s, Code>, Vec<Thunk<'s>>)> {
		let source = Source::new_virtual(name, code.clone());
		let arena = Bump::new();
		let parsed = parse_jsonnet(&code, &source, &arena).map_err(|e| ImportSyntaxError {
			path: source.clone(),
			error: Box::new(e),
		})?;
		let (externals, thunks) = self
			.create_default_context_with(s, source.clone(), context_initializer)
			.build();
		let report = analyze_root(&parsed, source, externals);
		if report.errored {
			return Err(StaticAnalysisError(report.diagnostics_list).into());
		}
		debug_assert_eq!(report.root_shape.n_locals as usize, thunks.len());
		debug_assert!(report.root_shape.captures.is_empty());
		Ok((s.alloc(report.code), thunks))
	}
	/// Parses and analyses the given snippet with a custom context
	/// modifier.
	pub fn prepare_snippet_with_in(
		&self,
		s: &mut Scope<'_>,
		name: impl Into<IStr>,
		code: impl Into<IStr>,
		context_initializer: &dyn ContextInitializer,
	) -> Result<PreparedSnippet> {
		let (lir, thunks) = self.prepare_parts(s, name.into(), code.into(), context_initializer)?;
		let externals = s.alloc_as::<GcSlice<HeapThunk>>(thunks);
		Ok(PreparedSnippet {
			code: Global::new(s, lir),
			externals: Global::new(s, externals),
		})
	}
	pub fn prepare_snippet_with(
		&self,
		name: impl Into<IStr>,
		code: impl Into<IStr>,
		context_initializer: &dyn ContextInitializer,
	) -> Result<PreparedSnippet> {
		with_scope(|s| self.prepare_snippet_with_in(s, name, code, context_initializer))
	}
	/// Parses and analyses the given snippet
	pub fn prepare_snippet(
		&self,
		name: impl Into<IStr>,
		code: impl Into<IStr>,
	) -> Result<PreparedSnippet> {
		self.prepare_snippet_with(name, code, &())
	}
	pub fn evaluate_prepared_snippet_in<'s>(
		&self,
		s: &mut Scope<'s>,
		prepared: &PreparedSnippet,
	) -> Result<LocalVal<'s>> {
		let thunks = prepared.externals.get(s).root(s);
		let ctx = Context::root(s, thunks);
		let code = prepared.code.root(s);
		evaluate::evaluate(s, ctx, Lir::new(code).project(Code::root))
	}
	/// Parses and evaluates the given snippet with custom context modifier
	pub fn evaluate_snippet_with_in<'s>(
		&self,
		s: &mut Scope<'s>,
		name: impl Into<IStr>,
		code: impl Into<IStr>,
		context_initializer: &dyn ContextInitializer,
	) -> Result<LocalVal<'s>> {
		let (lir, thunks) = self.prepare_parts(s, name.into(), code.into(), context_initializer)?;
		let ctx = Context::root(s, thunks);
		evaluate::evaluate(s, ctx, Lir::new(lir).project(Code::root))
	}
	/// Parses and evaluates the given snippet
	pub fn evaluate_snippet_in<'s>(
		&self,
		s: &mut Scope<'s>,
		name: impl Into<IStr>,
		code: impl Into<IStr>,
	) -> Result<LocalVal<'s>> {
		self.evaluate_snippet_with_in(s, name, code, &())
	}
}

/// Settings utilities
impl State {
	// Only panics in case of [`ImportResolver`] contract violation
	#[allow(clippy::missing_panics_doc)]
	pub fn resolve_from(&self, from: &SourcePath, path: &dyn AsPathLike) -> Result<SourcePath> {
		self.import_resolver().resolve_from(from, path)
	}
	#[allow(clippy::missing_panics_doc)]
	pub fn resolve_from_default(&self, path: &dyn AsPathLike) -> Result<SourcePath> {
		self.import_resolver().resolve_from_default(path)
	}
	pub fn import_resolver(&self) -> &dyn ImportResolver {
		&*self.0.import_resolver
	}
	pub fn context_initializer(&self) -> &dyn ContextInitializer {
		&*self.0.context_initializer
	}
}

impl State {
	pub fn builder() -> StateBuilder {
		StateBuilder::default()
	}
}

impl Default for State {
	fn default() -> Self {
		Self::builder().build()
	}
}

#[derive(Default)]
pub struct StateBuilder {
	import_resolver: Option<Rc<dyn ImportResolver>>,
	context_initializer: Option<Rc<dyn ContextInitializer>>,
}
impl StateBuilder {
	pub fn import_resolver(&mut self, import_resolver: impl ImportResolver) -> &mut Self {
		let _ = self.import_resolver.insert(Rc::new(import_resolver));
		self
	}
	pub fn context_initializer(
		&mut self,
		context_initializer: impl ContextInitializer + 'static,
	) -> &mut Self {
		let _ = self
			.context_initializer
			.insert(Rc::new(context_initializer));
		self
	}
	pub fn build(mut self) -> State {
		State(Rc::new(EvaluationStateInternals {
			file_cache: RefCell::new(FxHashMap::new()),
			context_initializer: self
				.context_initializer
				.take()
				.unwrap_or_else(|| Rc::new(())),
			import_resolver: self
				.import_resolver
				.take()
				.unwrap_or_else(|| Rc::new(DummyImportResolver)),
		}))
	}
}
