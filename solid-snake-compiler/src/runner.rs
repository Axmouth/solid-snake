//! The shared compile-and-run pipeline, used by both the CLI binary and the WASM wrapper.

use crate::bytecode_gen::lower_program;
use crate::error_reporting::{CompileError, CompileErrorKind, CompileErrorList};
use crate::intermediate_pass1::{analyze_ast_with_opts, AnalysisOptions};
use crate::parser::TokenStream;
use crate::parser::lexer::token::{Spanned, Token};
use crate::parser::statement::parse_program;
use crate::preprocessor::{PreprocessResult, preprocess_indentation};

use solid_snake_vm::executor::ext::VmExecutorExt;
use solid_snake_vm::executor::interpreted::implimentation::{
    Descriptor, FunctionMeta, OutputSink, VmInterpretedExecutor,
};
use solid_snake_vm::opcodes::DecodedInstruction;

/// A program compiled to everything the VM needs to run it.
pub struct Compiled {
    pub bytecode: Vec<u8>,
    pub constants: Vec<Vec<u8>>,
    pub functions: Vec<FunctionMeta>,
    pub descriptors: Vec<Descriptor>,
    /// The decoded instruction stream, kept for inspection (the CLI `--verbose` dump).
    pub decoded: Vec<DecodedInstruction>,
}

/// Compilation diagnostics, with the preprocessed source kept so callers can render rich spans.
pub struct CompileFailure {
    pub errors: CompileErrorList,
    pub preprocessed: PreprocessResult,
}

/// Run the front end (preprocess, lex, parse, analyze) and the back end (lower, encode) for one
/// source string. Returns the runnable artifact or the collected diagnostics.
pub fn compile(src: &str) -> Result<Compiled, CompileFailure> {
    compile_with_opts(src, AnalysisOptions::default())
}

/// Compile with explicit analysis options. `--no-opt` passes `fold_constants: false`, so runtime
/// paths that folding would evaluate away (such as string concatenation) are compiled and run.
pub fn compile_with_opts(src: &str, opts: AnalysisOptions) -> Result<Compiled, CompileFailure> {
    let preprocessed = match preprocess_indentation(src) {
        Ok(p) => p,
        Err(errors) => {
            // No offset map exists before preprocessing, so map spans onto the raw source.
            let preprocessed = PreprocessResult {
                original: src.to_string(),
                transformed: src.to_string(),
                rev_offset_map: (0..src.len()).map(Some).collect(),
            };
            return Err(CompileFailure {
                errors,
                preprocessed,
            });
        }
    };

    let mut tokens: Vec<Spanned<Token>> = Vec::new();
    let mut lex_errors: Vec<CompileError> = Vec::new();
    for item in crate::parser::lexer::lex(&preprocessed.transformed) {
        match item {
            Ok(token) => tokens.push(token),
            Err(e) => lex_errors.push(e.to_compile_error()),
        }
    }

    let mut stream = TokenStream::new(tokens);
    let (ast, parse_errors) = parse_program(&mut stream);
    let parse_errors: Vec<CompileError> = parse_errors.into_iter().map(|e| e.into()).collect();

    // Don't run semantic analysis on a syntactically broken program: it produces misleading
    // follow-on errors (an undefined variable where the real fault was a missing keyword). Report
    // the lex and parse diagnostics on their own.
    if !lex_errors.is_empty() || !parse_errors.is_empty() {
        let mut errors = CompileErrorList::new();
        errors.extend(lex_errors);
        errors.extend(parse_errors);
        return Err(CompileFailure {
            errors,
            preprocessed,
        });
    }

    let mut ctx = analyze_ast_with_opts(&ast, opts);

    let main = ctx.main_function();
    let funcs = ctx.functions().to_vec();
    let descriptors = ctx.descriptors();
    let lowered = match lower_program(&main, &funcs) {
        Ok(v) => Some(v),
        Err(e) => {
            ctx.errors_mut().push_error(e);
            None
        }
    };

    if ctx.errors().is_fatal() {
        return Err(CompileFailure {
            errors: ctx.errors().clone(),
            preprocessed,
        });
    }

    let (decoded, constants, functions) = match lowered {
        Some(v) => v,
        // Unreachable in practice: lowering only returns None after pushing a fatal error, which
        // the check above would have caught. Surface it as an ICE rather than panicking.
        None => {
            return Err(CompileFailure {
                errors: CompileErrorList::new().with_error(CompileError::internal_compiler_error(
                    "lowering produced no output without reporting an error",
                )),
                preprocessed,
            });
        }
    };
    let bytecode = decoded
        .iter()
        .flat_map(DecodedInstruction::encode)
        .collect();

    Ok(Compiled {
        bytecode,
        constants,
        functions,
        descriptors,
        decoded,
    })
}

/// Compile and run a program, capturing its output as text. Diagnostics are returned as plain
/// strings, suitable for hosts without a terminal (the WASM demo). Use [`compile`] directly when
/// rich span rendering is wanted (the CLI).
pub fn run_to_string(src: &str) -> Result<String, Vec<String>> {
    let compiled = match compile(src) {
        Ok(c) => c,
        Err(failure) => {
            return Err(failure.errors.err_iter().map(plain_message).collect());
        }
    };

    let mut vm = VmInterpretedExecutor::new(None);
    vm.set_output(OutputSink::Buffer(Vec::new()));
    vm.set_constants(compiled.constants);
    vm.set_functions(compiled.functions);
    vm.set_descriptors(compiled.descriptors);

    vm.preprocess_bytecode(&compiled.bytecode)
        .map_err(|e| vec![format!("VM error: {e:?}")])?;
    vm.execute_processeded_bytecode()
        .map_err(|e| vec![format!("VM error: {e:?}")])?;

    Ok(String::from_utf8_lossy(&vm.take_output()).into_owned())
}

/// Compile and run a program, delivering output incrementally through `on_chunk` as the program
/// produces it (via the VM's `Forward` sink) rather than buffering it all. Returns `Ok(())` on a
/// clean run, or the diagnostics as plain strings. Hosts that want live output (the streaming
/// WASM demo) use this; tests and the simple path use [`run_to_string`].
pub fn run_streaming(
    src: &str,
    on_chunk: impl FnMut(&[u8]) + 'static,
) -> Result<(), Vec<String>> {
    let compiled = match compile(src) {
        Ok(c) => c,
        Err(failure) => {
            return Err(failure.errors.err_iter().map(plain_message).collect());
        }
    };

    let mut vm = VmInterpretedExecutor::new(None);
    vm.set_output(OutputSink::Forward(Box::new(on_chunk)));
    vm.set_constants(compiled.constants);
    vm.set_functions(compiled.functions);
    vm.set_descriptors(compiled.descriptors);

    vm.preprocess_bytecode(&compiled.bytecode)
        .map_err(|e| vec![format!("VM error: {e:?}")])?;
    vm.execute_processeded_bytecode()
        .map_err(|e| vec![format!("VM error: {e:?}")])?;

    Ok(())
}

/// A readable one-line diagnostic, line and column followed by a message.
pub fn plain_message(err: &CompileError) -> String {
    let msg = match &err.kind {
        CompileErrorKind::SyntaxError(m) => format!("syntax error: {m}"),
        CompileErrorKind::UnexpectedError(m) => m.clone(),
        CompileErrorKind::InternalCompilerError { error, .. } => {
            format!("internal compiler error: {error}")
        }
        CompileErrorKind::InvalidOperand(m) => format!("invalid operand: {m}"),
        CompileErrorKind::InvalidNumeric(m) => format!("invalid numeric literal: {m}"),
        CompileErrorKind::MixedIndentation { line } => {
            format!("mixed indentation on line {line}")
        }
        CompileErrorKind::ReadUndefinedVariable { name } => {
            format!("use of undefined variable '{name}'")
        }
        CompileErrorKind::AssignUndefinedVariable { name } => {
            format!("assignment to undefined variable '{name}'")
        }
        CompileErrorKind::TypeMismatch { expected, actual } => {
            format!("type mismatch: expected {expected}, found {actual}")
        }
        CompileErrorKind::UntypedVariable { name } => {
            format!("could not infer a type for '{name}'")
        }
        CompileErrorKind::UnexpectedEndOfInput => "unexpected end of input".to_string(),
    };
    format!("[{}:{}] {}", err.span.line, err.span.column, msg)
}
