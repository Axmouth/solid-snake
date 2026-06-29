use log::debug;
use paste::paste;

use crate::define_instruction;
use crate::executor::ext::VmExecutionError;
use crate::executor::interpreted::implimentation::{
    RegisterFileExt, VmHeapExt, VmInterpretedExecutor, VmMemorySectionExt,
};
use crate::executor::interpreted::opcode_decoder::{PtrRegisterType, RegisterType};

macro_rules! impl_store_indirect_with_offset {
    ($opcode:ident, $ty:ty) => {
        paste! {
            $crate::define_instruction!(
                $opcode,
                concat!(
                    "Stores a ", stringify!($ty),
                    " value from `reg_value` into the heap section at the index in `reg_ptr`, at the byte offset given in `reg_offset`."
                ),
                [
                    (reg_ptr: PtrRegisterType, "Register containing the target section index"),
                    (reg_value: RegisterType, "Register containing the value to store"),
                    (reg_offset: RegisterType, "Register containing the byte offset within the section")
                ],
                [Memory],
                [<$opcode handler>]
            );

            #[inline(always)]
            #[allow(non_snake_case)]
            fn [<$opcode handler>](
                executor: &mut VmInterpretedExecutor,
                args: [<$opcode Args>],
            ) -> Result<(), VmExecutionError> {
                let (reg_ptr, reg_value, reg_offset) = args;

                let section_idx: u64 = executor.registers().get_value(reg_ptr)?;
                let offset: u64 = executor.registers().get_value(reg_offset)?;
                let value: $ty = executor.registers().get_value(reg_value)?;

                let bytes = &value.to_be_bytes();

                debug!("Store: {} R{} ({}) to address R{} ({}) with offset R{} {}", stringify!($ty), reg_value, value, reg_ptr, section_idx, reg_offset, offset);

                let section = executor.heap_mut().section_mut(section_idx as usize)?;
                let target = section.bytes_n_with_offset_mut(bytes.len(), offset as usize)?;

                target.copy_from_slice(bytes);

                Ok(())
            }
        }
    };
}

impl_store_indirect_with_offset!(StoreIndirectWithOffsetU8, u8);
impl_store_indirect_with_offset!(StoreIndirectWithOffsetU16, u16);
impl_store_indirect_with_offset!(StoreIndirectWithOffsetU32, u32);
impl_store_indirect_with_offset!(StoreIndirectWithOffsetU64, u64);
impl_store_indirect_with_offset!(StoreIndirectWithOffsetI8, i8);
impl_store_indirect_with_offset!(StoreIndirectWithOffsetI16, i16);
impl_store_indirect_with_offset!(StoreIndirectWithOffsetI32, i32);
impl_store_indirect_with_offset!(StoreIndirectWithOffsetI64, i64);
impl_store_indirect_with_offset!(StoreIndirectWithOffsetF32, f32);
impl_store_indirect_with_offset!(StoreIndirectWithOffsetF64, f64);

macro_rules! impl_store_from_imm_with_offset {
    ($opcode:ident, $ty:ty) => {
        paste! {
            $crate::define_instruction!(
                $opcode,
                concat!(
                    "Stores a ", stringify!($ty),
                    " value from `reg_value` into the heap section at immediate index `section_idx`, with byte offset from `reg_offset`."
                ),
                [
                    (section_idx: u64, "Immediate index of the heap section"),
                    (reg_value: RegisterType, "Register containing the value to store"),
                    (reg_offset: RegisterType, "Register containing the byte offset within the section")
                ],
                [Memory],
                [<$opcode handler>]
            );

            #[inline(always)]
            #[allow(non_snake_case)]
            fn [<$opcode handler>](
                executor: &mut VmInterpretedExecutor,
                args: [<$opcode Args>],
            ) -> Result<(), VmExecutionError> {
                let (section_idx, reg_value, reg_offset) = args;

                let offset: u64 = executor.registers().get_value(reg_offset)?;
                let value: $ty = executor.registers().get_value(reg_value)?;

                debug!("Store: Directly {} R{} ({}) to address {} with offset R{} {}", stringify!($ty), reg_value, value, section_idx, reg_offset, offset);

                let bytes = &value.to_be_bytes();

                let section = executor.heap_mut().section_mut(section_idx as usize)?;
                let target = section.bytes_n_with_offset_mut(bytes.len(), offset as usize)?;

                target.copy_from_slice(bytes);

                Ok(())
            }
        }
    };
}

impl_store_from_imm_with_offset!(StoreFromImmediateWithOffsetU8, u8);
impl_store_from_imm_with_offset!(StoreFromImmediateWithOffsetU16, u16);
impl_store_from_imm_with_offset!(StoreFromImmediateWithOffsetU32, u32);
impl_store_from_imm_with_offset!(StoreFromImmediateWithOffsetU64, u64);
impl_store_from_imm_with_offset!(StoreFromImmediateWithOffsetI8, i8);
impl_store_from_imm_with_offset!(StoreFromImmediateWithOffsetI16, i16);
impl_store_from_imm_with_offset!(StoreFromImmediateWithOffsetI32, i32);
impl_store_from_imm_with_offset!(StoreFromImmediateWithOffsetI64, i64);
impl_store_from_imm_with_offset!(StoreFromImmediateWithOffsetF32, f32);
impl_store_from_imm_with_offset!(StoreFromImmediateWithOffsetF64, f64);

// todo more instrs, tests

define_instruction!(
    StoreConstantArray,
    "Copies a constant string (identified by `const_id`) into a newly allocated, reference-counted heap section, storing the section index in `reg_ptr`. The section carries the shared object header followed by the content: [descriptor id u64][refcount u64][byte length u64][bytes], so it is managed by IncRef/DecRef like any other heap object. The refcount starts at 1.",
    [
        (reg_ptr: PtrRegisterType, "Register to store the resulting section index"),
        (const_id: u64, "Identifier of the constant string to store")
    ],
    [Memory, Allocation],
    store_constant_array_handler
);

#[inline(always)]
fn store_constant_array_handler(
    executor: &mut VmInterpretedExecutor,
    args: StoreConstantArrayArgs,
) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        DESCRIPTOR_OFFSET, REFCOUNT_OFFSET, STRING_BYTES_OFFSET, STRING_DESCRIPTOR_ID,
        STRING_LENGTH_OFFSET,
    };

    let (reg_ptr, const_id) = args;

    let constant_bytes = executor
        .get_constant(const_id as usize)
        .ok_or(VmExecutionError::NullPointerException)?
        .to_vec();
    let constant_bytes_len = constant_bytes.len();
    let alloc_size: usize = STRING_BYTES_OFFSET + constant_bytes.len();
    let section_idx = executor.heap_mut().alloc(alloc_size)?;

    debug!(
        "StoreConstantArray: Store Constant {const_id} to R{reg_ptr} ({section_idx}), of size {constant_bytes_len} bytes, section index {section_idx}"
    );

    let section = executor.heap_mut().section_mut(section_idx)?;

    // Object header: reserved string descriptor id, then an initial reference count of 1.
    section
        .bytes_n_with_offset_mut(size_of::<u64>(), DESCRIPTOR_OFFSET)?
        .copy_from_slice(&STRING_DESCRIPTOR_ID.to_be_bytes());
    section
        .bytes_n_with_offset_mut(size_of::<u64>(), REFCOUNT_OFFSET)?
        .copy_from_slice(&1u64.to_be_bytes());

    // Content: byte length, then the bytes.
    section
        .bytes_n_with_offset_mut(size_of::<u64>(), STRING_LENGTH_OFFSET)?
        .copy_from_slice(&(constant_bytes_len as u64).to_be_bytes());
    section
        .bytes_n_with_offset_mut(constant_bytes.len(), STRING_BYTES_OFFSET)?
        .copy_from_slice(&constant_bytes);

    executor
        .registers_mut()
        .set_value(reg_ptr, section_idx as u64)?;

    Ok(())
}

#[inline(always)]
pub fn store_from_immediate_with_offset_ref(
    executor: &mut VmInterpretedExecutor,
    args: StoreFromImmediateWithOffsetRefArgs,
) -> Result<(), VmExecutionError> {
    let (section_idx_reg, reg_value, reg_offset) = args;

    let section_idx: u64 = executor.registers().get_ptr(section_idx_reg)?;
    let offset: u64 = executor.registers().get_value(reg_offset)?;
    let value: u64 = executor.registers().get_value(reg_value)?;

    debug!(
        "StoreFromImmediateWithOffsetRef: Store R{reg_value} ({value}) to section {section_idx} with offset R{reg_offset} ({offset})"
    );

    let bytes = &value.to_be_bytes();

    let section = executor.heap_mut().section_mut(section_idx as usize)?;
    let target = section.bytes_n_with_offset_mut(bytes.len(), offset as usize)?;

    target.copy_from_slice(bytes);

    Ok(())
}

#[inline(always)]
pub fn store_from_immediate_ref(
    executor: &mut VmInterpretedExecutor,
    args: StoreFromImmediateRefArgs,
) -> Result<(), VmExecutionError> {
    let (section_idx_reg, reg_value) = args;

    let section_idx: u64 = executor.registers().get_ptr(section_idx_reg)?;
    let value: u64 = executor.registers().get_value(reg_value)?;

    debug!("StoreFromImmediateRef: Store R{reg_value} ({value}) to section {section_idx}");

    let bytes = &value.to_be_bytes();

    let section = executor.heap_mut().section_mut(section_idx as usize)?;
    let target = section.bytes_n_mut(bytes.len())?;

    target.copy_from_slice(bytes);

    Ok(())
}

#[inline(always)]
pub fn store_indirect_with_offset_ref(
    executor: &mut VmInterpretedExecutor,
    args: StoreIndirectWithOffsetRefArgs,
) -> Result<(), VmExecutionError> {
    let (section_idx_reg, reg_value, reg_offset) = args;

    let section_idx: u64 = executor.registers().get_ptr(section_idx_reg)?;
    let offset: u64 = executor.registers().get_value(reg_offset)?;
    let value: u64 = executor.registers().get_value(reg_value)?;

    debug!(
        "StoreIndirectWithOffsetRef: Store R{reg_value} ({value}) to section {section_idx} with offset R{reg_offset} ({offset})"
    );

    let bytes = &value.to_be_bytes();

    let section = executor.heap_mut().section_mut(section_idx as usize)?;
    let target = section.bytes_n_with_offset_mut(bytes.len(), offset as usize)?;

    target.copy_from_slice(bytes);

    Ok(())
}

#[inline(always)]
pub fn store_indirect_ref(
    executor: &mut VmInterpretedExecutor,
    args: StoreIndirectRefArgs,
) -> Result<(), VmExecutionError> {
    let (section_idx_reg, reg_value) = args;

    let section_idx: u64 = executor.registers().get_ptr(section_idx_reg)?;
    let value: u64 = executor.registers().get_value(reg_value)?;
    debug!("StoreIndirectRef: Store R{reg_value} ({value}) to section {section_idx}");
    let bytes = &value.to_be_bytes();
    let section = executor.heap_mut().section_mut(section_idx as usize)?;
    let target = section.bytes_n_mut(bytes.len())?;
    target.copy_from_slice(bytes);
    Ok(())
}

define_instruction!(
    StoreFromImmediateWithOffsetRef,
    "Stores a pointer from a register into a heap section at an immediate index with an offset
    applied to the base address"
    ,
    [
        (reg_section_idx: PtrRegisterType, "Register containing the index of the heap section"),
        (reg_value: RegisterType, "Register containing the value to store"),
        (reg_offset: RegisterType, "Register containing the byte offset within the section")
    ],
                [Memory],
    store_from_immediate_with_offset_ref
);

define_instruction!(
    StoreFromImmediateRef,
    "Stores a pointer from a register into a heap section at an immediate index",
    [
        (reg_section_idx: PtrRegisterType, "Register containing the index of the heap section"),
        (reg_value: RegisterType, "Register containing the value to store")
    ],
    [Memory],
    store_from_immediate_ref
);

define_instruction!(
    StoreIndirectWithOffsetRef,
    "Stores a pointer from a register into a heap section at an index with an offset applied to the base address",
    [
        (reg_section_idx: PtrRegisterType, "Register containing the index of the heap section"),
        (reg_value: RegisterType, "Register containing the value to store"),
        (reg_offset: RegisterType, "Register containing the byte offset within the section")
    ],
    [Memory],
    store_indirect_with_offset_ref
);

define_instruction!(
    StoreIndirectRef,
    "Stores a pointer from a register into a heap section at an index",
    [
        (reg_section_idx: PtrRegisterType, "Register containing the index of the heap section"),
        (reg_value: RegisterType, "Register containing the value to store")
    ],
    [Memory],
    store_indirect_ref
);
