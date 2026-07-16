# TCP networking

**Status: BUILT.** Sockets are the second client of the I/O substrate: `Listener` and `Connection`
resources live in the generation-tagged handle table, and `__tcp_listen`/`__tcp_accept`/
`__tcp_recv`/`__tcp_send`/`__tcp_close` follow the op-completion contract (complete immediately, or
Pending with an op to wait on and fetch). The `Network` capability is `Real` (non-blocking sockets
over a persistent mio poller, registered at creation, deregistered at close), `Virtual` (scripted
connections with captured sends, for tests), and `Denied` (the default, and all wasm ever has).
`__poll` gained its real waiting: advance every op, park on the poller until a socket event or the
deadline, repeat. The prelude has `Connection`/`Listener`/`listen` over the `wait_op` seam, string
literals gained escape decoding (`\r\n`) since HTTP needs CRLF, and `examples/web_server.ss` is
the payoff: a single-connection file server, verified against a live `curl` (200 with correct
Content-Length, 404 for a missing file) and covered by a scripted end-to-end test asserting the
exact bytes sent. The plan below predates the op contract and the shared handle table; where they
disagree, the code and `plans/IO_DESIGN.md` are the truth.

The original plan follows.

Native builtins for the socket syscall boundary, so a single-connection HTTP server can run today and
a concurrent one can be built later without changing the primitives. **Read `plans/IO_DESIGN.md`
first**. It settles the substrate this doc follows: sockets are non-blocking with a `poll` readiness
primitive, "blocking" is a thin language layer, and the concurrency surface stays colorless (no
function coloring) so callers are unchanged when async arrives. Depends on error handling
(`plans/ERROR_HANDLING.md`) so a closed or broken connection returns `Err` instead of trapping, and
reuses the builtin-registration and capability patterns from `plans/FILE_IO.md`.

## Handles

A socket (listener or connection) is an opaque integer handle held in an `Int` at the language level,
indexing a table of live sockets on the executor (like heap section indices). The language never sees
a raw fd. User and library code holds a `Connection`/`Listener` type, not the handle or `poll`.

## Host networking capability

Add a `Network` capability to `VmInterpretedExecutor`, mirroring `FileSystem`, so tests and WASM swap
the backend (the swappable-backend point from `IO_DESIGN.md`):

- `Real` (std::net, native CLI, sockets set non-blocking), `Virtual`/`Loopback` (tests: an in-process
  pipe of scripted request/response bytes), and `Denied` (default. WASM has no sockets, so the browser
  build denies).
- A socket table `Vec<Option<SocketEntry>>` with listener and stream entries. Handles are indices.
- Methods returning `Result<_, NetError>` where a not-ready operation yields a distinct **would-block**
  outcome rather than blocking: `listen(port)`, `accept_nb(listener)`, `recv_nb(stream, max)`,
  `send_nb(stream, bytes)`, `close(handle)`, and `poll(handles, timeout)`. `NetError` distinguishes
  address-in-use, connection-reset, would-block, and other, for mapping to the `Error` enum.

## Builtins (the non-blocking substrate)

Using the fallible-builtin convention (status register + `__status()`, see `plans/BUILTINS.md`):

1. `__tcp_listen(port: Int) -> handle`: bind and listen (non-blocking). Status fails on
   address-in-use / permission.
2. `__tcp_accept(listener: Int) -> handle`: accept a pending connection without blocking. A distinct
   would-block status when none is pending.
3. `__tcp_recv(conn: Int, max: Int) -> String`: read up to `max` bytes into a fresh string without
   blocking. Empty on clean close, would-block status when no data is ready.
4. `__tcp_send(conn: Int, data: String) -> Int`: write bytes without blocking. Returns bytes written,
   would-block status when the socket is not writable.
5. `__tcp_close(handle: Int)`: close and free the slot. Total.
6. `__poll(handles: ..., timeout: Int) -> ready`: block until one of the handles is ready or the
   timeout elapses. The single readiness primitive. The only place execution waits. Shared by files'
   readiness later if needed. (Handle-list passing shape: TBD, likely a small array.)

Blocking behavior is *not* a builtin: a blocking `accept`/`recv`/`send` is a language wrapper that
loops `poll` then the non-blocking op. A future concurrency backend replaces that loop with a
scheduler over the same `poll`.

## Prelude wrappers

```
def tcp_listen(port: Int) -> Result[Socket, Error]: ...
def accept(listener: Socket) -> Result[Connection, Error]: ...
def recv(conn: Connection, max: Int) -> Result[String, Error]: ...
def send(conn: Connection, data: String) -> Result[Int, Error]: ...
def close(handle: Socket): ...
```

`Socket`/`Connection` can start as plain `Int` handles (a type alias) and become a small struct
wrapper later for type safety. Wrappers map the flag/code to `Ok`/`Err(Error...)`.

## Steps

1. Add the `Network` capability with `Real`/`Virtual`/`Denied`, the socket table, and `NetError`.
   Wire `Real` in the CLI, `Virtual` in tests, `Denied` in WASM.
2. Add the five `__tcp_*` builtins end to end (VM handlers + dispatch, compiler `Builtin` registration
   + codegen), fallible ones using the convention. Regenerate opcode docs.
3. Add the prelude wrappers returning `Result`.
4. Tests (source-based. `Virtual`/loopback network): a scripted request is accepted, `recv` returns
   its bytes, `send` writes a response, `close` frees the handle. A reset connection returns `Err`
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
  next is the target. Concurrency is a later arc.
- WASM has no sockets: the browser build denies networking. The server example runs on the native CLI.
- Keep the syscall surface minimal (listen/accept/recv/send/close). No TLS, no keep-alive tuning, no
  non-blocking mode in the first pass.
