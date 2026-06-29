//! WASM entry point for the browser demo. wasm-bindgen generates the safe JS glue, so the crate
//! stays free of manual memory marshaling and unsafe.

use js_sys::Function;
use solid_snake_compiler::runner::run_streaming;
use wasm_bindgen::prelude::*;

/// Compile and run `src`, streaming program output through `on_output` (a JS function called with
/// each text chunk as it is produced). Returns an empty string on success, or the diagnostics
/// joined by newlines and prefixed with `error:` on a compile or runtime error.
///
/// Run this inside a Web Worker: the callbacks fire during the synchronous run, so only a worker
/// keeps the page responsive and lets output appear incrementally.
#[wasm_bindgen]
pub fn run(src: &str, on_output: &Function) -> String {
    let callback = on_output.clone();
    let result = run_streaming(src, move |bytes| {
        let text = String::from_utf8_lossy(bytes).into_owned();
        let _ = callback.call1(&JsValue::NULL, &JsValue::from_str(&text));
    });

    match result {
        Ok(()) => String::new(),
        Err(errors) => format!("error:\n{}", errors.join("\n")),
    }
}
