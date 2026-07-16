# File I/O

**Status: BUILT on the corrected contract.** The generation-tagged handle table lives on the
executor (`handles.rs`), the primitives are handle-based `__file_open`/`__file_read`/`__file_write`/
`__file_close` plus the shared `__poll` and the total `file_exists`, all declared in the prelude via
`@intrinsic.builtin`. Read and write follow the Ready/Pending contract; the v1 backends complete
inline and never emit Pending, which the contract permits. The prelude holds `File` with the
`wait_ready` retry loop, `open_file`/`create_file`, and `read_file`/`write_file` as ordinary language
code over the streaming primitives. Stale and forged handles fail as recoverable errors through the
generation check, verified by tests, and tests assert the handle table ends programs empty.

Building this surfaced and fixed two latent compiler bugs (`plans/KNOWN_BUGS.md`): assignments
inside match arms within loops did not register as loop writes, so constant folding folded loop
conditions into constants and compiled infinite loops, and reference-typed locals were never
released on `return` paths (only parameters were), leaking once any function held a reference local
at a return. Statement calls to functions returning nothing also lowered incorrectly and now work.

History: a first version shipped whole-file `__file_read`/`__file_write` builtins that completed
synchronously inside one builtin call. That contract was wrong by this project's own design: a
builtin is one instruction, so a blocking builtin stalls the whole VM, not the calling task, and no
future runtime could fix that from outside. It also made whole-file convenience a primitive,
violating the thin-primitives rule. It was reverted rather than kept, and the corrected design below
was built instead.

## The corrected contract

Files use the same semantic contract as sockets. There is one substrate, and files and sockets are
two clients of it:

- `__file_open(path, mode) -> handle`, fallible via the status convention.
- `__file_read(handle, max)`, completing with bytes, or Pending with an op materialized.
- `__file_write(handle, data)`, completing with a count, or Pending likewise.
- `__file_close(handle)`.
- The op-completion trio: `__last_op()` reads the op handle a Pending call materialized,
  `__poll(ops, timeout)` waits for a completion, and `__op_result_str`/`__op_result_int` consume a
  completed op's buffered result exactly once.
- The generation-tagged handle table from `plans/IO_DESIGN.md`, common with TCP, holding resources
  and ops under distinct kinds.

The scripted `Virtual` backend can pend each read a configured number of times before completing,
so the full op path (Pending, `__last_op`, `__poll`, fetch) is exercised by tests today, long
before a real async backend exists. `pending_read_completes_through_op_path` is that test.

The v1 native backend never actually emits Pending for files: it completes the operation inline,
blocking the thread, and reports Ready. That is honest because the *contract* permits Pending and no
caller may assume Ready. A later thread-pool or io_uring backend makes Pending real (submit on the
call, complete through `poll`) without changing one line above the capability. Blocking never lives
in the contract, only in the current backend.

Readiness does not exist for regular files at the OS level (`poll(2)` reports a regular file always
ready), which is exactly why the backend for files is completion-shaped internally. The semantic
Ready/Pending contract accommodates that, as recorded in `plans/IO_DESIGN.md`.

## The language surface (prelude, ordinary code)

A `File` type over the handle, whose methods loop on the `wait_ready` seam exactly like
`Connection.read` in the I/O design:

```
type File:
    handle: Int

    def read(self, max: Int) -> Result[String, Error]: ...
    def write(self, data: String) -> Result[Int, Error]: ...
    def close(self): ...

def open(path: String) -> Result[File, Error]: ...

# Whole-file convenience is language code over the streaming primitives, not a primitive.
def read_file(path: String) -> Result[String, Error]:
    # open, read to end, close, propagating errors
    ...

def write_file(path: String, contents: String) -> Result[Int, Error]: ...

def file_exists(path: String) -> Bool: ...
```

`read_file` maps status codes to `Error` variants through a shared `io_error` helper that the
network wrappers reuse. All builtins are declared in the prelude with `@intrinsic.builtin`.

## Sequencing

The substrate comes first, then files ride it:

1. The generation-tagged handle table and `__poll` on the executor (shared with TCP).
2. The `FileSystem` capability returning handle-based operations with the corrected contract.
3. File builtins, prelude `File` type, whole-file wrappers.
4. Tests on the `Virtual` backend, source-based, both fold modes: read existing, missing file to
   `Err(NotFound)`, write round-trip, `file_exists`, denied default to `Err(PermissionDenied)`, and
   a leak check over repeated reads.
5. The `Delete` finalizer on `File` can close a dropped handle once finalizers and handles meet, so
   forgotten closes do not leak OS resources.

Cleanup (close on a stale generation, read on a closed handle) fails as a recoverable error through
the handle table's generation check, never as a trap.

## Notes

- Bytes are held in strings for now (a string is a length-prefixed byte block). The
  Bytes-versus-String separation is assessed in `plans/ASSESSMENTS.md`.
- The wasm build keeps `Denied` or a virtual filesystem, never real disk.
- Seeking and metadata (size, mtime) are deferred until something needs them, but they join the
  same handle-based surface when they come.
