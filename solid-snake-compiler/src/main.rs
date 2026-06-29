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

fn main() {
    env_logger::init();

    let args = CliArgs::parse(std::env::args().skip(1));

    let (source, label) = match &args.source {
        SourceArg::Inline(code) => (code.clone(), "<arg>".to_string()),
        SourceArg::File(path) => match std::fs::read_to_string(path) {
            Ok(s) => (s, path.clone()),
            Err(e) => {
                eprintln!("{}", format!("Could not read '{path}': {e}").red().bold());
                exit(1);
            }
        },
    };

    // Run the injected program first, then optionally stay in an interactive session, so the
    // session continues from a process that has already executed the given code.
    compile_and_run(&source, &label, args.verbose);

    if args.interactive {
        repl(args.verbose);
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

struct CliArgs {
    source: SourceArg,
    interactive: bool,
    verbose: bool,
}

enum SourceArg {
    Inline(String),
    File(String),
}

impl CliArgs {
    fn parse(args: impl Iterator<Item = String>) -> Self {
        let mut interactive = false;
        let mut verbose = false;
        let mut inline: Option<String> = None;
        let mut file: Option<String> = None;

        let mut args = args;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-i" | "--interactive" => interactive = true,
                "-v" | "--verbose" => verbose = true,
                "-c" | "--code" => match args.next() {
                    Some(code) => inline = Some(code),
                    None => {
                        eprintln!("{}", "-c/--code requires an argument".red().bold());
                        exit(2);
                    }
                },
                "-h" | "--help" => {
                    print_usage();
                    exit(0);
                }
                other => file = Some(other.to_string()),
            }
        }

        let source = match inline {
            Some(code) => SourceArg::Inline(code),
            None => SourceArg::File(file.unwrap_or_else(|| DEFAULT_SCRIPT.to_string())),
        };

        CliArgs {
            source,
            interactive,
            verbose,
        }
    }
}

fn print_usage() {
    println!("Usage: solid-snake-compiler [OPTIONS] [FILE]");
    println!();
    println!("Run a Solid Snake program, then optionally stay in an interactive session.");
    println!();
    println!("Arguments:");
    println!("  FILE                 Script to run (default: {DEFAULT_SCRIPT})");
    println!();
    println!("Options:");
    println!("  -c, --code <CODE>    Run inline code instead of a file");
    println!("  -i, --interactive    Keep an interactive session open after running");
    println!("  -v, --verbose        Print the lowered IR and decoded bytecode");
    println!("  -h, --help           Show this help");
}
