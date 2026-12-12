//! Helper macros to support `jrsonnet-evaluator` usage.
#![deny(missing_docs)]

use std::string::String;

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{
	Attribute, DeriveInput, Error, Expr, FnArg, GenericArgument, GenericParam, Ident, ItemFn,
	Lifetime, LitStr, Meta, Pat, Path, PathArguments, Result, ReturnType, Token, Type,
	parenthesized,
	parse::{Parse, ParseStream},
	parse_macro_input,
	punctuated::Punctuated,
	spanned::Spanned,
	token::Comma,
};

use self::typed::{derive_from_untyped_inner, derive_into_untyped_inner, derive_typed_inner};

mod names;
mod typed;

fn try_parse_attr_noargs<I>(attrs: &[Attribute], ident: I) -> Result<bool>
where
	Ident: PartialEq<I>,
{
	let attrs = attrs
		.iter()
		.filter(|a| a.path().is_ident(&ident))
		.collect::<Vec<_>>();
	if attrs.len() > 1 {
		return Err(Error::new(
			attrs[1].span(),
			"this attribute may be specified only once",
		));
	} else if attrs.is_empty() {
		return Ok(false);
	}
	let attr = attrs[0];

	match attr.meta {
		Meta::Path(_) => Ok(true),
		_ => Ok(false),
	}
}
fn parse_attr<A: Parse, I>(attrs: &[Attribute], ident: I) -> Result<Option<A>>
where
	Ident: PartialEq<I>,
{
	let attrs = attrs
		.iter()
		.filter(|a| a.path().is_ident(&ident))
		.collect::<Vec<_>>();
	if attrs.len() > 1 {
		return Err(Error::new(
			attrs[1].span(),
			"this attribute may be specified only once",
		));
	} else if attrs.is_empty() {
		return Ok(None);
	}
	let attr = attrs[0];
	let attr = attr.parse_args::<A>()?;

	Ok(Some(attr))
}
fn remove_attr<I>(attrs: &mut Vec<Attribute>, ident: I)
where
	Ident: PartialEq<I>,
{
	attrs.retain(|a| !a.path().is_ident(&ident));
}

fn path_is(path: &Path, needed: &str) -> bool {
	path.leading_colon.is_none()
		&& !path.segments.is_empty()
		&& path.segments.iter().last().unwrap().ident == needed
}

fn type_is_path<'ty>(ty: &'ty Type, needed: &str) -> Option<&'ty PathArguments> {
	match ty {
		Type::Path(path) if path.qself.is_none() && path_is(&path.path, needed) => {
			let args = &path.path.segments.iter().last().unwrap().arguments;
			Some(args)
		}
		_ => None,
	}
}

fn extract_type_from_option(ty: &Type) -> Result<Option<&Type>> {
	let Some(args) = type_is_path(ty, "Option") else {
		return Ok(None);
	};
	// It should have only on angle-bracketed param ("<String>"):
	let PathArguments::AngleBracketed(params) = args else {
		return Err(Error::new(args.span(), "missing option generic"));
	};
	let generic_arg = params.args.iter().next().unwrap();
	// This argument must be a type:
	let GenericArgument::Type(ty) = generic_arg else {
		return Err(Error::new(
			generic_arg.span(),
			"option generic should be a type",
		));
	};
	Ok(Some(ty))
}

struct Field {
	attrs: Vec<Attribute>,
	name: Ident,
	_colon: Token![:],
	ty: Type,
}
impl Parse for Field {
	fn parse(input: ParseStream) -> syn::Result<Self> {
		Ok(Self {
			attrs: input.call(Attribute::parse_outer)?,
			name: input.parse()?,
			_colon: input.parse()?,
			ty: input.parse()?,
		})
	}
}

mod kw {
	syn::custom_keyword!(fields);
	syn::custom_keyword!(rename);
	syn::custom_keyword!(alias);
	syn::custom_keyword!(flatten);
	syn::custom_keyword!(add);
	syn::custom_keyword!(hide);
	syn::custom_keyword!(method);
	syn::custom_keyword!(ok);
}

struct BuiltinAttrs {
	fields: Vec<Field>,
}
impl Parse for BuiltinAttrs {
	fn parse(input: ParseStream) -> syn::Result<Self> {
		if input.is_empty() {
			return Ok(Self { fields: Vec::new() });
		}
		input.parse::<kw::fields>()?;
		let fields;
		parenthesized!(fields in input);
		let p = Punctuated::<Field, Comma>::parse_terminated(&fields)?;
		Ok(Self {
			fields: p.into_iter().collect(),
		})
	}
}

enum Optionality {
	Required,
	Optional,
	Default(Expr),
	TypeDefault,
}

#[allow(
	clippy::large_enum_variant,
	reason = "this macro is not that hot for it to matter"
)]
enum ArgInfo {
	Normal {
		ty: Box<Type>,
		optionality: Optionality,
		name: Option<String>,
		cfg_attrs: Vec<Attribute>,
	},
	Lazy {
		is_option: bool,
		name: Option<String>,
	},
	Context,
	Location,
	This,
	Scope,
}

impl ArgInfo {
	fn parse(name: &str, arg: &mut FnArg) -> Result<Self> {
		let FnArg::Typed(arg) = arg else {
			unreachable!()
		};
		let ident = match &arg.pat as &Pat {
			Pat::Ident(i) => Some(i.ident.clone()),
			_ => None,
		};
		let ty = &arg.ty;
		if let Type::Reference(r) = ty as &Type
			&& type_is_path(&r.elem, "Scope").is_some()
		{
			return Ok(Self::Scope);
		}
		if type_is_path(ty, "Context").is_some() {
			return Ok(Self::Context);
		} else if type_is_path(ty, "CallLocation").is_some() {
			return Ok(Self::Location);
		} else if type_is_path(ty, "Thunk").is_some() {
			return Ok(Self::Lazy {
				is_option: false,
				name: ident.map(|v| v.to_string()),
			});
		}

		match ty as &Type {
			Type::Reference(r) if type_is_path(&r.elem, name).is_some() => return Ok(Self::This),
			_ => {}
		}

		let (optionality, ty) = if try_parse_attr_noargs(&arg.attrs, "default")? {
			remove_attr(&mut arg.attrs, "default");
			(Optionality::TypeDefault, ty.clone())
		} else if let Some(default) = parse_attr::<_, _>(&arg.attrs, "default")? {
			remove_attr(&mut arg.attrs, "default");
			(Optionality::Default(default), ty.clone())
		} else if let Some(ty) = extract_type_from_option(ty)? {
			if type_is_path(ty, "Thunk").is_some() {
				return Ok(Self::Lazy {
					is_option: true,
					name: ident.map(|v| v.to_string()),
				});
			}

			(Optionality::Optional, Box::new(ty.clone()))
		} else {
			(Optionality::Required, ty.clone())
		};

		let cfg_attrs = arg
			.attrs
			.iter()
			.filter(|a| a.path().is_ident("cfg"))
			.cloned()
			.collect();

		Ok(Self::Normal {
			ty,
			optionality,
			name: ident.map(|v| v.to_string()),
			cfg_attrs,
		})
	}
}

/// Create a `Builtin` implementation with the corresponding struct with the same name for the function definition.
///
/// Builtin functions might be used like closures by defining fields.
///
/// ```jsonnet
/// #[builtin(fields(
///   a: u32
/// ))]
/// fn curried_add(this: &curried_add, b: u32) -> u32 {
///   this.a + b
/// }
///
/// #[builtin]
/// fn curry_add(a: u32) -> LocalFunc {
///   LocalFunc::builtin(curried_add { a })
/// }
/// ```
#[proc_macro_attribute]
pub fn builtin(
	attr: proc_macro::TokenStream,
	item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
	let attr = parse_macro_input!(attr as BuiltinAttrs);
	let item_fn = parse_macro_input!(item as ItemFn);

	match builtin_inner(attr, item_fn) {
		Ok(v) => v.into(),
		Err(e) => e.into_compile_error().into(),
	}
}

#[allow(clippy::too_many_lines)]
fn builtin_inner(attr: BuiltinAttrs, mut fun: ItemFn) -> syn::Result<TokenStream> {
	let ReturnType::Type(_, result) = &fun.sig.output else {
		return Err(Error::new(
			fun.sig.span(),
			"builtin should return something",
		));
	};

	let name = fun.sig.ident.to_string();
	let args = fun
		.sig
		.inputs
		.iter_mut()
		.map(|arg| ArgInfo::parse(&name, arg))
		.collect::<Result<Vec<_>>>()?;

	let params_desc = args.iter().filter_map(|a| match a {
		ArgInfo::Normal {
			optionality,
			name,
			cfg_attrs,
			..
		} => {
			let name = name
				.as_ref()
				.map_or_else(|| quote! {unnamed}, |n| quote! {named(#n)});
			let default = match optionality {
				Optionality::Required => quote!(ParamDefault::None),
				Optionality::Optional | Optionality::TypeDefault => quote!(ParamDefault::Exists),
				Optionality::Default(e) => quote!(ParamDefault::Literal(stringify!(#e))),
			};
			Some(quote! {
				#(#cfg_attrs)*
				[#name => #default],
			})
		}
		ArgInfo::Lazy { is_option, name } => {
			let name = name
				.as_ref()
				.map_or_else(|| quote! {unnamed}, |n| quote! {named(#n)});
			Some(quote! {
				[#name => ParamDefault::exists(#is_option)],
			})
		}
		ArgInfo::Context | ArgInfo::Location | ArgInfo::This | ArgInfo::Scope => None,
	});

	let lt: Lifetime = fun
		.sig
		.generics
		.params
		.iter()
		.find_map(|p| match p {
			GenericParam::Lifetime(l) => Some(l.lifetime.clone()),
			_ => None,
		})
		.unwrap_or_else(|| Lifetime::new("'s", proc_macro2::Span::call_site()));

	let mut id = 0usize;
	let mut bindings = Vec::new();
	let mut pass = Vec::new();
	for (i, a) in args.iter().enumerate() {
		let local = format_ident!("__arg{i}");
		match a {
			ArgInfo::Normal {
				ty,
				optionality,
				name,
				cfg_attrs,
			} => {
				let cid = id;
				id += 1;
				let name = name.as_ref().map_or("<unnamed>", String::as_str);
				let eval = quote! {jrsonnet_evaluator::in_description_frame(
					|| format!("argument <{}> evaluation", #name),
					|| <#ty as FromUntyped<#lt>>::from_lazy_untyped(s, value.clone()),
				)?};
				let value = match optionality {
					Optionality::Required => quote! {{
						let value = parsed[#cid].as_ref().expect("args shape is checked");
						#eval
					}},
					Optionality::Optional => quote! {if let Some(value) = &parsed[#cid] {
						Some(#eval)
					} else {
						None
					}},
					Optionality::Default(expr) => quote! {if let Some(value) = &parsed[#cid] {
						#eval
					} else {
						let v: #ty = #expr;
						v
					}},
					Optionality::TypeDefault => quote! {if let Some(value) = &parsed[#cid] {
						#eval
					} else {
						let v: #ty = Default::default();
						v
					}},
				};
				bindings.push(quote! {
					#(#cfg_attrs)*
					let #local = #value;
				});
				pass.push(quote! {
					#(#cfg_attrs)*
					#local,
				});
			}
			ArgInfo::Lazy { is_option, .. } => {
				let cid = id;
				id += 1;
				let value = if *is_option {
					quote! { parsed[#cid].clone() }
				} else {
					quote! { parsed[#cid].as_ref().expect("args shape is correct").clone() }
				};
				bindings.push(quote! { let #local = #value; });
				pass.push(quote! { #local, });
			}
			ArgInfo::Context => pass.push(quote! {ctx.clone(),}),
			ArgInfo::Location => pass.push(quote! {location,}),
			ArgInfo::This => pass.push(quote! {self,}),
			ArgInfo::Scope => pass.push(quote! {s,}),
		}
	}

	let fields = attr.fields.iter().map(|field| {
		let attrs = &field.attrs;
		let name = &field.name;
		let ty = &field.ty;
		quote! {
			#(#attrs)*
			pub #name: #ty,
		}
	});

	let name = &fun.sig.ident;
	let vis = &fun.vis;
	let (derives, gc_attr, static_impl) = if attr.fields.is_empty() {
		(
			quote! {Clone, Copy, Default, ::jrsonnet_gc::Trace},
			quote! {#[gc()]},
			quote! {
				impl ::jrsonnet_evaluator::function::builtin::StaticBuiltin for #name {
					const INSTANCE: &'static &'static dyn ::jrsonnet_evaluator::function::builtin::Builtin =
						&(&#name {} as &dyn ::jrsonnet_evaluator::function::builtin::Builtin);
				}
			},
		)
	} else {
		(
			quote! {::jrsonnet_gc::Trace},
			quote! {#[gc(drop = deferred)]},
			quote! {},
		)
	};

	Ok(quote! {
		#fun

		#[doc(hidden)]
		#[allow(non_camel_case_types)]
		#[derive(#derives)]
		#gc_attr
		#vis struct #name {
			#(#fields)*
		}
		#static_impl
		const _: () = {
			use ::jrsonnet_evaluator::{
				LocalVal,
				function::{builtin::Builtin, FunctionSignature, ParamParse, ParamName, ParamDefault, CallLocation},
				Result, Context, typed::{Typed, FromUntyped, IntoUntypedResult},
				params, Thunk,
			};
			use ::jrsonnet_gc::Scope;
			params!(
				#(#params_desc)*
			);

			impl Builtin for #name
			where
				Self: 'static
			{
				fn name(&self) -> &str {
					stringify!(#name)
				}
				fn params(&self) -> FunctionSignature {
					PARAMS.with(|p| p.clone())
				}
				#[allow(unused_variables)]
				fn call<#lt>(
					&self,
					s: &mut Scope<#lt>,
					location: CallLocation<'_>,
					parsed: &[Option<Thunk<#lt>>],
				) -> Result<LocalVal<#lt>> {
					#(#bindings)*
					let result: #result = #name(#(#pass)*);
					<_ as IntoUntypedResult>::into_untyped_result(result, s)
				}
				fn as_any(&self) -> &dyn ::std::any::Any {
					self
				}
			}
		};
	})
}

/// Derive for `Typed` macro, describes the object structure in jrsonnet type system.
#[proc_macro_derive(Typed, attributes(typed))]
pub fn derive_typed(item: proc_macro::TokenStream) -> proc_macro::TokenStream {
	let input = parse_macro_input!(item as DeriveInput);

	match derive_typed_inner(input) {
		Ok(v) => v.into(),
		Err(e) => e.to_compile_error().into(),
	}
}
/// Implement `IntoUntyped` for a struct, all the field values will be copied and converted using `IntoUntyped`.
#[proc_macro_derive(IntoUntyped, attributes(typed))]
pub fn derive_into_untyped(item: proc_macro::TokenStream) -> proc_macro::TokenStream {
	let input = parse_macro_input!(item as DeriveInput);

	match derive_into_untyped_inner(input) {
		Ok(v) => v.into(),
		Err(e) => e.to_compile_error().into(),
	}
}
/// Implement `FromUntyped` for a struct, all the field values will be populated from jsonnet values using `FromUntyped`.
#[proc_macro_derive(FromUntyped, attributes(typed))]
pub fn derive_from_untyped(item: proc_macro::TokenStream) -> proc_macro::TokenStream {
	let input = parse_macro_input!(item as DeriveInput);

	match derive_from_untyped_inner(input) {
		Ok(v) => v.into(),
		Err(e) => e.to_compile_error().into(),
	}
}

struct FormatInput {
	formatting: LitStr,
	arguments: Vec<Expr>,
}
impl Parse for FormatInput {
	fn parse(input: ParseStream) -> Result<Self> {
		let formatting = input.parse()?;
		let mut arguments = Vec::new();

		while input.peek(Token![,]) {
			input.parse::<Token![,]>()?;
			if input.is_empty() {
				// Trailing comma
				break;
			}
			let expr = input.parse()?;
			arguments.push(expr);
		}

		if !input.is_empty() {
			return Err(syn::Error::new(input.span(), "unexpected trailing input"));
		}

		Ok(Self {
			formatting,
			arguments,
		})
	}
}
fn is_format_str(i: &str) -> bool {
	let mut is_plain = true;
	// -1 = {
	// +1 = }
	let mut is_bracket = 0i8;
	for ele in i.chars() {
		match ele {
			'{' if is_bracket == -1 => {
				is_bracket = 0;
			}
			'}' if is_bracket == -1 => {
				is_plain = false;
				break;
			}
			'}' if is_bracket == 1 => {
				is_bracket = 0;
			}
			'{' if is_bracket == 1 => {
				is_plain = false;
				break;
			}
			'{' => {
				is_bracket = -1;
			}
			'}' => {
				is_bracket = 1;
			}
			_ if is_bracket != 0 => {
				is_plain = false;
				break;
			}
			_ => {}
		}
	}
	!is_plain || is_bracket != 0
}
impl FormatInput {
	fn expand(self) -> TokenStream {
		let format = self.formatting;
		if is_format_str(&format.value()) {
			let args = self.arguments;
			quote! {
				::core::convert::From::from(format!(#format #(, #args)*))
			}
		} else {
			if let Some(first) = self.arguments.first() {
				return syn::Error::new(
					first.span(),
					"string has no formatting codes, it should not have the arguments",
				)
				.into_compile_error();
			}
			quote! {
				::core::convert::From::from(#format)
			}
		}
	}
}

/// `IStr` formatting helper
///
/// Using `format!("literal with no codes").into()` is slower than just `"literal with no codes".into()`
/// This macro looks for formatting codes in the input string, and uses
/// `format!()` only when necessary.
#[proc_macro]
pub fn format_istr(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
	let input = parse_macro_input!(input as FormatInput);
	input.expand().into()
}

struct ThunkInput {
	scope: Expr,
	closure: syn::ExprClosure,
}

impl Parse for ThunkInput {
	fn parse(input: ParseStream) -> Result<Self> {
		let scope = input.parse()?;
		input.parse::<Token![,]>()?;
		let closure = input.parse()?;
		Ok(Self { scope, closure })
	}
}

/// Create `Thunk` value using closure syntax.
///
/// ```ignore
/// Thunk!(s, move |s| evaluate(s, ctx, expr))
/// ```
#[proc_macro]
#[allow(non_snake_case)]
pub fn Thunk(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
	let ThunkInput { scope, closure } = parse_macro_input!(input as ThunkInput);
	if closure.capture.is_none() {
		return Error::new(
			closure.span(),
			"Thunk! needs to be called with move closure",
		)
		.to_compile_error()
		.into();
	}
	if closure.inputs.len() != 1 {
		return Error::new(
			closure.inputs.span(),
			"Thunk! closure takes the scope as its only argument",
		)
		.to_compile_error()
		.into();
	}
	let (env, mut closure, _) = syn_dissect_closure::split_env(closure);
	closure.capture = None;
	let mut inputs = closure.inputs.into_iter().collect::<Vec<_>>();
	inputs.rotate_left(1);
	closure.inputs = inputs.into_iter().collect();
	quote! {
		::jrsonnet_evaluator::Thunk::memoized(#scope, #env, #closure)
	}
	.into()
}
