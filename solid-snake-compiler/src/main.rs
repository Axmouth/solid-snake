pub mod ast;
pub mod bytecode_gen;
pub mod error_reporting;
pub mod intermediate_pass1;
pub mod parser;
pub mod preprocessor;
#[cfg(test)]
pub mod test_util;

use std::io::Write;
use std::process::exit;

use bytecode_gen::lower_program;
use clap::Parser;
use colored::Colorize;
use error_reporting::report_error;
use intermediate_pass1::analyze_ast;
use preprocessor::{PreprocessResult, preprocess_indentation};

use solid_snake_vm::{
    executor::{ext::VmExecutorExt, interpreted::implimentation::VmInterpretedExecutor},
    opcodes::DecodedInstruction,
};

use crate::parser::{lexer::{error::LexingError, token::{Spanned, Token}}, statement::parse_program, TokenStream};

const DEFAULT_SCRIPT: &str = "./test_data/test.ss";

/// Run a Solid Snake program, then optionally stay in an interactive session.
#[derive(Parser)]
#[command(name = "solid-snake", version, about)]
struct Cli {
    /// Script to run
    #[arg(default_value = DEFAULT_SCRIPT)]
    file: String,

    /// Run inline code instead of a file
    #[arg(short, long, conflicts_with = "file")]
    code: Option<String>,

    /// Keep an interactive session open after running
    #[arg(short, long)]
    interactive: bool,

    /// Print the lowered IR and decoded bytecode
    #[arg(short, long)]
    verbose: bool,
}

fn main() {
    env_logger::init();

    let cli = Cli::parse();

    let (source, label) = match &cli.code {
        Some(code) => (code.clone(), "<arg>".to_string()),
        None => match std::fs::read_to_string(&cli.file) {
            Ok(s) => (s, cli.file.clone()),
            Err(e) => {
                eprintln!(
                    "{}",
                    format!("Could not read '{}': {e}", cli.file).red().bold()
                );
                exit(1);
            }
        },
    };

    // Run the injected program first, then optionally stay in an interactive session, so the
    // session continues from a process that has already executed the given code.
    compile_and_run(&source, &label, cli.verbose);

    if cli.interactive {
        repl(cli.verbose);
    }
}

/// Compile one source string and run it on a fresh VM. Returns false if compilation was fatal.
fn compile_and_run(source: &str, label: &str, verbose: bool) -> bool {
    let preprocessed = match preprocess_indentation(source) {
        Ok(p) => p,
        Err(errors) => {
            // No offset map is available before preprocessing, so map spans onto the raw source.
            let preprocessed = PreprocessResult {
                original: source.to_string(),
                transformed: source.to_string(),
                rev_offset_map: (0..source.len()).map(Some).collect(),
            };
            for err in errors.err_iter() {
                report_error(err, label, &preprocessed);
            }
            return false;
        }
    };

    let lexed: Vec<Result<Spanned<Token>, LexingError>> =
        parser::lexer::lex(&preprocessed.transformed);
    let (tokens, lex_errors): (Vec<_>, Vec<_>) = lexed.into_iter().partition(Result::is_ok);
    let lex_errors: Vec<_> = lex_errors
        .into_iter()
        .filter_map(Result::err)
        .map(|e| e.to_compile_error())
        .collect();
    let tokens: Vec<Spanned<Token>> = tokens.into_iter().map(Result::unwrap).collect();
    let mut stream = TokenStream::new(tokens);
    let (ast, parse_errors) = parse_program(&mut stream);
    let parse_errors: Vec<_> = parse_errors.into_iter().map(|e| e.into()).collect();

    let mut context = analyze_ast(&ast);
    context.errors_mut().extend(lex_errors);
    context.errors_mut().extend(parse_errors);

    let main_func = context.main_function();
    let functions = context.functions().to_vec();

    if verbose {
        for ir in &main_func.body {
            println!("{ir}");
        }
    }

    let (decoded, constants, metas) = match lower_program(&main_func, &functions) {
        Ok(v) => v,
        Err(error) => {
            context.errors_mut().push_error(error);
            (Vec::new(), Vec::new(), Vec::new())
        }
    };

    if verbose {
        for bc in &decoded {
            println!("{bc:?}");
        }
    }

    for error in context.errors().err_iter() {
        report_error(error, label, &preprocessed);
    }
    if context.errors().is_fatal() {
        let error_line = format!(
            "Could not continue due to the above {} errors.",
            context.errors().error_count()
        );
        eprintln!("\n{}\n", error_line.red().bold());
        return false;
    }

    let final_bc = decoded
        .iter()
        .flat_map(DecodedInstruction::encode)
        .collect::<Vec<u8>>();

    let mut vm = VmInterpretedExecutor::new(None);
    vm.set_constants(constants);
    vm.set_functions(metas);

    let processed = vm.preprocess_bytecode(&final_bc).unwrap();
    vm.execute_processeded_bytecode(&processed).unwrap();
    true
}

/// Minimal interactive session entered after the injected code has run. Each entry compiles and
/// runs on its own fresh VM, so state does not persist across entries yet (a real REPL with
/// persistent scope is future work). Indented multi-line blocks belong in a script file.
fn repl(verbose: bool) {
    println!();
    println!(
        "{}",
        "Solid Snake interactive session. Ctrl-D to exit."
            .green()
            .bold()
    );
    println!("{}", "Each line runs standalone (no shared state yet).".dimmed());

    let stdin = std::io::stdin();
    loop {
        print!(">>> ");
        std::io::stdout().flush().ok();

        let mut line = String::new();
        match stdin.read_line(&mut line) {
            Ok(0) => {
                println!();
                break;
            }
            Ok(_) => {
                if line.trim().is_empty() {
                    continue;
                }
                compile_and_run(&line, "<repl>", verbose);
            }
            Err(_) => break,
        }
    }
}

