# File I/O

**Status: BUILT.** The `FileSystem` capability (`Real`/`Virtual`/`Denied`, denied by default) lives
on the executor, with the CLI wiring `Real` and tests seeding `Virtual`. The builtins are
`__file_read`, `__file_write`, and `file_exists`, declared in the prelude via `@intrinsic.builtin`
(the first new intrinsics bound through the decorator mechanism rather than compiler tables).
Failures use the recoverable-status convention with distinct codes (2 not found, 3 permission
denied, 4 other) that a shared prelude `io_error` helper maps to `Error` variants, so
`read_file`/`write_file` return `Result` and `file_exists` is total and binds directly under its
public name. `write_file` returns the byte count written. Whole-file only, as planned below.
Streaming and seeking wait for a real need and would join the socket handle table. Content stays
`String` for now (see the Bytes-versus-String assessment in `plans/ASSESSMENTS.md`).

The original plan follows.

Native builtins to read (and later write) files, so a program can serve a file and read a config.
Kept thin: the builtin layer does the syscall and returns bytes. Everything else is language code.
Depends on error handling (`plans/ERROR_HANDLING.md`) for the fallible-builtin convention, so a
missing or unreadable file returns `Err`, not a trap.

See `plans/IO_DESIGN.md` for the overall I/O architecture (thin syscall primitives, a swappable
capability backend, blocking-looking language types, and the concurrency-model survey). Files are the
deliberately-blocking case there: genuinely async file I/O needs io_uring, so file primitives stay
plain blocking and the async story is thread-pool offload, a future runtime concern.

Bytes are held in strings for now (a string is a length-prefixed byte block), which covers text files
and HTTP bodies. A dedicated bytes/buffer type is deferred until binary handling needs it.

## The builtin registration pattern (reference)

Adding a builtin end to end, from the existing `read_line`:

- VM (`solid-snake-vm/src`): add a `BuiltinFn` variant with an id in `opcodes.rs` (e.g. after
  `StrSubstring = 24`). Write a handler in `executor/interpreted/builtins.rs` (mirror
  `builtin_read_line`, `~558`) reading args from R1.. and writing R0. Wire it into the dispatch match
  (`builtins.rs:~21`). Adding any opcode/builtin means regenerating docs (`cargo run --bin docgen`)
  or the doc-sync tests fail.
- Compiler (`solid-snake-compiler/src`): add a `Builtin` variant (`intermediate_pass1.rs:~176`), then
  register it in `from_name` (`~216`), `name` (`~239`), arg-count (`~267`), return-type (`~290`), and
  map `Builtin -> BuiltinFn` in the `CallBuiltin` codegen arm (`bytecode_gen.rs`, the list around the
  R1.. argument builtins).
- I/O host layer: input already flows through `InputSource` (Stdin/Buffer/Forward/Empty) on the
  executor. Output through `OutputSink`. File I/O needs a filesystem capability on the executor,
  mirroring that design (see below), so tests can stub the filesystem and the WASM build can deny or
  virtualize it.

## Host filesystem layer

Add a `FileSystem` capability to `VmInterpretedExecutor`, mirroring `InputSource`:

- An enum/trait with at least `Real` (std::fs, native CLI), `Virtual(HashMap<String, Vec<u8>>)` (tests
  and WASM), and `Denied` (default for sandboxes). The CLI wires `Real`. Tests wire `Virtual` with
  seeded files. The WASM build wires `Denied` or a virtual FS, never real disk.
- Methods: `read(path) -> Result<Vec<u8>, FsError>` and later `write(path, bytes) -> Result<(),
  FsError>`. `FsError` distinguishes not-found, permission-denied, and other, so the prelude wrapper
  can map to the `Error` enum variants.

## Builtins (fallible)

Using the fallible-builtin convention (value in R0, success flag in R1. See
`plans/ERROR_HANDLING.md` Phase 6):

1. `__read_file(path: String)`: read the whole file into a fresh reference-counted string (the same
   headered heap layout `read_line` produces), set R0 to the string section and R1 to the success
   flag. On failure set R1 to a failure code distinguishing not-found vs permission vs other. Does not
   trap.
2. `__write_file(path: String, contents: String)`: write the bytes. R1 is the success flag. (Second
   step. Reading is enough to serve files.)
3. `__file_exists(path: String) -> Bool`: cheap, total (no failure), for existence checks.

## Prelude wrappers (the language surface)

```
def read_file(path: String) -> Result[String, Error]:
    # __read_file yields (flag, contents); map the flag to Ok/Err
    ...

def write_file(path: String, contents: String) -> Result[Void, Error]:
    ...

def file_exists(path: String) -> Bool:
    return __file_exists(path)
```

`read_file` maps the failure code to an `Error` variant (`NotFound`, `PermissionDenied`, or
`Invalid(msg)`), so callers `match` on it or use `?`.

## Steps

1. Add the `FileSystem` capability to the executor with `Real`/`Virtual`/`Denied`, a `read` method,
   and `FsError`. Wire `Real` in the CLI (`main.rs`), `Virtual` in the test harness, `Denied`/virtual
   in WASM.
2. Add `__read_file` and `__file_exists` builtins end to end (VM handler + dispatch, compiler
   `Builtin` registration + codegen), fallible ones using the convention. Regenerate opcode docs.
3. Add the prelude wrappers `read_file`/`file_exists` returning `Result`/`Bool`.
4. Add `__write_file` + `write_file` (after read works).
5. Tests (source-based, both fold modes, `Virtual` filesystem): read an existing file returns its
   contents as `Ok`. A missing file returns `Err(NotFound)` without trapping. `file_exists` true/false.
   Round-trip write then read.
6. Update `plans/WEB_SERVER_TARGET.md` (file I/O done) and `plans/BUILTINS.md` (the fallible ABI).

## Notes

- Keep the syscall surface minimal: read-whole-file and write-whole-file, not streaming, for the first
  target. Streaming/seek is deferred.
- The WASM build must never touch the real filesystem. It uses the virtual or denied capability, so
  the browser demo stays sandboxed.
