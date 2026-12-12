use std::collections::{HashMap, HashSet};

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::{
	Attribute, Data, DeriveInput, Error, Fields, GenericArgument, GenericParam, Generics, Ident,
	Lifetime, Path, PathArguments, Result, Type, parse_macro_input, parse_quote,
};

/// Derives `Trace`, `Rootable` and the related traits for the heap form of a
/// gc type, and generates its rooted mirror.
///
/// The derive is applied to the heap form: the type whose gc pointers are
/// `Member`s. The generated rooted mirror has the same shape, a scope
/// lifetime, and the fields replaced with their rooted forms (`Local` in
/// place of `Member`). It is named `Foo` for `HeapFoo`, and `FooRooted` for
/// `Foo`.
///
/// The type should not implement `Drop`.
///
/// # Type attributes
///
/// - `#[gc(drop = none | deferred | send)]` - how the drop glue of the type
///   is run, see `DropKind`. Defaults to `none`, so the types having drop
///   glue need to declare either `deferred` or `send`.
/// - `#[gc(non_moving)]` - objects of the type are never moved by the
///   collector, implements `NonMoving`.
/// - `#[gc(no_root)]` - do not implement `RootClone`, the value can't be
///   copied out of the heap.
/// - `#[gc(rooted = Name)]` - name of the rooted mirror.
/// - `#[gc(rooted_derive(Clone, ...))]` - derives for the rooted mirror.
/// - `#[gc(unsafe_drop)]` - allow the type to implement `Drop`.
/// - `#[gc(unsafe_on_unroot = path)]` - call `path(&rooted)` every time a
///   rooted value of the type is converted to the heap form, i.e. is about to
///   be stored in the heap. Not called when the heap form is copied or rooted.
///   The function is called in the middle of a heap write: it should not
///   allocate in the heap, run the garbage collection, or enter a scope.
/// - `#[gc(crate = path)]` - path to the `jrsonnet_gc` crate.
///
/// # Field attributes
///
/// - `#[gc(leaf)]` - the field holds no gc pointers (is `NoGc`), and has the
///   same type in the rooted mirror.
/// - `#[gc(unsafe_skip)]` - do not trace the field, with no checks.
#[proc_macro_derive(Trace, attributes(gc))]
pub fn derive_trace(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
	let input = parse_macro_input!(input as DeriveInput);
	match derive(&input) {
		Ok(v) => v.into(),
		Err(e) => e.to_compile_error().into(),
	}
}

/// Derives `Trace`, `NoGc`, `Rootable` and the related traits for a type
/// which holds no gc pointers.
///
/// Every field should be `NoGc`. The heap and the rooted forms of the type
/// are the type itself. `RootClone` is only implemented if the type is
/// `Clone`, and `SendDrop` if it is `Send`.
///
/// # Type attributes
///
/// - `#[leaf(non_moving)]` - objects of the type are never moved by the
///   collector, implements `NonMoving`.
/// - `#[leaf(crate = path)]` - path to the `jrsonnet_gc` crate.
#[proc_macro_derive(Leaf, attributes(leaf))]
pub fn derive_leaf(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
	let input = parse_macro_input!(input as DeriveInput);
	match leaf(&input) {
		Ok(v) => v.into(),
		Err(e) => e.to_compile_error().into(),
	}
}

#[allow(clippy::too_many_lines)]
fn leaf(input: &DeriveInput) -> Result<TokenStream> {
	let mut krate: Path = parse_quote! { ::jrsonnet_gc };
	let mut non_moving = false;
	for attr in input.attrs.iter().filter(|a| a.path().is_ident("leaf")) {
		attr.parse_nested_meta(|meta| {
			if meta.path.is_ident("crate") {
				krate = meta.value()?.parse()?;
			} else if meta.path.is_ident("non_moving") {
				non_moving = true;
			} else {
				return Err(meta.error("unknown leaf attribute"));
			}
			Ok(())
		})?;
	}
	let name = &input.ident;
	let field_tys: Vec<&Type> = match &input.data {
		Data::Struct(s) => s.fields.iter().map(|f| &f.ty).collect(),
		Data::Enum(e) => e
			.variants
			.iter()
			.flat_map(|v| v.fields.iter().map(|f| &f.ty))
			.collect(),
		Data::Union(u) => {
			return Err(Error::new_spanned(
				u.union_token,
				"unions are not supported",
			));
		}
	};
	let generics = add_bound(&input.generics, &quote! { #krate::NoGc });
	let (g_impl, g_ty, g_where) = generics.split_for_impl();
	let mut heap_generics = generics.clone();
	heap_generics.params.insert(
		0,
		GenericParam::Lifetime(syn::LifetimeParam::new(Lifetime::new(
			"'__r",
			Span::call_site(),
		))),
	);
	let (h_impl, _, h_where) = heap_generics.split_for_impl();
	let mut clone_generics = generics.clone();
	clone_generics
		.make_where_clause()
		.predicates
		.push(parse_quote! { for<'__c> #name #g_ty: ::core::clone::Clone });
	let (c_impl, _, c_where) = clone_generics.split_for_impl();
	let mut send_generics = generics.clone();
	send_generics
		.make_where_clause()
		.predicates
		.push(parse_quote! { for<'__c> #name #g_ty: ::core::marker::Send });
	let (sd_impl, _, sd_where) = send_generics.split_for_impl();
	let send_drop = quote! {
		#[allow(clippy::trait_duplication_in_bounds)]
		unsafe impl #sd_impl #krate::SendDrop for #name #g_ty #sd_where {}
	};
	let root_clone = quote! {
		#[allow(clippy::trait_duplication_in_bounds)]
		impl #c_impl #krate::RootClone for #name #g_ty #c_where {
			#[inline]
			fn root(&self, _: &#krate::Scope<'_>) -> Self {
				::core::clone::Clone::clone(self)
			}
			#[inline]
			unsafe fn copy_unrooted(&self) -> Self {
				::core::clone::Clone::clone(self)
			}
		}
	};
	let non_moving_impl = if non_moving {
		quote! {
			#[allow(clippy::trait_duplication_in_bounds)]
			unsafe impl #g_impl #krate::NonMoving for #name #g_ty #g_where {}
		}
	} else {
		quote! {}
	};
	Ok(quote! {
		#[allow(clippy::trait_duplication_in_bounds)]
		unsafe impl #g_impl #krate::Trace for #name #g_ty #g_where {
			const NEEDS_TRACE: bool = false;
			const NON_MOVING: bool = #non_moving;
			const DROP: #krate::DropKind = if ::core::mem::needs_drop::<Self>() {
				#krate::DropKind::Deferred
			} else {
				#krate::DropKind::None
			};
			#[inline(always)]
			fn trace(&self, _: &mut #krate::Visitor<'_>) {}
		}
		#[allow(clippy::trait_duplication_in_bounds)]
		unsafe impl #g_impl #krate::NoGc for #name #g_ty #g_where {}
		#[allow(clippy::trait_duplication_in_bounds)]
		unsafe impl #g_impl #krate::Rootable for #name #g_ty #g_where {
			type Rooted<'__s> = Self;
			#[inline(always)]
			unsafe fn unroot(r: Self) -> Self {
				r
			}
			#[inline(always)]
			fn visit_locals(_: &Self, _: &mut dyn FnMut(#krate::RawGc)) {}
		}
		#[allow(clippy::trait_duplication_in_bounds)]
		impl #h_impl #krate::IntoHeap<'__r> for #name #g_ty #h_where {
			type Heap = Self;
			#[inline]
			fn into_rooted(self) -> Self {
				self
			}
		}
		#non_moving_impl
		#root_clone
		#send_drop
		const _: () = {
			fn __assert_nogc<__T: ?::core::marker::Sized + #krate::NoGc>() {}
			#[allow(dead_code)]
			fn __check_fields #g_impl () #g_where {
				#(__assert_nogc::<#field_tys>();)*
			}
		};
	})
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum DropDecl {
	#[default]
	None,
	Deferred,
	Send,
}

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
struct TypeAttrs {
	drop: DropDecl,
	leaf: bool,
	unsafe_drop: bool,
	no_root: bool,
	unsafe_on_unroot: Option<Path>,
	trace_only: bool,
	non_moving: bool,
	rooted: Option<Ident>,
	rooted_derive: Vec<Path>,
	krate: Option<Path>,
	leaves: Vec<Ident>,
	rooted_names: Vec<(Ident, Ident)>,
}

fn parse_type_attrs(attrs: &[Attribute]) -> Result<TypeAttrs> {
	let mut out = TypeAttrs::default();
	for attr in attrs.iter().filter(|a| a.path().is_ident("gc")) {
		attr.parse_nested_meta(|meta| {
			if meta.path.is_ident("leaf") {
				out.leaf = true;
			} else if meta.path.is_ident("unsafe_drop") {
				out.unsafe_drop = true;
			} else if meta.path.is_ident("no_root") {
				out.no_root = true;
			} else if meta.path.is_ident("unsafe_on_unroot") {
				out.unsafe_on_unroot = Some(meta.value()?.parse()?);
			} else if meta.path.is_ident("trace_only") {
				out.trace_only = true;
			} else if meta.path.is_ident("non_moving") {
				out.non_moving = true;
			} else if meta.path.is_ident("rooted") {
				out.rooted = Some(meta.value()?.parse()?);
			} else if meta.path.is_ident("rooted_derive") {
				meta.parse_nested_meta(|m| {
					out.rooted_derive.push(m.path);
					Ok(())
				})?;
			} else if meta.path.is_ident("drop") {
				let kind: Ident = meta.value()?.parse()?;
				out.drop = match kind.to_string().as_str() {
					"none" => DropDecl::None,
					"deferred" => DropDecl::Deferred,
					"send" => DropDecl::Send,
					_ => {
						return Err(Error::new_spanned(
							kind,
							"expected one of: none, deferred, send",
						));
					}
				};
			} else if meta.path.is_ident("crate") {
				out.krate = Some(meta.value()?.parse()?);
			} else if meta.path.is_ident("leaves") {
				meta.parse_nested_meta(|m| {
					out.leaves.push(m.path.require_ident()?.clone());
					Ok(())
				})?;
			} else if meta.path.is_ident("rooted_names") {
				meta.parse_nested_meta(|m| {
					let heap = m.path.require_ident()?.clone();
					out.rooted_names.push((heap, m.value()?.parse()?));
					Ok(())
				})?;
			} else {
				return Err(meta.error("unknown gc attribute"));
			}
			Ok(())
		})?;
	}
	Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldMode {
	Normal,
	Skip,
	Leaf,
	Copy,
}

fn parse_field_mode(attrs: &[Attribute]) -> Result<FieldMode> {
	let mut mode = FieldMode::Normal;
	for attr in attrs.iter().filter(|a| a.path().is_ident("gc")) {
		attr.parse_nested_meta(|meta| {
			if meta.path.is_ident("unsafe_skip") {
				mode = FieldMode::Skip;
			} else if meta.path.is_ident("leaf") {
				mode = FieldMode::Leaf;
			} else if meta.path.is_ident("copy") {
				mode = FieldMode::Copy;
			} else {
				return Err(meta.error("unknown gc field attribute"));
			}
			Ok(())
		})?;
	}
	Ok(mode)
}

struct Ctx {
	krate: Path,
	params: HashSet<Ident>,
	lt: Lifetime,
	leaves: HashSet<String>,
	rooted_names: HashMap<String, Ident>,
}

fn mentions_ident(ty: &Type, ident: &Ident) -> bool {
	struct Finder<'a> {
		ident: &'a Ident,
		found: bool,
	}
	impl<'ast> syn::visit::Visit<'ast> for Finder<'_> {
		fn visit_ident(&mut self, i: &'ast Ident) {
			if i == self.ident {
				self.found = true;
			}
		}
	}
	let mut finder = Finder {
		ident,
		found: false,
	};
	syn::visit::visit_type(&mut finder, ty);
	finder.found
}

fn heap_stripped(name: &str) -> Option<&str> {
	let rest = name.strip_prefix("Heap")?;
	rest.starts_with(|c: char| c.is_ascii_uppercase())
		.then_some(rest)
}

const LEAVES: &[&str] = &[
	"bool",
	"char",
	"u8",
	"u16",
	"u32",
	"u64",
	"u128",
	"usize",
	"i8",
	"i16",
	"i32",
	"i64",
	"i128",
	"isize",
	"f32",
	"f64",
	"str",
	"String",
	"Rc",
	"Arc",
	"Cell",
	"RefCell",
	"OnceCell",
	"PhantomData",
	"Duration",
	"NonZeroU8",
	"NonZeroU16",
	"NonZeroU32",
	"NonZeroU64",
	"NonZeroU128",
	"NonZeroUsize",
	"NonZeroI8",
	"NonZeroI16",
	"NonZeroI32",
	"NonZeroI64",
	"NonZeroI128",
	"NonZeroIsize",
	"IStr",
	"IBytes",
	"Ordering",
	"HashSet",
	"FxHashSet",
	"BTreeSet",
];

fn type_args(args: &PathArguments) -> Vec<&Type> {
	match args {
		PathArguments::AngleBracketed(a) => a
			.args
			.iter()
			.filter_map(|a| match a {
				GenericArgument::Type(t) => Some(t),
				_ => None,
			})
			.collect(),
		_ => vec![],
	}
}

impl Ctx {
	#[allow(clippy::too_many_lines)]
	fn map_ty(&self, ty: &Type) -> (TokenStream, bool) {
		let krate = &self.krate;
		let lt = &self.lt;
		match ty {
			Type::Paren(p) => self.map_ty(&p.elem),
			Type::Group(g) => self.map_ty(&g.elem),
			Type::Tuple(t) => {
				let mut uses = false;
				let elems = t
					.elems
					.iter()
					.map(|e| {
						let (m, u) = self.map_ty(e);
						uses |= u;
						m
					})
					.collect::<Vec<_>>();
				if elems.is_empty() {
					(quote! { () }, false)
				} else {
					(quote! { (#(#elems,)*) }, uses)
				}
			}
			Type::Array(a) => {
				let (m, u) = self.map_ty(&a.elem);
				let len = &a.len;
				(quote! { [#m; #len] }, u)
			}
			Type::Slice(a) => {
				let (m, u) = self.map_ty(&a.elem);
				(quote! { [#m] }, u)
			}
			Type::Path(p) if p.qself.is_none() => {
				let path = &p.path;
				let Some(last) = path.segments.last() else {
					return (quote! { #ty }, false);
				};
				let name = last.ident.to_string();
				let args = type_args(&last.arguments);
				if path.segments.len() == 1
					&& last.arguments.is_empty()
					&& self.params.contains(&last.ident)
				{
					let ident = &last.ident;
					return (quote! { <#ident as #krate::Rootable>::Rooted<#lt> }, true);
				}
				match (name.as_str(), args.as_slice()) {
					("Member", [inner]) => (quote! { #krate::Local<#lt, #inner> }, true),
					("OptMember", [inner]) => (
						quote! { ::core::option::Option<#krate::Local<#lt, #inner>> },
						true,
					),
					("HeapIStr", []) => (quote! { #krate::IStr }, true),
					("HeapLStr", []) => (quote! { #krate::LStr }, true),
					("HeapIBytes", []) => (quote! { #krate::IBytes }, true),
					("GcCell", [inner]) => self.map_ty(inner),
					("GcOnceCell", [inner]) => {
						let (m, u) = self.map_ty(inner);
						(quote! { ::core::option::Option<#m> }, u)
					}
					("GcCellVec" | "GcSlice", [inner]) => {
						let (m, _) = self.map_ty(inner);
						(quote! { ::std::vec::Vec<#m> }, true)
					}
					("GcCellMap" | "GcMap", [k, v, rest @ ..]) => {
						let (mk, _) = self.map_ty(k);
						let (mv, _) = self.map_ty(v);
						(
							quote! { ::std::collections::HashMap<#mk, #mv #(, #rest)*> },
							true,
						)
					}
					("Option" | "Vec" | "Box", [inner]) => {
						let (m, u) = self.map_ty(inner);
						if !u {
							return (quote! { #ty }, false);
						}
						let mut path = path.clone();
						let seg = path.segments.last_mut().expect("nonempty");
						seg.arguments = PathArguments::AngleBracketed(parse_quote! { <#m> });
						(quote! { #path }, true)
					}
					("Result", [ok, err]) => {
						let (mo, uo) = self.map_ty(ok);
						let (me, ue) = self.map_ty(err);
						if !uo && !ue {
							return (quote! { #ty }, false);
						}
						(quote! { ::core::result::Result<#mo, #me> }, true)
					}
					("HashMap" | "BTreeMap" | "FxHashMap", [k, v, rest @ ..]) => {
						let (mv, uv) = self.map_ty(v);
						if !uv {
							return (quote! { #ty }, false);
						}
						let mut path = path.clone();
						let seg = path.segments.last_mut().expect("nonempty");
						seg.arguments =
							PathArguments::AngleBracketed(parse_quote! { <#k, #mv #(, #rest)*> });
						(quote! { #path }, true)
					}
					_ if LEAVES.contains(&name.as_str()) || self.leaves.contains(&name) => {
						(quote! { #ty }, false)
					}
					_ => {
						let mut path = path.clone();
						let seg = path.segments.last_mut().expect("nonempty");
						seg.ident = self.rooted_names.get(&name).map_or_else(
							|| {
								heap_stripped(&name).map_or_else(
									|| format_ident!("{}Rooted", seg.ident),
									|rest| Ident::new(rest, seg.ident.span()),
								)
							},
							Clone::clone,
						);
						let args = type_args(&seg.arguments)
							.into_iter()
							.cloned()
							.collect::<Vec<_>>();
						seg.arguments =
							PathArguments::AngleBracketed(parse_quote! { <#lt #(, #args)*> });
						(quote! { #path }, true)
					}
				}
			}
			_ => (quote! { #ty }, false),
		}
	}
}

struct FieldInfo {
	binding: Ident,
	member: TokenStream,
	ty: Type,
	vis: syn::Visibility,
	mode: FieldMode,
	mapped: TokenStream,
	uses_lt: bool,
}

struct VariantInfo {
	path_self: TokenStream,
	path_rooted: TokenStream,
	ident: Option<Ident>,
	style: Style,
	fields: Vec<FieldInfo>,
}

#[derive(Clone, Copy)]
enum Style {
	Named,
	Tuple,
	Unit,
}

fn collect_fields(ctx: &Ctx, fields: &Fields, type_leaf: bool) -> Result<(Style, Vec<FieldInfo>)> {
	let style = match fields {
		Fields::Named(_) => Style::Named,
		Fields::Unnamed(_) => Style::Tuple,
		Fields::Unit => Style::Unit,
	};
	let mut out = Vec::new();
	for (i, f) in fields.iter().enumerate() {
		let mut mode = parse_field_mode(&f.attrs)?;
		if type_leaf && mode == FieldMode::Normal {
			mode = FieldMode::Leaf;
		}
		let (binding, member) = f.ident.as_ref().map_or_else(
			|| {
				let idx = syn::Index::from(i);
				(format_ident!("__f{}", i), quote! { #idx })
			},
			|id| (id.clone(), quote! { #id }),
		);
		let (mapped, uses_lt) = if mode == FieldMode::Normal {
			ctx.map_ty(&f.ty)
		} else {
			let ty = &f.ty;
			(quote! { #ty }, false)
		};
		out.push(FieldInfo {
			binding,
			member,
			ty: f.ty.clone(),
			vis: f.vis.clone(),
			mode,
			mapped,
			uses_lt,
		});
	}
	Ok((style, out))
}

fn pattern(path: &TokenStream, style: Style, fields: &[FieldInfo]) -> TokenStream {
	let members = fields.iter().map(|f| &f.member);
	let bindings = fields.iter().map(|f| &f.binding);
	match style {
		Style::Named => quote! { #path { #(#bindings),* } },
		Style::Tuple => quote! { #path { #(#members: #bindings),* } },
		Style::Unit => quote! { #path },
	}
}

fn construct(
	path: &TokenStream,
	style: Style,
	fields: &[FieldInfo],
	values: &[TokenStream],
) -> TokenStream {
	let members = fields.iter().map(|f| &f.member);
	match style {
		Style::Named | Style::Tuple => quote! { #path { #(#members: #values),* } },
		Style::Unit => quote! { #path },
	}
}

fn add_bound(generics: &Generics, bound: &TokenStream) -> Generics {
	let mut g = generics.clone();
	for p in &mut g.params {
		if let GenericParam::Type(t) = p {
			let bound: syn::TypeParamBound = parse_quote! { #bound };
			let tokens = quote! { #bound }.to_string();
			if !t.bounds.iter().any(|b| quote! { #b }.to_string() == tokens) {
				t.bounds.push(bound);
			}
		}
	}
	g
}

#[allow(clippy::too_many_lines)]
fn derive(input: &DeriveInput) -> Result<TokenStream> {
	let attrs = parse_type_attrs(&input.attrs)?;
	if let (true, Some(hook)) = (attrs.trace_only, &attrs.unsafe_on_unroot) {
		return Err(Error::new_spanned(
			hook,
			"`trace_only` types have no generated `unroot` to hook",
		));
	}
	for p in &input.generics.params {
		if let GenericParam::Lifetime(l) = p {
			return Err(Error::new_spanned(
				l,
				"gc types can not have lifetime parameters",
			));
		}
	}
	let krate: Path = attrs
		.krate
		.clone()
		.unwrap_or_else(|| parse_quote! { ::jrsonnet_gc });
	let lt = Lifetime::new("'__s", Span::call_site());
	let params = input
		.generics
		.type_params()
		.map(|t| t.ident.clone())
		.collect::<HashSet<_>>();
	let ctx = Ctx {
		krate: krate.clone(),
		params,
		lt: lt.clone(),
		leaves: attrs.leaves.iter().map(ToString::to_string).collect(),
		rooted_names: attrs
			.rooted_names
			.iter()
			.map(|(heap, rooted)| (heap.to_string(), rooted.clone()))
			.collect(),
	};
	let name = &input.ident;
	let vis = &input.vis;
	let name_str = name.to_string();
	let rooted_name = match (heap_stripped(&name_str), &attrs.rooted) {
		(_, Some(r)) => r.clone(),
		(Some(rest), None) => Ident::new(rest, name.span()),
		(None, None) => format_ident!("{}Rooted", name),
	};

	let mut variants = Vec::new();
	let is_enum;
	match &input.data {
		Data::Struct(s) => {
			is_enum = false;
			let (style, fields) = collect_fields(&ctx, &s.fields, attrs.leaf)?;
			variants.push(VariantInfo {
				path_self: quote! { Self },
				path_rooted: quote! { #rooted_name },
				ident: None,
				style,
				fields,
			});
		}
		Data::Enum(e) => {
			is_enum = true;
			for v in &e.variants {
				let (style, fields) = collect_fields(&ctx, &v.fields, attrs.leaf)?;
				let id = &v.ident;
				variants.push(VariantInfo {
					path_self: quote! { Self::#id },
					path_rooted: quote! { #rooted_name::#id },
					ident: Some(id.clone()),
					style,
					fields,
				});
			}
		}
		Data::Union(u) => {
			return Err(Error::new_spanned(
				u.union_token,
				"unions are not supported",
			));
		}
	}

	let all_fields = || variants.iter().flat_map(|v| v.fields.iter());
	let has_mirror = all_fields().any(|f| f.uses_lt);

	let (_, ty_generics, _) = input.generics.split_for_impl();
	let self_ty = quote! { #name #ty_generics };

	let trace_generics = add_bound(&input.generics, &quote! { #krate::Trace });
	let mut trace_generics = trace_generics;
	{
		let wc = trace_generics.make_where_clause();
		for f in all_fields() {
			let ty = &f.ty;
			match f.mode {
				FieldMode::Leaf => wc.predicates.push(parse_quote! { #ty: #krate::NoGc }),
				FieldMode::Copy => wc
					.predicates
					.push(parse_quote! { #ty: ::core::marker::Copy }),
				FieldMode::Normal | FieldMode::Skip => {}
			}
		}
	}
	let (t_impl, _, t_where) = trace_generics.split_for_impl();

	let self_recursive = all_fields()
		.filter(|f| f.mode == FieldMode::Normal)
		.any(|f| mentions_ident(&f.ty, name));
	let needs_trace = all_fields()
		.filter(|f| f.mode == FieldMode::Normal && !self_recursive)
		.map(|f| {
			let ty = &f.ty;
			quote! { || <#ty as #krate::Trace>::NEEDS_TRACE }
		});
	let needs_trace_base = self_recursive;
	let has_cells = all_fields()
		.filter(|f| f.mode == FieldMode::Normal && !mentions_ident(&f.ty, name))
		.map(|f| {
			let ty = &f.ty;
			quote! { || <#ty as #krate::Trace>::HAS_CELLS }
		});
	let trace_arms = variants.iter().map(|v| {
		let pat = pattern(&v.path_self, v.style, &v.fields);
		let calls = v
			.fields
			.iter()
			.filter(|f| f.mode == FieldMode::Normal)
			.map(|f| {
				let b = &f.binding;
				quote! { #krate::Trace::trace(#b, __visitor); }
			});
		quote! { #pat => { #(#calls)* } }
	});
	let trace_body = if variants.is_empty() {
		quote! { match *self {} }
	} else {
		quote! {
			match self { #(#trace_arms)* }
		}
	};

	let drop_kind = match attrs.drop {
		DropDecl::None => quote! { #krate::DropKind::None },
		DropDecl::Deferred => quote! { #krate::DropKind::Deferred },
		DropDecl::Send => quote! { #krate::DropKind::Send },
	};
	let non_moving = attrs.non_moving;
	let trace_impl = quote! {
		#[allow(clippy::trait_duplication_in_bounds)]
		unsafe impl #t_impl #krate::Trace for #self_ty #t_where {
			const NEEDS_TRACE: bool = #needs_trace_base #(#needs_trace)*;
			const HAS_CELLS: bool = false #(#has_cells)*;
			const DROP: #krate::DropKind = #drop_kind;
			const NON_MOVING: bool = #non_moving;
			#[inline]
			#[allow(unused_variables)]
			fn trace(&self, __visitor: &mut #krate::Visitor<'_>) {
				#trace_body
			}
		}
	};

	let non_moving_impl = if attrs.non_moving {
		quote! {
			#[allow(clippy::trait_duplication_in_bounds)]
			unsafe impl #t_impl #krate::NonMoving for #self_ty #t_where {}
		}
	} else {
		quote! {}
	};

	let nogc_impl = if attrs.leaf {
		quote! {
			#[allow(clippy::trait_duplication_in_bounds)]
			unsafe impl #t_impl #krate::NoGc for #self_ty #t_where {}
		}
	} else {
		quote! {}
	};

	let rootable_generics = add_bound(&input.generics, &quote! { #krate::Rootable });
	let (r_impl, _, r_where) = rootable_generics.split_for_impl();
	let rootclone_generics = add_bound(&input.generics, &quote! { #krate::RootClone });
	let (rc_impl, _, rc_where) = rootclone_generics.split_for_impl();

	let mut mirror_generics = rootable_generics.clone();
	mirror_generics.params.insert(
		0,
		GenericParam::Lifetime(syn::LifetimeParam::new(lt.clone())),
	);
	let (m_impl, m_ty, m_where) = mirror_generics.split_for_impl();

	let (mirror_def, rooted_ty) = if has_mirror {
		let derives = &attrs.rooted_derive;
		let derive_attr = if derives.is_empty() {
			quote! {}
		} else {
			quote! { #[derive(#(#derives),*)] }
		};
		let lt_name = lt.to_string();
		let uses_lt = all_fields().any(|f| f.mapped.to_string().contains(&lt_name));
		let (def_name, def_generics) = if uses_lt {
			(rooted_name.clone(), mirror_generics.clone())
		} else {
			(
				format_ident!("__{}", rooted_name),
				rootable_generics.clone(),
			)
		};
		let mirror_params = def_generics.params.iter();
		let body = if is_enum {
			let vs = variants.iter().map(|v| {
				let id = v.ident.as_ref().expect("enum variant");
				let fs = v.fields.iter().map(|f| {
					let m = &f.mapped;
					let b = &f.binding;
					if matches!(v.style, Style::Named) {
						quote! { #b: #m }
					} else {
						quote! { #m }
					}
				});
				match v.style {
					Style::Named => quote! { #id { #(#fs),* } },
					Style::Tuple => quote! { #id ( #(#fs),* ) },
					Style::Unit => quote! { #id },
				}
			});
			quote! { #derive_attr #[allow(non_camel_case_types)] #vis enum #def_name < #(#mirror_params),* > #m_where { #(#vs),* } }
		} else {
			let v = &variants[0];
			let fs = v.fields.iter().map(|f| {
				let m = &f.mapped;
				let fvis = &f.vis;
				let b = &f.binding;
				if matches!(v.style, Style::Named) {
					quote! { #fvis #b: #m }
				} else {
					quote! { #fvis #m }
				}
			});
			match v.style {
				Style::Named => {
					quote! { #derive_attr #[allow(non_camel_case_types)] #vis struct #def_name < #(#mirror_params),* > #m_where { #(#fs),* } }
				}
				Style::Tuple => {
					quote! { #derive_attr #[allow(non_camel_case_types)] #vis struct #def_name < #(#mirror_params),* > ( #(#fs),* ) #m_where; }
				}
				Style::Unit => unreachable!("unit struct has no lifetime-using fields"),
			}
		};
		let body = if uses_lt {
			body
		} else {
			let alias_params = mirror_generics.params.iter();
			let (_, def_ty, _) = def_generics.split_for_impl();
			quote! {
				#body
				#[allow(type_alias_bounds, non_camel_case_types)]
				#vis type #rooted_name < #(#alias_params),* > = #def_name #def_ty;
			}
		};
		(body, quote! { #rooted_name #m_ty })
	} else {
		let alias_params = mirror_generics.params.iter().map(|p| match p {
			GenericParam::Type(t) => {
				let id = &t.ident;
				quote! { #id }
			}
			GenericParam::Lifetime(l) => {
				let l = &l.lifetime;
				quote! { #l }
			}
			GenericParam::Const(c) => quote! { #c },
		});
		(
			quote! {
				#[allow(type_alias_bounds, non_camel_case_types)]
				#vis type #rooted_name < #(#alias_params),* > = #self_ty;
			},
			self_ty.clone(),
		)
	};

	let unroot_arms = variants.iter().map(|v| {
		let src_path = if has_mirror {
			v.path_rooted.clone()
		} else {
			v.path_self.clone()
		};
		let pat = pattern(&src_path, v.style, &v.fields);
		let values = v
			.fields
			.iter()
			.map(|f| {
				let b = &f.binding;
				let ty = &f.ty;
				if f.uses_lt {
					quote! { unsafe { <#ty as #krate::Rootable>::unroot(#b) } }
				} else {
					quote! { #b }
				}
			})
			.collect::<Vec<_>>();
		let cons = construct(&v.path_self, v.style, &v.fields, &values);
		quote! { #pat => #cons, }
	});
	let visit_arms = variants.iter().map(|v| {
		let src_path = if has_mirror {
			v.path_rooted.clone()
		} else {
			v.path_self.clone()
		};
		let pat = pattern(&src_path, v.style, &v.fields);
		let calls = v.fields.iter().filter(|f| f.uses_lt).map(|f| {
			let b = &f.binding;
			let ty = &f.ty;
			quote! { <#ty as #krate::Rootable>::visit_locals(#b, __f); }
		});
		quote! { #pat => { #(#calls)* } }
	});
	let root_arms = variants.iter().map(|v| {
		let pat = pattern(&v.path_self, v.style, &v.fields);
		let dst_path = if has_mirror {
			v.path_rooted.clone()
		} else {
			v.path_self.clone()
		};
		let values = v
			.fields
			.iter()
			.map(|f| {
				let b = &f.binding;
				let ty = &f.ty;
				if f.uses_lt {
					quote! { <#ty as #krate::RootClone>::root(#b, __scope) }
				} else {
					quote! { ::core::clone::Clone::clone(#b) }
				}
			})
			.collect::<Vec<_>>();
		let cons = construct(&dst_path, v.style, &v.fields, &values);
		quote! { #pat => #cons, }
	});
	let copy_arms = variants.iter().map(|v| {
		let pat = pattern(&v.path_self, v.style, &v.fields);
		let values = v
			.fields
			.iter()
			.map(|f| {
				let b = &f.binding;
				let ty = &f.ty;
				if f.uses_lt {
					quote! { unsafe { <#ty as #krate::RootClone>::copy_unrooted(#b) } }
				} else {
					quote! { ::core::clone::Clone::clone(#b) }
				}
			})
			.collect::<Vec<_>>();
		let cons = construct(&v.path_self, v.style, &v.fields, &values);
		quote! { #pat => #cons, }
	});
	let copy_body = if variants.is_empty() {
		quote! { match *self {} }
	} else {
		quote! { match self { #(#copy_arms)* } }
	};

	let (unroot_body, visit_body, root_body) = if !has_mirror && !variants.is_empty() {
		(
			quote! { __rooted },
			quote! { let _ = __rooted; },
			quote! { match self { #(#root_arms)* } },
		)
	} else if variants.is_empty() {
		(
			quote! { match __rooted {} },
			quote! { match *__rooted {} },
			quote! { match *self {} },
		)
	} else {
		(
			quote! { match __rooted { #(#unroot_arms)* } },
			quote! { match __rooted { #(#visit_arms)* } },
			quote! { match self { #(#root_arms)* } },
		)
	};

	let rooted_assoc = if has_mirror {
		quote! { #rooted_name #m_ty }
	} else {
		quote! { Self }
	};

	let on_unroot = attrs
		.unsafe_on_unroot
		.as_ref()
		.map(|hook| quote! { #hook(&__rooted); });
	let rootable_impl = quote! {
		#[allow(clippy::trait_duplication_in_bounds)]
		unsafe impl #r_impl #krate::Rootable for #self_ty #r_where {
			type Rooted<#lt> = #rooted_assoc;
			#[inline]
			unsafe fn unroot(__rooted: Self::Rooted<'_>) -> Self {
				#on_unroot
				#unroot_body
			}
			#[inline]
			#[allow(unused_variables)]
			fn visit_locals(__rooted: &Self::Rooted<'_>, __f: &mut dyn FnMut(#krate::RawGc)) {
				#visit_body
			}
		}
	};

	let rootclone_impl = if attrs.no_root {
		quote! {}
	} else {
		quote! {
			#[allow(clippy::trait_duplication_in_bounds)]
			impl #rc_impl #krate::RootClone for #self_ty #rc_where {
				#[inline]
				#[allow(unused_variables)]
				fn root<#lt>(&self, __scope: &#krate::Scope<#lt>) -> Self::Rooted<#lt> {
					#root_body
				}
				#[inline]
				unsafe fn copy_unrooted(&self) -> Self {
					#copy_body
				}
			}
		}
	};

	let into_heap_impl = quote! {
		#[allow(clippy::trait_duplication_in_bounds)]
		impl #m_impl #krate::IntoHeap<#lt> for #rooted_ty #m_where {
			type Heap = #self_ty;
			#[inline]
			fn into_rooted(self) -> <Self::Heap as #krate::Rootable>::Rooted<#lt> {
				self
			}
		}
	};

	let drop_guard = if attrs.unsafe_drop || attrs.leaf {
		quote! {}
	} else {
		let (g_impl, _, g_where) = input.generics.split_for_impl();
		quote! {
			const _: () = {
				#[allow(dead_code)]
				trait __MustNotImplDrop {}
				#[allow(drop_bounds)]
				impl<__T: ::core::ops::Drop> __MustNotImplDrop for __T {}
				impl #g_impl __MustNotImplDrop for #self_ty #g_where {}
			};
		}
	};

	let send_drop_impl = if attrs.drop == DropDecl::Deferred {
		quote! {}
	} else {
		let mut g = input.generics.clone();
		let wc = g.make_where_clause();
		for f in all_fields().filter(|f| f.mode != FieldMode::Copy) {
			let ty = &f.ty;
			wc.predicates.push(parse_quote! { #ty: #krate::SendDrop });
		}
		if attrs.drop == DropDecl::Send && (attrs.leaf || attrs.unsafe_drop) {
			wc.predicates
				.push(parse_quote! { #self_ty: ::core::marker::Send });
		}
		let (s_impl, _, s_where) = g.split_for_impl();
		quote! {
			#[allow(clippy::trait_duplication_in_bounds)]
			unsafe impl #s_impl #krate::SendDrop for #self_ty #s_where {}
		}
	};

	let none_check =
		if attrs.drop == DropDecl::None && input.generics.type_params().next().is_none() {
			quote! {
				const _: () = ::core::assert!(
					!::core::mem::needs_drop::<#self_ty>(),
					"type has drop glue: declare #[gc(drop = deferred)] or #[gc(drop = send)]"
				);
			}
		} else {
			quote! {}
		};

	if attrs.trace_only {
		return Ok(quote! {
			#send_drop_impl
			#none_check
			#trace_impl
			#non_moving_impl
			#nogc_impl
			#drop_guard
		});
	}

	Ok(quote! {
		#mirror_def
		#send_drop_impl
		#none_check
		#trace_impl
		#non_moving_impl
		#nogc_impl
		#rootable_impl
		#rootclone_impl
		#into_heap_impl
		#drop_guard
	})
}
