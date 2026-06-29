use crate::executor::{
    ext::VmExecutionError,
    interpreted::{
        implimentation::{VmHeapExt, VmInterpretedExecutor, VmMemorySectionExt},
        opcode_decoder::RegisterType,
    },
};

crate::define_instruction!(
    Print,
    "Prints a UTF-8 string from memory to the output sink. Reads `length` bytes from `section_id` starting at `offset`, decodes as UTF-8, and writes the resulting string.",
    [
        (reg_section_id: RegisterType, "Register containing the heap section index"),
        (reg_offset: RegisterType, "Register containing the byte offset into the section"),
        (reg_length: RegisterType, "Register containing the number of bytes to read")
    ],
    [SideEffects],
    print_raw
);

fn print_raw(executor: &mut VmInterpretedExecutor, args: PrintArgs) -> Result<(), VmExecutionError> {
    let (reg_section_id, reg_offset, reg_length) = args;
    let section_id = executor.registers().raw[usize::from(reg_section_id)];
    let offset = executor.registers().raw[usize::from(reg_offset)];
    let length = executor.registers().raw[usize::from(reg_length)];

    // Copy the text out so the heap borrow ends before writing to the (mutably borrowed) sink.
    let text = {
        let bytes = executor
            .heap()
            .section(section_id as usize)?
            .bytes_n_with_offset(length as usize, offset as usize)?;
        String::from_utf8_lossy(bytes).into_owned()
    };

    executor.write_output(&text);

    Ok(())
}

crate::define_instruction!(
    PrintI64,
    "Prints a signed 64-bit integer register value as decimal text, with no trailing newline.",
    [(source: RegisterType, "Register holding the value to print")],
    [SideEffects],
    print_i64
);

fn print_i64(
    executor: &mut VmInterpretedExecutor,
    args: PrintI64Args,
) -> Result<(), VmExecutionError> {
    let (source,) = args;
    let val = executor.registers().raw[usize::from(source)] as i64;
    executor.write_output(&val.to_string());
    Ok(())
}

crate::define_instruction!(
    PrintF64,
    "Prints a 64-bit float register value as text, with no trailing newline.",
    [(source: RegisterType, "Register holding the value to print")],
    [SideEffects],
    print_f64
);

fn print_f64(
    executor: &mut VmInterpretedExecutor,
    args: PrintF64Args,
) -> Result<(), VmExecutionError> {
    let (source,) = args;
    let val = f64::from_bits(executor.registers().raw[usize::from(source)]);
    // Show a decimal point for whole floats so they read as floats, like Python.
    let text = if val.is_finite() && val.fract() == 0.0 {
        format!("{val:.1}")
    } else {
        format!("{val}")
    };
    executor.write_output(&text);
    Ok(())
}

crate::define_instruction!(
    PrintBool,
    "Prints a boolean register value as 'true' or 'false', with no trailing newline.",
    [(source: RegisterType, "Register holding the value to print")],
    [SideEffects],
    print_bool
);

fn print_bool(
    executor: &mut VmInterpretedExecutor,
    args: PrintBoolArgs,
) -> Result<(), VmExecutionError> {
    let (source,) = args;
    let val = executor.registers().raw[usize::from(source)];
    executor.write_output(if val != 0 { "true" } else { "false" });
    Ok(())
}

crate::define_instruction!(
    PrintByte,
    "Prints a single byte as an ASCII character. Used for separators and newlines.",
    [(value: u8, "Byte value to print")],
    [SideEffects],
    print_byte
);

fn print_byte(
    executor: &mut VmInterpretedExecutor,
    args: PrintByteArgs,
) -> Result<(), VmExecutionError> {
    let (value,) = args;
    executor.write_output_byte(value);
    Ok(())
}

crate::define_instruction!(
    PrintStr,
    "Prints a string value held in a register as a heap section index. The section carries the shared object header followed by the content ([descriptor id u64][refcount u64][byte length u64][bytes]), so the byte length is read at offset 16 and the bytes at offset 24.",
    [(source: RegisterType, "Register holding the string's heap section index")],
    [SideEffects],
    print_str
);

fn print_str(
    executor: &mut VmInterpretedExecutor,
    args: PrintStrArgs,
) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        STRING_BYTES_OFFSET, STRING_LENGTH_OFFSET,
    };

    let (source,) = args;
    let section_id = executor.registers().raw[usize::from(source)] as usize;

    let text = {
        let section = executor.heap().section(section_id)?;
        let len_bytes = section.bytes_n_with_offset(size_of::<u64>(), STRING_LENGTH_OFFSET)?;
        let len = u64::from_be_bytes(
            len_bytes
                .try_into()
                .map_err(|_| VmExecutionError::NullPointerException)?,
        ) as usize;
        let bytes = section.bytes_n_with_offset(len, STRING_BYTES_OFFSET)?;
        String::from_utf8_lossy(bytes).into_owned()
    };

    executor.write_output(&text);
    Ok(())
}
