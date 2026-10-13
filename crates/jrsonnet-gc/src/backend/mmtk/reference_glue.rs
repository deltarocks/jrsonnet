use mmtk::{
	util::{ObjectReference, VMWorkerThread},
	vm::ReferenceGlue,
};

use super::JrsVm;

pub(crate) struct JrsReferenceGlue;

impl ReferenceGlue<JrsVm> for JrsReferenceGlue {
	type FinalizableType = ObjectReference;

	fn clear_referent(_new_reference: ObjectReference) {}

	fn get_referent(_object: ObjectReference) -> Option<ObjectReference> {
		None
	}

	fn set_referent(_reff: ObjectReference, _referent: ObjectReference) {}

	fn enqueue_references(_references: &[ObjectReference], _tls: VMWorkerThread) {}
}
