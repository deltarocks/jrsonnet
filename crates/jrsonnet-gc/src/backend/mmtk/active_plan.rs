use std::sync::atomic::Ordering;

use mmtk::{
	Mutator,
	util::{VMMutatorThread, VMThread},
	vm::ActivePlan,
};

use super::{JrsVm, MUTATOR};

pub(crate) struct JrsActivePlan;

impl ActivePlan<JrsVm> for JrsActivePlan {
	fn is_mutator(tls: VMThread) -> bool {
		let mutator = MUTATOR.load(Ordering::Acquire);
		!mutator.is_null()
			&& unsafe { (*mutator).mutator_tls.0.0.to_address() } == tls.0.to_address()
	}

	fn mutator(_tls: VMMutatorThread) -> &'static mut Mutator<JrsVm> {
		let mutator = MUTATOR.load(Ordering::Acquire);
		assert!(!mutator.is_null(), "no mutator is bound");
		unsafe { &mut *mutator }
	}

	fn mutators<'a>() -> Box<dyn Iterator<Item = &'a mut Mutator<JrsVm>> + 'a> {
		let mutator = MUTATOR.load(Ordering::Acquire);
		Box::new(
			(!mutator.is_null())
				.then(|| unsafe { &mut *mutator })
				.into_iter(),
		)
	}

	fn number_of_mutators() -> usize {
		usize::from(!MUTATOR.load(Ordering::Acquire).is_null())
	}
}
