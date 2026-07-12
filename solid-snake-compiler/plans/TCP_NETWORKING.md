# TCP networking

Native builtins to listen on a port, accept a connection, read the request bytes, write the response
bytes, and close, so a synchronous single-connection HTTP server can run. Blocking, one connection at
a time to start; async, threads, and concurrency are out of scope for the first target. Depends on
error handling (`plans/ERROR_HANDLING.md`) so a closed or broken connection returns `Err` instead of
trapping, and reuses the builtin-registration and host-capability patterns from `plans/FILE_IO.md`.

## Handles

A socket (listener or connection) is an opaque integer handle held in an `Int` at the language level,
indexing a table of live sockets on the executor (like heap section indices). The language never sees
a raw fd; it holds a handle and passes it back to the socket builtins. Closing frees the table slot.

## Host networking layer

Add a `Network` capability to `VmInterpretedExecutor`, mirroring `FileSystem`:

- `Real` (std::net, native CLI), `Virtual`/`Loopback` (tests: an in-process pipe of scripted
  request/response bytes), and `Denied` (default; WASM has no sockets, so the browser build denies).
- A socket table `Vec<Option<SocketEntry>>` with listener and stream entries; handles are indices.
- Methods returning `Result<_, NetError>`: `listen(port)`, `accept(listener)`, `recv(stream, max)`,
  `send(stream, bytes)`, `close(handle)`. `NetError` distinguishes address-in-use, connection-reset,
  would-block, and other, for mapping to the `Error` enum.

## Builtins (fallible unless noted)

Using the fallible-builtin convention (value in R0, flag in R1):

1. `__tcp_listen(port: Int) -> handle`: bind and listen; R0 the listener handle, R1 the flag (fails on
   address-in-use / permission).
2. `__tcp_accept(listener: Int) -> handle`: block until a connection; R0 the connection handle.
3. `__tcp_recv(conn: Int, max: Int) -> String`: read up to `max` bytes into a fresh string; R0 the
   string (possibly empty on clean close), R1 the flag. Bytes live in a string as elsewhere.
4. `__tcp_send(conn: Int, data: String) -> Int`: write the string's bytes; R0 bytes written, R1 flag.
5. `__tcp_close(handle: Int)`: close and free the slot; total (no meaningful failure to surface).

## Prelude wrappers

```
fn tcp_listen(port: Int) -> Result[Socket, Error]: ...
fn accept(listener: Socket) -> Result[Connection, Error]: ...
fn recv(conn: Connection, max: Int) -> Result[String, Error]: ...
fn send(conn: Connection, data: String) -> Result[Int, Error]: ...
fn close(handle: Socket): ...
```

`Socket`/`Connection` can start as plain `Int` handles (a type alias) and become a small struct
wrapper later for type safety. Wrappers map the flag/code to `Ok`/`Err(Error...)`.

## Steps

1. Add the `Network` capability with `Real`/`Virtual`/`Denied`, the socket table, and `NetError`.
   Wire `Real` in the CLI, `Virtual` in tests, `Denied` in WASM.
2. Add the five `__tcp_*` builtins end to end (VM handlers + dispatch, compiler `Builtin` registration
   + codegen), fallible ones using the convention. Regenerate opcode docs.
3. Add the prelude wrappers returning `Result`.
4. Tests (source-based; `Virtual`/loopback network): a scripted request is accepted, `recv` returns
   its bytes, `send` writes a response, `close` frees the handle; a reset connection returns `Err`
   without trapping. Assert both fold modes.
5. Update `plans/WEB_SERVER_TARGET.md` (networking done).

## The end-to-end server (the payoff)

Once file I/O, networking, and error handling are in, the server is ordinary language code in a
sample program (not the prelude): `tcp_listen` a port, loop `accept`, `recv` the request, parse the
request line and headers with the string library, `match`/`?` over `read_file` for the path, build a
200 or 404 response with string concatenation and `str`, `send` it, `close`. Add it as
`examples/web_server.ss` with a `Virtual` network test driving one scripted request end to end.

## Notes

- Blocking and single-connection first. A simple accept loop handling one connection fully before the
  next is the target; concurrency is a later arc.
- WASM has no sockets: the browser build denies networking. The server example runs on the native CLI.
- Keep the syscall surface minimal (listen/accept/recv/send/close); no TLS, no keep-alive tuning, no
  non-blocking mode in the first pass.
