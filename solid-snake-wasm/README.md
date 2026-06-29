# Solid Snake web demo (WASM)

Compiles and runs Solid Snake programs entirely in the browser. The compiler and VM build to
`wasm32-unknown-unknown`; the page edits source, runs it, and shows the captured output on a CRT
display.

## One-time setup

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.126   # match the wasm-bindgen crate version
```

## Build and serve

```sh
./solid-snake-wasm/build.sh
(cd solid-snake-wasm/web && python3 -m http.server 8080)
# open http://localhost:8080
```

`build.sh` compiles the cdylib and runs `wasm-bindgen --target web` into `web/pkg/` (gitignored).
A static server is required because ES module imports and wasm fetch do not work over `file://`.

After rebuilding, hard-refresh the page (Shift+Reload). Browsers cache the generated `.js`/`.wasm`
aggressively, so a plain reload can keep running a stale binding.

## How it works

`src/lib.rs` is one wasm-bindgen function, `run(src) -> String`, calling
`solid_snake_compiler::runner::run_to_string`. Program output is captured through the VM's
`OutputSink::Buffer` and returned as text; compile or runtime errors come back as text prefixed
with `error:`. wasm-bindgen generates the JS glue, so there is no manual memory marshaling.

For streaming output (incremental display of long runs) rather than a single returned string, wire
the VM's `OutputSink::Forward` callback to a JS function instead of `Buffer`.
