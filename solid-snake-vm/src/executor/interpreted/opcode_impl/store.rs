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
    "Copies the raw bytes of constant `const_id` into the heap section indexed by `reg_section`, starting at byte `offset`. Bytes only: it neither allocates nor writes any object header, so the constant is opaque bytes to this opcode and the machine holds no knowledge of what a string is. The caller allocates the section and writes any header it needs (for a string literal, the compiler emits an Allocate, the header stores, then this copy). This is the constant-pool-to-heap primitive.",
    [
        (reg_section: PtrRegisterType, "Register holding the target section index"),
        (offset: u64, "Byte offset within the section to copy the constant's bytes to"),
        (const_id: u64, "Identifier of the constant to copy")
    ],
    [Memory],
    store_constant_array_handler
);

#[inline(always)]
fn store_constant_array_handler(
    executor: &mut VmInterpretedExecutor,
    args: StoreConstantArrayArgs,
) -> Result<(), VmExecutionError> {
    let (reg_section, offset, const_id) = args;

    let constant_bytes = executor
        .get_constant(const_id as usize)
        .ok_or(VmExecutionError::NullPointerException)?
        .to_vec();
    // The section index lives in the value register file, where `Allocate` and the header stores
    // put it, so read it with `get_value` (the ptr register file is a separate, unrelated bank).
    let section_idx: u64 = executor.registers().get_value(reg_section)?;

    debug!(
        "StoreConstantArray: copy constant {const_id} ({} bytes) into section {section_idx} at offset {offset}",
        constant_bytes.len()
    );

    let section = executor.heap_mut().section_mut(section_idx as usize)?;
    let target = section.bytes_n_with_offset_mut(constant_bytes.len(), offset as usize)?;
    target.copy_from_slice(&constant_bytes);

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
