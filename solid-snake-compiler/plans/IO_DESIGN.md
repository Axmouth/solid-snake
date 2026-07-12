# I/O and concurrency design

This decides the shape of the I/O primitives and the concurrency model *before* writing file or
network builtins, because the choice is hard to change later and quietly dictates whether the language
can grow an async story without rewriting every caller. Meant to be read cold.

The reframe that makes the rest fall out: **"async" is not about `async`/`await`. It is about doing
I/O concurrently — serving many connections without a thread per connection.** `async`/`await` is one
*surface* for that, not the problem. So the design has two layers decided almost independently: the
**readiness substrate** (the primitive way the VM waits for I/O) and the **concurrency surface** (how
the language expresses "run these I/O tasks together").

## The readiness model (the core)

Every I/O operation resolves to one of two outcomes:

- **Ready(value)** — it completed now.
- **Pending** — it would block; it is not ready yet.

And there is exactly one primitive that ever *waits*: **`poll(handles, timeout)`**, which sleeps until
one of the given handles is ready (or the timeout elapses). Everything else is non-blocking and
returns immediately as Ready or Pending. In this VM the two outcomes are carried by the fallible-
builtin status convention (`plans/BUILTINS.md`): `__status()` returns `0` for Ready, `1` for Pending,
`2+` for a real error.

The whole point: **`poll` is the one thing a runtime is built around, and the runtime — not the I/O
op — decides what "Pending" means.** The op's contract (Ready/Pending, plus a handle you can poll) is
identical in every runtime; only the reaction to Pending differs:

- **Synchronous runtime:** on Pending, call `poll([this_handle], forever)` to wait for just this one,
  then retry. One task at a time, the thread parked in the kernel.
- **Asynchronous runtime:** on Pending, register the handle with a central poller and **yield the
  task**; the scheduler calls `poll([all parked handles], timeout)` once and resumes whichever tasks
  became ready. Many tasks, one parked thread.

Same Ready/Pending contract, same `poll` primitive; the only difference is wait-for-one versus
yield-to-scheduler. That single seam is where sync becomes async, and nothing above it changes.

## How blocking I/O actually works (so the substrate is grounded)

A blocking `read` on a socket is **not** a busy-wait. It is a `recv()` syscall; if no data is ready,
the kernel **deschedules the thread** (marks it waiting on that socket, off the run queue) and it uses
**zero CPU**; when a packet arrives the kernel wakes it. Blocking I/O is efficient *per operation* —
its only cost is that it ties up a whole thread per waiting op, which is why thread-per-connection
does not scale, and why async exists (not because blocking wastes CPU — it does not).

`poll(2)`/`epoll_wait(2)` is the *same kind of wait* — it parks the thread — but on a *set* of fds,
returning when any is ready. So one parked thread waits on thousands of sockets; then you do
non-blocking reads on the ready ones. That is the reactor, and it is why async scales.

Consequence for us: the "blocking" prelude loop below is **not busy-waiting**. `__poll` is
`epoll_wait`/`poll(2)` — it kernel-parks exactly like a blocking `recv` would, so the single-connection
server is as efficient as plain blocking sockets, already in the async-ready shape.

```
while true:
    let data = __tcp_recv(handle, max)   # non-blocking: Ready(data) or Pending
    if ready:    return data
    if pending:  __poll(handle, forever) # kernel-parks the thread, zero CPU, retry on wake
```

## Layered architecture

```
protocol libraries        HTTP Request/Response, routing, framing   (language code)
  |
blocking-looking API      Connection, Listener, File, Bytes         (language types)
  |
runtime seam              on Pending: wait-for-one (sync) | yield-to-scheduler (async)
  |
syscall primitives        non-blocking socket ops + poll; blocking file ops   (builtins)
```

Two principles hold regardless of the concurrency surface:

- **Thin primitives.** Builtins are the syscall boundary and nothing above it. If HTTP needs a new
  builtin, the primitive set was too high-level. For a web server the builtin surface is TCP + a byte
  buffer; HTTP is a library.
- **The language API is behind types, not raw handles.** User and library code talks to `Connection`,
  `Listener`, `File`, `Bytes` with methods, never a raw handle or `poll`. That boundary is what lets
  the runtime seam swap without touching callers.

## The substrate: non-blocking + poll (decided)

Sockets are non-blocking; `accept`/`recv`/`send` return Ready or Pending; one `poll(handles, timeout)`
reports readiness. Files are the **deliberate exception**: genuinely async file I/O needs io_uring
(Linux-only), so no one does it portably — even mature runtimes run file ops on a blocking thread
pool. File primitives are therefore plain blocking `open`/`read`/`write`/`close`, and the async-file
story is thread-pool offload, a runtime concern, not a primitive concern. We do not over-build files.

The syscall backend is a **swappable capability** on the executor (`Real` native / `Virtual` scripted
for tests / `Denied` for wasm), so tests and the browser build select a different implementation of
the same primitives.

## The surface: colorless, with a swappable backend

This is the open decision; all candidates sit on the same readiness substrate and differ only in
whether adding async **colors** functions (forces existing callers to change).

- **A. `async`/`await`** (Rust, JS) — colored, stackless. Cheap tasks and explicit suspension points,
  but `async` infects the whole call graph: shipping blocking `conn.read()` now and adding async later
  rewrites every caller and the HTTP library (`conn.read()` -> `await conn.read()`). The trap this doc
  exists to avoid.
- **B. Green threads** (Go, Erlang) — colorless, implicit, stackful. Blocking-looking code *is* the
  concurrent code (the runtime parks a task at its `poll` point and resumes it), so nothing is
  rewritten; the most invisible, python-like surface. Costs a scheduler plus stackful coroutines in
  the runtime (save/restore the VM frame stack per task); on a single-threaded VM the scheduling is
  only cooperative (park at I/O points), which is simpler.
- **C. I/O as a capability** (Zig's evolving direction) — colorless, explicit. I/O goes through an
  `Io` value passed in; concurrency (`spawn`/`await`) are methods on it; the same function works with
  any backend (blocking, thread-pool, event-loop) chosen by whoever supplies the `Io`. Lean runtime,
  excellent for tests and the wasm/native split, but threads an `io` parameter through I/O code.
- **D. Effects** (OCaml 5, Koka) — colorless and general (the scheduler is a handler), but a large,
  research-adjacent language feature far beyond the current type system. Noted, not proposed.
- **E. Thread-per-connection** — does not scale and wasm is single-threaded; rejected as the model
  (a native build may still use a small thread pool *under* the capability for file offload).

Constraints that prune the space: the VM is single-threaded and wasm has no threads or sockets, so
concurrency must degrade to cooperative single-thread scheduling and the browser must run through a
different backend — which favors a swappable backend regardless of surface. And "reliable python,
invisible plumbing, avoid coloring if we can be happy" pushes away from A and toward B/C.

**Recommendation: a B-style *surface* (invisible, blocking-looking, with a `spawn`) over a C-style
*swappable backend* at the VM boundary. Reject `async`/`await` for its coloring cost.** In practice
this means: Solid Snake code never sees an `io` value (B, ambient), while the swap points are the VM
`Network`/`FileSystem` capability (for real/test/wasm syscalls) and the `poll`/`spawn` runtime seam
(for sync-vs-async) — both invisible to language code. We can still expose an explicit handle later
(pass a scheduler to run a subtree under a different backend, for testing), but the default surface is
invisible. The concurrency *implementation* (the scheduler + coroutines) is deferred; the blocking
implementation built now is byte-for-byte forward-compatible.

## What it looks like in practice

### Builtins (Rust, in the VM) — thin, non-blocking, one syscall each

```
__tcp_listen(port) -> handle        # non-blocking listening socket, handle into a socket table
__tcp_accept(listener) -> handle    # Ready(conn handle) or Pending (no pending connection)
__tcp_recv(conn, max) -> String     # Ready(bytes) or Pending (no data)
__tcp_send(conn, data) -> Int       # Ready(count written) or Pending (not writable)
__tcp_close(handle)
__poll(handle, timeout) -> Int      # the only blocking call: kernel-park until ready / timeout
__file_read(path) -> String         # files stay blocking
__file_write(path, data) -> Int
```

The builtins have no concurrency awareness. Each does one non-blocking syscall through the swappable
`Network` capability and reports Ready/Pending via the status:

```rust
match executor.network.recv_nb(conn, max) {          // Real / Virtual / Denied
    Ok(bytes)       => { executor.last_status = 0; alloc_rc_string(bytes) -> R0 }   // Ready
    Err(WouldBlock) => { executor.last_status = 1; empty -> R0 }                    // Pending
    Err(other)      => { executor.last_status = other.code(); empty -> R0 }
}
```

### Prelude types (Solid Snake) — where blocking is synthesized (the seam)

```
type Connection:
    handle: Int

    fn read(self, max: Int) -> Result[String, Error]:
        while true:
            let data = __tcp_recv(self.handle, max)
            let s = __status()
            if s == 0:                        # Ready
                return Ok(data)
            if s == 1:                        # Pending
                __poll(self.handle, 0 - 1)    # <-- the runtime seam. today: kernel-park
            else:
                return Err(Invalid("recv"))

    fn write(self, data: String) -> Result[Int, Error]:
        ... same poll-then-send loop ...

    fn close(self):
        __tcp_close(self.handle)

type Listener:
    handle: Int
    fn accept(self) -> Result[Connection, Error]:
        while true:
            let h = __tcp_accept(self.handle)
            let s = __status()
            if s == 0: return Ok(Connection(h))
            if s == 1: __poll(self.handle, 0 - 1)
            else: return Err(Invalid("accept"))

fn listen(port: Int) -> Result[Listener, Error]:
    let h = __tcp_listen(port)
    if __status() == 0:
        return Ok(Listener(h))
    return Err(PermissionDenied)
```

### User code (a sample program, all language) — blocking-looking

```
fn handle(conn: Connection) -> Result[Int, Error]:
    let request = conn.read(4096)?          # blocking-looking; ? bails on error
    let response = build_response(request)  # pure string/Bytes work, no I/O primitives
    let n = conn.write(response)?
    conn.close()
    return Ok(n)

fn main():
    match listen(8080):
        case Ok(server):
            while true:
                match server.accept():
                    case Ok(conn): handle(conn)      # one connection at a time, today
                    case Err(e): print("accept failed")
        case Err(e): print("cannot bind")
```

HTTP parsing, `Request`/`Response`, and `Bytes` are ordinary types over `read`/`write` — no HTTP
builtins.

### What changes when async arrives

The builtins do not change. The `Connection`/`Listener` API does not change. `handle()` does not
change. Only two things move, both invisible to user code:

1. **The `__poll` seam** inside the prelude methods. Today `__poll` kernel-parks the whole VM. With a
   green-thread scheduler it becomes "yield *this* task; the scheduler polls *all* parked tasks'
   handles at once and resumes the ready one." Same call site, the C-style swap now at the scheduling
   level.
2. **One `spawn`,** and the server loop gains exactly one word:

```
                    case Ok(conn): spawn handle(conn)   # the only delta to go concurrent
```

`spawn` starts a green thread; `handle` runs unchanged, its `read`/`write` transparently parking on
I/O. That is the colorless win: `handle` was never rewritten, no function was colored, no `await` was
added.

## The wasm wrinkle

On native, `__poll` kernel-parks the thread — efficient. In the browser you **cannot block the main
thread** (it hangs the page) and there is no epoll — only the JS event loop — so "Pending" there must
mean "yield to the event loop," never "block." This is the one place a purely-blocking implementation
genuinely cannot exist, and a real reason the scheduler backend matters *eventually*. It does not
affect the web server, which is native-only (browsers do not do raw TCP; the wasm build denies
networking). But it is why the readiness model is the right foundation: the same Solid Snake code can
target both later — native parks, wasm yields — without the code knowing.

## Build now vs defer

Now (async-ready, no scheduler):
- The non-blocking socket primitives + `__poll`, and blocking file primitives, as builtins, fallible
  via the status convention.
- The swappable `Network`/`FileSystem` capability on the executor (`Real` / `Virtual` / `Denied`),
  mirroring the sketches in `FILE_IO.md` / `TCP_NETWORKING.md`.
- The blocking-looking `File`, `Connection`, `Listener`, and `Bytes` language types with `Result`
  methods, one connection at a time.
- An `examples/web_server.ss` on top, single-connection.

Deferred (additive, reuses the substrate; user code unchanged):
- The concurrency backend: a cooperative green-thread scheduler over `poll`, plus `spawn`. This is
  where B's implicit surface fully lands; nothing built now precludes it.
- A native thread pool under the capability for file offload.
- io_uring or platform-specific fast paths.

## Open questions for a follow-up pass

- Confirm the B-surface / C-backend recommendation, and whether any explicit `Io`/scheduler handle is
  exposed for testing subtrees.
- Green-thread implementation in this VM: stackful coroutines = save/restore the frame stack per task;
  cost and API of `spawn`.
- The `poll` handle-set passing shape (a small array of handles), and cancellation/timeouts.
- The `Bytes`/buffer type's shape (over `Array[Byte]`, or a dedicated growable byte buffer).

Everything under "build now" is safe regardless of those: it is blocking-looking code over a swappable
capability on a non-blocking readiness substrate, common to every candidate surface.
