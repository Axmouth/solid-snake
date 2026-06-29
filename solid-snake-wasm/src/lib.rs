//! WASM entry point for the browser demo. wasm-bindgen generates the safe JS glue, so the whole
//! crate is one ordinary function with no manual memory marshaling and no unsafe.

use solid_snake_compiler::runner::run_to_string;
use wasm_bindgen::prelude::*;

/// Compile and run `src`, returning captured program output. On a compile or runtime error,
/// returns the diagnostics joined by newlines and prefixed with `error:` so the page can tell
/// them apart from program output.
#[wasm_bindgen]
pub fn run(src: &str) -> String {
    match run_to_string(src) {
        Ok(output) => output,
        Err(errors) => format!("error:\n{}", errors.join("\n")),
    }
}
