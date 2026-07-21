//! The shared compile-and-run pipeline, used by both the CLI binary and the WASM wrapper.

use std::sync::Arc;

use crate::ast::SourceId;
use crate::bytecode_gen::lower_program;
use crate::error_reporting::{CompileError, CompileErrorKind, CompileErrorList};
use crate::intermediate_pass1::{analyze_ast_with_opts, AnalysisOptions, TypedIrFunction};
use crate::parser::TokenStream;
use crate::parser::lexer::lex_with_source;
use crate::parser::lexer::token::{Spanned, Token};
use crate::parser::statement::parse_program;
use crate::preprocessor::{PreprocessResult, preprocess_indentation};
use crate::source_map::SourceMap;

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
    /// The typed IR per function, each instruction carrying its source span, kept so the CLI can
    /// print an aligned source-to-IR-to-bytecode explanation (`--explain`).
    pub ir_functions: Vec<TypedIrFunction>,
}

/// Compilation diagnostics, with the source map kept so callers can render rich spans against
/// the file each span actually indexes (the user program, the prelude, later std modules).
pub struct CompileFailure {
    pub errors: CompileErrorList,
    pub sources: SourceMap,
}

/// Run the front end (preprocess, lex, parse, analyze) and the back end (lower, encode) for one
/// source string. Returns the runnable artifact or the collected diagnostics.
pub fn compile(src: &str) -> Result<Compiled, CompileFailure> {
    compile_with_opts(src, AnalysisOptions::default())
}

/// Compile with explicit analysis options. `--no-opt` passes `fold_constants: false`, so runtime
/// paths that folding would evaluate away (such as string concatenation) are compiled and run.
pub fn compile_with_opts(src: &str, opts: AnalysisOptions) -> Result<Compiled, CompileFailure> {
    compile_named(src, "main", opts)
}

/// A raw identity mapping for text that never went through preprocessing, so failure paths
/// before (or of) the preprocessor can still register the file for span rendering.
fn raw_entry(text: &str) -> Arc<PreprocessResult> {
    Arc::new(PreprocessResult {
        original: text.to_string(),
        transformed: text.to_string(),
        rev_offset_map: (0..=text.len()).map(Some).collect(),
    })
}

/// Compile with the user file's display name, which diagnostics show next to spans in that file.
pub fn compile_named(
    src: &str,
    name: &str,
    opts: AnalysisOptions,
) -> Result<Compiled, CompileFailure> {
    // The prelude registers first and the user program second, making `SourceId::PRELUDE` and
    // `SourceId::MAIN` hold by construction: the prelude is lexed inside analysis with its
    // well-known constant id, so the order here is a contract, not a convenience. A prelude
    // that fails preprocessing (impossible for the embedded, test-guarded text, but not worth
    // an unwrap) still takes its slot via the raw fallback so ids never shift.
    let mut sources = SourceMap::new();
    let prelude_entry = match preprocess_indentation(crate::prelude::PRELUDE) {
        Ok(p) => Arc::new(p),
        Err(_) => raw_entry(crate::prelude::PRELUDE),
    };
    let prelude_id = sources.add("prelude", prelude_entry);
    debug_assert_eq!(prelude_id, SourceId::PRELUDE);

    let preprocessed = match preprocess_indentation(src) {
        Ok(p) => p,
        Err(mut errors) => {
            errors.attribute_unowned(SourceId::MAIN);
            sources.add(name, raw_entry(src));
            return Err(CompileFailure { errors, sources });
        }
    };
    let preprocessed = Arc::new(preprocessed);
    let main_id = sources.add(name, preprocessed.clone());
    debug_assert_eq!(main_id, SourceId::MAIN);

    let mut tokens: Vec<Spanned<Token>> = Vec::new();
    let mut lex_errors: Vec<CompileError> = Vec::new();
    for item in lex_with_source(&preprocessed.transformed, SourceId::MAIN) {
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
        return Err(CompileFailure { errors, sources });
    }

    // Resolve imports: the modules the program (transitively) names are parsed, registered in
    // the source map, and included ahead of the user AST, dependency-first, each exactly once.
    // A program with no imports gets an empty inclusion and compiles byte for byte as before.
    let ast = match crate::modules::resolve_imports(&ast, &mut sources) {
        Ok(mut included) => {
            included.extend(ast);
            included
        }
        Err(errors) => return Err(CompileFailure { errors, sources }),
    };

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
            sources,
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
                sources,
            });
        }
    };
    let bytecode = decoded
        .iter()
        .flat_map(DecodedInstruction::encode)
        .collect();

    // Keep the typed IR (main first, then the rest) for the aligned `--explain` view.
    let mut ir_functions = vec![main];
    ir_functions.extend(funcs);

    Ok(Compiled {
        bytecode,
        constants,
        functions,
        descriptors,
        decoded,
        ir_functions,
    })
}

/// Compile and run a program, capturing its output as text. Diagnostics are returned as plain
/// strings, suitable for hosts without a terminal (the WASM demo). Use [`compile`] directly when
/// rich span rendering is wanted (the CLI).
pub fn run_to_string(src: &str) -> Result<String, Vec<String>> {
    run_to_string_with_opts(src, AnalysisOptions::default())
}

/// [`run_to_string`] with explicit analysis options, so tests can prove behavior identical in
/// both fold modes through the full runner path (imports included).
pub fn run_to_string_with_opts(src: &str, opts: AnalysisOptions) -> Result<String, Vec<String>> {
    let compiled = match compile_with_opts(src, opts) {
        Ok(c) => c,
        Err(failure) => {
            return Err(failure
                .errors
                .err_iter()
                .map(|e| plain_message_in(e, &failure.sources))
                .collect());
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
            return Err(failure
                .errors
                .err_iter()
                .map(|e| plain_message_in(e, &failure.sources))
                .collect());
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

/// A read-only reference-count elision report over the whole program's IR, for `--rc-report`. It
/// counts what the lowering actually emits and elides (the same classification codegen uses), plus
/// the borrow analysis's per-function parameter modes. Changes no codegen. The compile that
/// preceded this already ran the same analyses for lowering, so the flag pays the cost twice, which
/// is fine for a diagnostic that runs once and exits.
pub fn rc_report(ir_functions: &[TypedIrFunction]) -> String {
    use crate::bytecode_gen::{
        analyze_param_modes, analyze_rc_elision, borrowed_param_ids, is_rc, ParamMode,
        RcElisionReport,
    };
    use std::fmt::Write as _;

    let mut func_refs: Vec<&TypedIrFunction> = ir_functions.iter().collect();
    let modes = analyze_param_modes(&func_refs);

    let mut report = RcElisionReport::default();
    for func in ir_functions {
        let own_borrowed = borrowed_param_ids(func, &modes);
        report.add(&analyze_rc_elision(&func.body, &modes, &own_borrowed));
    }
    let mut out = report.line();
    out.push('\n');

    // The borrow analysis: per-function parameter modes, listed for every function with at least one
    // reference parameter, sorted for a stable report. See plans/RC_ELISION.md.
    func_refs.sort_by(|a, b| a.name.cmp(&b.name));
    let mut ref_params = 0usize;
    let mut borrowed = 0usize;
    let mut lines: Vec<String> = Vec::new();
    for f in func_refs {
        let f_modes = &modes[&f.name];
        let mut parts: Vec<String> = Vec::new();
        for (p, mode) in f.params.iter().zip(f_modes) {
            if is_rc(&p.typ) {
                ref_params += 1;
                let word = match mode {
                    ParamMode::Borrowed => {
                        borrowed += 1;
                        "borrowed"
                    }
                    ParamMode::Owned => "owned",
                };
                parts.push(format!("{} {}", p.name, word));
            }
        }
        if !parts.is_empty() {
            lines.push(format!("  fn {}: {}", f.name, parts.join(", ")));
        }
    }
    let _ = write!(
        out,
        "rc-borrow (static): {borrowed} of {ref_params} reference params borrowable"
    );
    for line in lines {
        let _ = write!(out, "\n{line}");
    }
    out
}

/// An aligned source-to-IR explanation: each function's typed IR printed grouped under the source
/// line it lowered from, so a reader can see what each line became. Built into one preallocated
/// buffer and appended, which is both the efficient shape and a dogfood of the growable-string
/// pattern the language now supports. Used by the CLI `--explain` flag, and handy for debugging
/// lowering (which source construct produced which IR).
pub fn explain(source: &str, ir_functions: &[TypedIrFunction]) -> String {
    use std::fmt::Write as _;

    let lines: Vec<&str> = source.lines().collect();
    // A generous preallocation: the IR is a few times the source size, plus the source echoed.
    let mut out = String::with_capacity(source.len() * 8 + 256);

    for func in ir_functions {
        let params = func
            .params
            .iter()
            .map(|p| format!("{}: {}", p.name, p.typ))
            .collect::<Vec<_>>()
            .join(", ");
        let ret = func
            .ret
            .as_ref()
            .map(|t| format!(" -> {t}"))
            .unwrap_or_default();
        let _ = writeln!(out, "\nfn {}({params}){ret}  [{} instrs]", func.name, func.body.len());

        // Walk the body in order. Whenever the source line changes, echo that line, then indent the
        // IR beneath it. Synthesized instructions (line 0, no real source) group under a marker so
        // they are visible rather than misattributed to line 1.
        let mut shown_line: Option<usize> = None;
        for instr in &func.body {
            let line = instr.span.line;
            if shown_line != Some(line) {
                shown_line = Some(line);
                if line == 0 && instr.span.start == 0 && instr.span.end == 0 {
                    let _ = writeln!(out, "  (synthesized)");
                } else if let Some(text) = lines.get(line) {
                    let _ = writeln!(out, "  {:>4} | {}", line + 1, text.trim_end());
                } else {
                    let _ = writeln!(out, "  line {}:", line + 1);
                }
            }
            let _ = writeln!(out, "         {}", instr.kind);
        }
    }
    out
}

/// A readable one-line diagnostic with file attribution: `[file:line:col] message` for spans
/// that name their source, coordinates only when the file is unknown, and the bare message for
/// unattributed (synthesized) spans, which have no coordinates worth showing.
pub fn plain_message_in(err: &CompileError, sources: &SourceMap) -> String {
    let msg = plain_message(err);
    match sources.get(err.span.source) {
        Some(entry) => format!("[{}] {}", entry.name, msg),
        None if err.span.source == SourceId::UNATTRIBUTED => match &err.kind {
            CompileErrorKind::SyntaxError(m) => format!("syntax error: {m}"),
            other => plain_message_body(other),
        },
        None => msg,
    }
}

/// A readable one-line diagnostic, line and column followed by a message.
pub fn plain_message(err: &CompileError) -> String {
    format!(
        "[{}:{}] {}",
        err.span.line,
        err.span.column,
        plain_message_body(&err.kind)
    )
}

fn plain_message_body(kind: &CompileErrorKind) -> String {
    match kind {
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
    }
}
