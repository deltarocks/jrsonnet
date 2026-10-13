use mmtk::{
	util::{
		Address, ObjectReference,
		copy::{CopySemantics, GCWorkerCopyContext},
	},
	vm::{
		ObjectModel, VMGlobalLogBitSpec, VMLocalForwardingBitsSpec, VMLocalForwardingPointerSpec,
		VMLocalLOSMarkNurserySpec, VMLocalMarkBitSpec, VMLocalPinningBitSpec,
	},
};

use super::{JrsVm, OBJECT_ALIGNMENT, raw_of};

pub(crate) struct JrsObjectModel;

impl ObjectModel<JrsVm> for JrsObjectModel {
	const GLOBAL_LOG_BIT_SPEC: VMGlobalLogBitSpec = VMGlobalLogBitSpec::side_first();
	const LOCAL_FORWARDING_POINTER_SPEC: VMLocalForwardingPointerSpec =
		VMLocalForwardingPointerSpec::in_header(0);
	const LOCAL_FORWARDING_BITS_SPEC: VMLocalForwardingBitsSpec =
		VMLocalForwardingBitsSpec::side_first();
	const LOCAL_MARK_BIT_SPEC: VMLocalMarkBitSpec =
		VMLocalMarkBitSpec::side_after(Self::LOCAL_FORWARDING_BITS_SPEC.as_spec());
	const LOCAL_LOS_MARK_NURSERY_SPEC: VMLocalLOSMarkNurserySpec =
		VMLocalLOSMarkNurserySpec::side_after(Self::LOCAL_MARK_BIT_SPEC.as_spec());
	const LOCAL_PINNING_BIT_SPEC: VMLocalPinningBitSpec =
		VMLocalPinningBitSpec::side_after(Self::LOCAL_LOS_MARK_NURSERY_SPEC.as_spec());

	const UNIFIED_OBJECT_REFERENCE_ADDRESS: bool = true;
	const OBJECT_REF_OFFSET_LOWER_BOUND: isize = 0;

	fn copy(
		from: ObjectReference,
		semantics: CopySemantics,
		copy_context: &mut GCWorkerCopyContext<JrsVm>,
	) -> ObjectReference {
		let layout = raw_of(from).layout();
		let bytes = layout.size();
		let align = layout.align().max(OBJECT_ALIGNMENT);
		let dst = copy_context.alloc_copy(from, bytes, align, 0, semantics);
		unsafe {
			std::ptr::copy_nonoverlapping(
				from.to_raw_address().to_ptr::<u8>(),
				dst.to_mut_ptr::<u8>(),
				bytes,
			);
		}
		let to = unsafe { ObjectReference::from_raw_address_unchecked(dst) };
		copy_context.post_copy(to, bytes, semantics);
		to
	}

	fn copy_to(_from: ObjectReference, _to: ObjectReference, _region: Address) -> Address {
		unreachable!("only used by mark-compact plans")
	}

	fn get_reference_when_copied_to(_from: ObjectReference, _to: Address) -> ObjectReference {
		unreachable!("only used by mark-compact plans")
	}

	fn get_current_size(object: ObjectReference) -> usize {
		raw_of(object).layout().size()
	}

	fn get_size_when_copied(object: ObjectReference) -> usize {
		Self::get_current_size(object)
	}

	fn get_align_when_copied(object: ObjectReference) -> usize {
		raw_of(object).layout().align()
	}

	fn get_align_offset_when_copied(_object: ObjectReference) -> usize {
		0
	}

	fn get_type_descriptor(_reference: ObjectReference) -> &'static [i8] {
		&[]
	}

	fn ref_to_object_start(object: ObjectReference) -> Address {
		object.to_raw_address()
	}

	fn ref_to_header(object: ObjectReference) -> Address {
		object.to_raw_address()
	}

	fn dump_object(object: ObjectReference) {
		let name = (raw_of(object).header().vtable().name)();
		eprintln!("{object}: {name}");
	}
}
