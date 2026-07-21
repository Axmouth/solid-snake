pub mod ast;
pub mod bytecode_gen;
pub mod error_reporting;
pub mod intermediate_pass1;
pub mod layout;
pub mod parser;
pub mod prelude;
pub mod preprocessor;
pub mod runner;
pub mod modules;
pub mod source_map;
pub mod type_system;
#[cfg(test)]
pub mod test_util;

use std::io::Write;
use std::process::exit;

use clap::Parser;
use colored::Colorize;
use error_reporting::report_error_attributed;
use intermediate_pass1::AnalysisOptions;
use runner::compile_named;

use solid_snake_vm::executor::{
    ext::VmExecutorExt,
    interpreted::handles::{FileSystem, Network},
    interpreted::implimentation::{InputSource, VmInterpretedExecutor},
};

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

    /// Print an aligned source-to-IR explanation (each source line with the IR it lowered to), then
    /// exit without running. For understanding and debugging lowering.
    #[arg(long)]
    explain: bool,

    /// Print the static reference-count elision report (how much emitted retain traffic is a movable
    /// last-use) and exit without running. Changes no codegen. See plans/PROFILING.md.
    #[arg(long = "rc-report")]
    rc_report: bool,

    /// Disable optimizations (constant folding), so runtime paths run instead of being folded away
    #[arg(long = "no-opt")]
    no_opt: bool,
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

    let opts = AnalysisOptions {
        fold_constants: !cli.no_opt,
    };

    // `--explain` prints the aligned source-to-IR view and exits without running.
    if cli.explain {
        match runner::compile_named(&source, &label, opts) {
            Ok(compiled) => print!("{}", runner::explain(&source, &compiled.ir_functions)),
            Err(failure) => {
                for err in failure.errors.err_iter() {
                    report_error_attributed(err, &failure.sources);
                }
            }
        }
        return;
    }

    // `--rc-report` prints the static reference-count elision report and exits without running.
    if cli.rc_report {
        match runner::compile_named(&source, &label, opts) {
            Ok(compiled) => println!("{}", runner::rc_report(&compiled.ir_functions)),
            Err(failure) => {
                for err in failure.errors.err_iter() {
                    report_error_attributed(err, &failure.sources);
                }
            }
        }
        return;
    }

    // Run the injected program first, then optionally stay in an interactive session, so the
    // session continues from a process that has already executed the given code.
    compile_and_run(&source, &label, cli.verbose, opts);

    if cli.interactive {
        repl(cli.verbose, opts);
    }
}

/// Compile one source string and run it on a fresh VM (output streams live to stdout). Returns
/// false if compilation was fatal, reporting diagnostics with rich spans via ariadne.
fn compile_and_run(source: &str, label: &str, verbose: bool, opts: AnalysisOptions) -> bool {
    let compiled = match compile_named(source, label, opts) {
        Ok(c) => c,
        Err(failure) => {
            for err in failure.errors.err_iter() {
                report_error_attributed(err, &failure.sources);
            }
            let error_line = format!(
                "Could not continue due to the above {} errors.",
                failure.errors.error_count()
            );
            eprintln!("\n{}\n", error_line.red().bold());
            return false;
        }
    };

    if verbose {
        for instr in &compiled.decoded {
            println!("{instr:?}");
        }
    }

    let mut vm = VmInterpretedExecutor::new(None);
    vm.set_constants(compiled.constants);
    vm.set_functions(compiled.functions);
    vm.set_descriptors(compiled.descriptors);
    // The read builtins draw from real stdin on the CLI, and the file builtins reach the real
    // filesystem. Embeddings that must stay sandboxed (tests, wasm) keep the denied default.
    vm.set_input(InputSource::Stdin);
    vm.set_filesystem(FileSystem::Real);
    if let Ok(network) = Network::real() {
        vm.set_network(network);
    }

    if let Err(e) = vm.preprocess_bytecode(&compiled.bytecode) {
        eprintln!("{}", format!("VM error: {e:?}").red().bold());
        return false;
    }
    if let Err(e) = vm.execute_processeded_bytecode() {
        eprintln!("{}", format!("VM error: {e:?}").red().bold());
        return false;
    }
    true
}

/// Minimal interactive session entered after the injected code has run. Each entry compiles and
/// runs on its own fresh VM, so state does not persist across entries yet (a real REPL with
/// persistent scope is future work). Indented multi-line blocks belong in a script file.
fn repl(verbose: bool, opts: AnalysisOptions) {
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
                compile_and_run(&line, "<repl>", verbose, opts);
            }
            Err(_) => break,
        }
    }
}

