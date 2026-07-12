# Medium-term target: a basic synchronous web server

The north star for the next arc is a program a user could reasonably write in Solid Snake: a basic,
synchronous (not async) HTTP server that can serve files from disk and read a config file. This doc
records what that target needs, so the language work has a concrete destination to aim at, and the
order the missing pieces are best built in. It is meant to be read cold.

## What the server needs, and where it stands

- HTTP request parsing (method, path, version, headers): string processing. **Missing** (this arc).
- Headers and config as key to value: string-keyed maps. **Done.**
- Building responses (status line, headers, body): string concatenation and `str`. **Done.**
- Reading a file to serve it, and reading a config file: file I/O. **Missing.**
- Listening, accepting a connection, reading the request, writing the response: TCP networking.
  **Missing.**
- Failing gracefully (404 for a missing file, 400 for a bad request) rather than trapping the VM:
  error handling. **Missing** (errors currently trap).
- Structs, functions, control flow, `print`: **Done.**

## Build order

1. **String processing (this thread).** The core of HTTP parsing, and the most reusable gap. Pure
   language and VM work, no OS syscalls. Also completes the deferred `read_int` migration.
   - Native primitives (thin): `byte_at(s, i) -> Int` (the byte at an index, bounds checked) and
     `substring(s, start, end) -> String` (an allocated slice). `len(s)` already works, since a
     string's byte length shares the array length-header offset.
   - In the language (prelude), over those primitives: `char_at(s, i) -> String`,
     `str_to_int(s) -> Int`, `starts_with`, `index_of`, `split(s, sep) -> List[String]`, `trim`.
   - Migrate `read_int` to a prelude function, `read_int() -> Int: return str_to_int(read_line())`.
2. **File I/O.** Native builtins to open and read a file into a string (and later write). The syscall
   layer for the filesystem, kept thin. Enough to read a config file and serve a file's bytes.
3. **Networking.** Native TCP builtins: listen on a port, accept a connection (blocking), read the
   request bytes, write the response bytes, close. Synchronous and one connection at a time to start.
4. **Error handling.** So a missing file or malformed request produces a response rather than trapping
   the VM. This is a parallel design track (a `Result`/`Option` type, or a recoverable trap), scoped
   separately; see `solid-snake-vm/plans/ERRORHANDLING.md`.

## Notes

- Bytes are held in strings for now (a string is a length-prefixed byte block). A dedicated bytes or
  buffer type may come later if binary handling needs it, but text plus raw byte access covers HTTP.
- Async, threads, and concurrent connections are explicitly out of scope for the first target.
- The native builtin layer stays thin (syscalls: I/O bytes, filesystem, sockets); everything
  expressible in the language lives in the prelude or standard library.
