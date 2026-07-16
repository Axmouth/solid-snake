//! Golden tests over the example programs: every `examples/*.ss` is compiled and run under both
//! fold modes, the two outputs must agree, and the result must match the checked-in `.out`
//! snapshot next to the example. An example that reads input has a companion `.in` file.
//!
//! To bless new or intentionally changed output:
//!
//! ```text
//! UPDATE_GOLDENS=1 cargo test -p solid-snake-compiler --test goldens
//! ```
//!
//! The convention is the Go golden-file idiom (a snapshot beside the test input plus an update
//! flag), which keeps the examples runnable documentation and integration tests at once.

use std::fs;
use std::path::{Path, PathBuf};

use solid_snake_compiler::intermediate_pass1::AnalysisOptions;
use solid_snake_compiler::runner::compile_with_opts;
use solid_snake_vm::executor::ext::VmExecutorExt;
use solid_snake_vm::executor::interpreted::implimentation::{
    InputSource, OutputSink, VmInterpretedExecutor,
};

/// The example directories, relative to this crate: the repo-root corpus and the crate-local one.
fn example_dirs() -> Vec<PathBuf> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    vec![manifest.join("../examples"), manifest.join("examples")]
}

/// Compile and run one source under the given fold mode, returning the program's output, or an
/// error string carrying enough context to name the failing example and mode.
fn run_example(src: &str, input: &str, fold_constants: bool) -> Result<String, String> {
    let compiled = compile_with_opts(src, AnalysisOptions { fold_constants })
        .map_err(|f| format!("compile failed: {:?}", f.errors))?;

    let mut vm = VmInterpretedExecutor::new(None);
    vm.set_output(OutputSink::Buffer(Vec::new()));
    vm.set_input(InputSource::Buffer {
        data: input.as_bytes().to_vec(),
        pos: 0,
    });
    vm.set_constants(compiled.constants);
    vm.set_functions(compiled.functions);
    vm.set_descriptors(compiled.descriptors);
    vm.preprocess_bytecode(&compiled.bytecode)
        .map_err(|e| format!("preprocess failed: {e:?}"))?;
    vm.execute_processeded_bytecode()
        .map_err(|e| format!("execution failed: {e:?}"))?;
    String::from_utf8(vm.take_output()).map_err(|e| format!("non-utf8 output: {e}"))
}

fn read_optional(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

#[test]
fn examples_match_goldens() {
    let update = std::env::var_os("UPDATE_GOLDENS").is_some();
    let mut failures: Vec<String> = Vec::new();
    let mut checked = 0usize;

    for dir in example_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            failures.push(format!("example directory missing: {}", dir.display()));
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "ss"))
            .collect();
        paths.sort();

        for path in paths {
            let name = path.display().to_string();
            let src = match fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) => {
                    failures.push(format!("{name}: unreadable: {e}"));
                    continue;
                }
            };
            let input = read_optional(&path.with_extension("in")).unwrap_or_default();

            let folded = run_example(&src, &input, true);
            let unfolded = run_example(&src, &input, false);
            let (folded, unfolded) = match (folded, unfolded) {
                (Ok(a), Ok(b)) => (a, b),
                (Err(e), _) => {
                    failures.push(format!("{name} (folded): {e}"));
                    continue;
                }
                (_, Err(e)) => {
                    failures.push(format!("{name} (no-opt): {e}"));
                    continue;
                }
            };
            if folded != unfolded {
                failures.push(format!(
                    "{name}: output differs between fold modes\n  folded:   {folded:?}\n  no-opt:   {unfolded:?}"
                ));
                continue;
            }

            let golden_path = path.with_extension("out");
            if update {
                if let Err(e) = fs::write(&golden_path, &folded) {
                    failures.push(format!("{name}: could not write golden: {e}"));
                }
                checked += 1;
                continue;
            }
            match fs::read_to_string(&golden_path) {
                Ok(expected) if expected == folded => checked += 1,
                Ok(expected) => failures.push(format!(
                    "{name}: output does not match its golden\n  expected: {expected:?}\n  actual:   {folded:?}\n  (UPDATE_GOLDENS=1 to bless an intentional change)"
                )),
                Err(_) => failures.push(format!(
                    "{name}: no golden snapshot at {} (UPDATE_GOLDENS=1 to create it)",
                    golden_path.display()
                )),
            }
        }
    }

    assert!(
        failures.is_empty(),
        "{} golden failure(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
    // Guard against silently walking an empty directory and passing vacuously.
    assert!(checked >= 15, "only {checked} examples checked; corpus missing?");
}
