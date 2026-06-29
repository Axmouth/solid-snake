// Runs programs off the main thread. The wasm call is synchronous, so a worker is what keeps the
// page responsive and lets output stream in: each print chunk is posted as it is produced. If a
// program traps the VM, the worker dies and the page spawns a fresh one.

import init, { run } from "./pkg/solid_snake_wasm.js";

const ready = init();

self.onmessage = async (event) => {
    await ready;
    const src = event.data.src;
    const error = run(src, (text) => self.postMessage({ type: "out", text }));
    self.postMessage({ type: "done", error });
};
