# Medium-term target: a basic synchronous web server

The north star for the next arc is a program a user could reasonably write in Solid Snake: a basic,
synchronous (not async) HTTP server that can serve files from disk and read a config file. This doc
records what that target needs, so the language work has a concrete destination to aim at, and the
order the missing pieces are best built in. It is meant to be read cold.

## What the server needs, and where it stands

- HTTP request parsing (method, path, version, headers): string processing. **Missing** (this arc).
- Headers and config as key to value: string-keyed maps. **Done.**
- Building responses (status line, headers, body): string concatenation and `str`. **Done.**
- Reading a file to serve it, and reading a config file: file I/O. **Done** (`plans/FILE_IO.md`:
  handle-based streaming primitives under the Ready/Pending contract, `read_file`/`write_file` in
  the prelude, `file_exists`).
- Listening, accepting a connection, reading the request, writing the response: TCP networking.
  **Done** (`plans/TCP_NETWORKING.md`: `Listener`/`Connection` over the op-completion substrate,
  mio-backed real networking, scripted virtual networking for tests).
- Failing gracefully (404 for a missing file, 400 for a bad request) rather than trapping the VM:
  error handling. **Missing** (errors currently trap).
- Structs, functions, control flow, `print`: **Done.**

## Build order

1. **String processing. Done.** HTTP-parsing primitives and library: `byte_at`/`substring` native,
   plus prelude `char_at`, `str_to_int`, `starts_with`, `index_of`, `split`, and the `read_int`
   migration. `len(s)` already worked.
2. **Error handling (current thread).** Enums + `match` + `Result`/`Option` + `?`, so a missing file
   or malformed request produces a response rather than trapping. Sequenced first because file I/O and
   networking return `Result`. Detailed plan in `plans/ERROR_HANDLING.md`.
3. **File I/O.** Native builtins to read a file into a string (and later write), fallible via the
   error-handling convention. Detailed plan in `plans/FILE_IO.md`.
4. **Networking.** Native TCP builtins over a non-blocking + `poll` substrate, with a blocking-looking
   language API. Single-connection to start. Async-ready by construction. Detailed plan in
   `plans/TCP_NETWORKING.md`.

The overall I/O architecture and the concurrency-model decision (thin primitives, swappable capability
backend, colorless blocking-looking surface, `async`/`await` rejected for its coloring cost) are in
`plans/IO_DESIGN.md`, which should be read before building file or network code.

## Notes

- Bytes are held in strings for now (a string is a length-prefixed byte block). A dedicated bytes or
  buffer type may come later if binary handling needs it, but text plus raw byte access covers HTTP.
- Async, threads, and concurrent connections are explicitly out of scope for the first target.
- The native builtin layer stays thin (syscalls: I/O bytes, filesystem, sockets). Everything
  expressible in the language lives in the prelude or standard library.
