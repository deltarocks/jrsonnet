use std::cmp::Ordering;

use jrsonnet_evaluator::{LocalVal, Result, Thunk, function::builtin, val::LocalArr};
use jrsonnet_gc::{Scope, scope};

use crate::keyf::KeyF;

#[builtin]
#[allow(non_snake_case)]
pub fn builtin_set_member<'s>(
	s: &mut Scope<'s>,
	x: Thunk<'s>,
	arr: LocalArr<'s>,
	#[default] keyF: KeyF<'s>,
) -> Result<bool> {
	let mut low = 0;
	let mut high = arr.len32();

	let x = keyF.eval(s, x)?;

	while low < high {
		let middle = u32::midpoint(high, low);
		scope!(let c, s);
		let item = arr.get_lazy32(c, middle).expect("in bounds");
		let comp = keyF.eval(c, item)?;
		match LocalVal::try_cmp(c, &comp, &x)? {
			Ordering::Less => low = middle + 1,
			Ordering::Equal => return Ok(true),
			Ordering::Greater => high = middle,
		}
	}
	Ok(false)
}

fn keyed<'s>(
	s: &mut Scope<'s>,
	keyf: &KeyF<'s>,
	arr: LocalArr<'s>,
	i: u32,
) -> Result<Option<(Thunk<'s>, LocalVal<'s>)>> {
	let Some(value) = arr.get_lazy32(s, i) else {
		return Ok(None);
	};
	let key = keyf.eval(s, value.clone())?;
	Ok(Some((value, key)))
}

#[builtin]
#[allow(non_snake_case)]
pub fn builtin_set_inter<'s>(
	s: &mut Scope<'s>,
	a: LocalArr<'s>,
	b: LocalArr<'s>,
	#[default] keyF: KeyF<'s>,
) -> Result<Vec<Thunk<'s>>> {
	let mut ai = 0;
	let mut bi = 0;
	let mut ac = keyed(s, &keyF, a, ai)?;
	let mut bc = keyed(s, &keyF, b, bi)?;

	let mut out = Vec::new();
	while let (Some((av, ak)), Some((_, bk))) = (&ac, &bc) {
		match LocalVal::try_cmp(s, ak, bk)? {
			Ordering::Less => {
				ai += 1;
				ac = keyed(s, &keyF, a, ai)?;
			}
			Ordering::Greater => {
				bi += 1;
				bc = keyed(s, &keyF, b, bi)?;
			}
			Ordering::Equal => {
				out.push(av.clone());
				ai += 1;
				ac = keyed(s, &keyF, a, ai)?;
				bi += 1;
				bc = keyed(s, &keyF, b, bi)?;
			}
		}
	}
	Ok(out)
}

#[builtin]
#[allow(non_snake_case)]
pub fn builtin_set_diff<'s>(
	s: &mut Scope<'s>,
	a: LocalArr<'s>,
	b: LocalArr<'s>,
	#[default] keyF: KeyF<'s>,
) -> Result<Vec<Thunk<'s>>> {
	let mut ai = 0;
	let mut bi = 0;
	let mut ac = keyed(s, &keyF, a, ai)?;
	let mut bc = keyed(s, &keyF, b, bi)?;

	let mut out = Vec::new();
	while let (Some((av, ak)), Some((_, bk))) = (&ac, &bc) {
		match LocalVal::try_cmp(s, ak, bk)? {
			Ordering::Less => {
				// In a, but not in b
				out.push(av.clone());
				ai += 1;
				ac = keyed(s, &keyF, a, ai)?;
			}
			Ordering::Greater => {
				bi += 1;
				bc = keyed(s, &keyF, b, bi)?;
			}
			Ordering::Equal => {
				ai += 1;
				ac = keyed(s, &keyF, a, ai)?;
				bi += 1;
				bc = keyed(s, &keyF, b, bi)?;
			}
		}
	}
	while let Some((av, _)) = &ac {
		// In a, but not in b
		out.push(av.clone());
		ai += 1;
		ac = keyed(s, &keyF, a, ai)?;
	}
	Ok(out)
}

#[builtin]
#[allow(non_snake_case)]
pub fn builtin_set_union<'s>(
	s: &mut Scope<'s>,
	a: LocalArr<'s>,
	b: LocalArr<'s>,
	#[default] keyF: KeyF<'s>,
) -> Result<Vec<Thunk<'s>>> {
	let mut ai = 0;
	let mut bi = 0;
	let mut ac = keyed(s, &keyF, a, ai)?;
	let mut bc = keyed(s, &keyF, b, bi)?;

	let mut out = Vec::new();
	while let (Some((av, ak)), Some((bv, bk))) = (&ac, &bc) {
		match LocalVal::try_cmp(s, ak, bk)? {
			Ordering::Less => {
				out.push(av.clone());
				ai += 1;
				ac = keyed(s, &keyF, a, ai)?;
			}
			Ordering::Greater => {
				out.push(bv.clone());
				bi += 1;
				bc = keyed(s, &keyF, b, bi)?;
			}
			Ordering::Equal => {
				// NOTE: order matters, values in `a` win
				out.push(av.clone());
				ai += 1;
				ac = keyed(s, &keyF, a, ai)?;
				bi += 1;
				bc = keyed(s, &keyF, b, bi)?;
			}
		}
	}
	// a.len() > b.len()
	while let Some((av, _)) = &ac {
		out.push(av.clone());
		ai += 1;
		ac = keyed(s, &keyF, a, ai)?;
	}
	// b.len() > a.len()
	while let Some((bv, _)) = &bc {
		out.push(bv.clone());
		bi += 1;
		bc = keyed(s, &keyF, b, bi)?;
	}
	Ok(out)
}
