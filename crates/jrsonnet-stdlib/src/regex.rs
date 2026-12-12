use std::{cell::RefCell, num::NonZeroUsize, rc::Rc};

use ::regex::Regex;
use jrsonnet_evaluator::{
	LocalObj, LocalObjBuilder,
	error::{ErrorKind::*, Result},
	rustc_hash::FxBuildHasher,
	typed::{IntoUntyped, Typed},
	val::StrValue,
};
use jrsonnet_gc::{IStr, Scope};
use jrsonnet_macros::builtin;
use lru::LruCache;

#[derive(Clone)]
pub struct RegexCacheInner {
	cache: RefCell<LruCache<IStr, Rc<Regex>, FxBuildHasher>>,
}
impl Default for RegexCacheInner {
	fn default() -> Self {
		Self {
			cache: RefCell::new(LruCache::with_hasher(
				NonZeroUsize::new(20).unwrap(),
				FxBuildHasher,
			)),
		}
	}
}
jrsonnet_gc::unsafe_leaf!(RegexCacheInner);
pub type RegexCache = Rc<RegexCacheInner>;
impl RegexCacheInner {
	fn parse(&self, pattern: IStr) -> Result<Rc<Regex>> {
		let mut cache = self.cache.borrow_mut();
		if let Some(found) = cache.get(&pattern) {
			return Ok(found.clone());
		}
		let regex = Regex::new(&pattern)
			.map_err(|e| RuntimeError(format!("regex parse failed: {e}").into()))?;
		let regex = Rc::new(regex);
		cache.push(pattern, regex.clone());
		Ok(regex)
	}
}

#[derive(Typed, IntoUntyped)]
pub struct RegexMatch<'s> {
	string: IStr,
	captures: Vec<IStr>,
	#[typed(rename = "namedCaptures")]
	named_captures: LocalObj<'s>,
}

fn regex_match_inner<'s>(
	s: &mut Scope<'s>,
	regex: &Regex,
	str: String,
) -> Result<Option<RegexMatch<'s>>> {
	let mut captures = Vec::with_capacity(regex.captures_len());
	let mut named_captures = LocalObjBuilder::with_capacity(regex.capture_names().len());

	let Some(captured) = regex.captures(&str) else {
		return Ok(None);
	};

	for ele in captured.iter().skip(1) {
		if let Some(ele) = ele {
			captures.push(ele.as_str().into());
		} else {
			captures.push(IStr::empty());
		}
	}
	for (i, name) in regex
		.capture_names()
		.skip(1)
		.enumerate()
		.filter_map(|(i, v)| Some((i, v?)))
	{
		let capture = captures[i].clone();
		named_captures.field(name).try_value(capture)?;
	}

	Ok(Some(RegexMatch {
		string: captured.get(0).expect("regex matched").as_str().into(),
		named_captures: named_captures.build(s),
		captures,
	}))
}

#[builtin(fields(
    #[gc(leaf)] cache: RegexCache,
))]
pub fn builtin_regex_partial_match<'s>(
	this: &builtin_regex_partial_match,
	s: &mut Scope<'s>,
	pattern: IStr,
	str: String,
) -> Result<Option<RegexMatch<'s>>> {
	let regex = this.cache.parse(pattern)?;
	regex_match_inner(s, &regex, str)
}

#[builtin(fields(
    #[gc(leaf)] cache: RegexCache,
))]
pub fn builtin_regex_full_match<'s>(
	this: &builtin_regex_full_match,
	s: &mut Scope<'s>,
	pattern: StrValue,
	str: String,
) -> Result<Option<RegexMatch<'s>>> {
	let pattern = format!("^{pattern}$").into();
	let regex = this.cache.parse(pattern)?;
	regex_match_inner(s, &regex, str)
}

#[builtin]
pub fn builtin_regex_quote_meta(pattern: String) -> String {
	regex::escape(&pattern)
}

#[builtin(fields(
    #[gc(leaf)] cache: RegexCache,
))]
pub fn builtin_regex_replace(
	this: &builtin_regex_replace,
	str: String,
	pattern: IStr,
	to: String,
) -> Result<String> {
	let regex = this.cache.parse(pattern)?;
	let replaced = regex.replace(&str, to);
	Ok(replaced.to_string())
}

#[builtin(fields(
    #[gc(leaf)] cache: RegexCache,
))]
pub fn builtin_regex_global_replace(
	this: &builtin_regex_global_replace,
	str: String,
	pattern: IStr,
	to: String,
) -> Result<String> {
	let regex = this.cache.parse(pattern)?;
	let replaced = regex.replace_all(&str, to);
	Ok(replaced.to_string())
}
