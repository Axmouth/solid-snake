// Runs programs off the main thread. The wasm call is synchronous, so a worker is what keeps the
// page responsive and lets output stream in: each print chunk is posted as it is produced. If a
// program traps the VM, the worker dies and the page spawns a fresh one.
//
// The `?v=` on this worker's own URL is forwarded to the bindings and wasm so a rebuilt module is
// never served stale from the browser cache.

const version = new URLSearchParams(self.location.search).get("v") || "";
const suffix = version ? "?v=" + version : "";

const ready = import("./pkg/solid_snake_wasm.js" + suffix).then((mod) =>
    mod
        .default({
            module_or_path: new URL("./pkg/solid_snake_wasm_bg.wasm" + suffix, import.meta.url),
        })
        .then(() => mod),
);

self.onmessage = async (event) => {
    const mod = await ready;
    const src = event.data.src;
    const error = mod.run(src, (text) => self.postMessage({ type: "out", text }));
    self.postMessage({ type: "done", error });
};
