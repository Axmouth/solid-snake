# I/O and concurrency design

The purpose of this doc is to decide the shape of the I/O primitives and the concurrency model
*before* writing file or network builtins, because that choice is hard to change later and quietly
dictates whether the language can grow an async story without rewriting every caller. It is meant to
be read cold.

The core realization: **"async" is not really about `async`/`await`. It is about doing I/O
concurrently — serving many connections without a thread per connection.** That is the real problem.
`async`/`await` is one *surface* for it, not the problem itself. So the design question splits cleanly
into two layers that can be decided somewhat independently:

1. **The syscall substrate** — the primitive operations the VM exposes.
2. **The concurrency surface** — how the language expresses "do these I/O tasks concurrently".

## Layered architecture (the settled shape)

```
protocol libraries        HTTP Request/Response, routing, framing   (language code)
  |
blocking-looking API      Connection, Listener, File, Bytes         (language types)
  |
I/O capability / backend  a swappable implementation (test, native, wasm, later async)
  |
syscall primitives        non-blocking socket ops + poll; blocking file ops   (builtins)
```

Two principles hold regardless of the concurrency choice:

- **Thin primitives.** Builtins are the syscall boundary and nothing above it: TCP `listen`/`accept`/
  `read`/`write`/`close`, file `open`/`read`/`write`/`close`, a raw byte buffer. HTTP, framing, and
  the `Request`/`Response`/`Bytes` types are ordinary language code. If HTTP needs a new builtin, the
  primitive set was too high-level.
- **The language API is behind types, not raw fds.** User and library code talks to `Connection`,
  `Listener`, `File`, `Bytes` with methods, never a raw integer fd or the `poll` primitive. That
  boundary is what lets the backend swap without touching callers.

## The substrate: non-blocking + poll (decided)

Sockets are **non-blocking**. `accept`/`read`/`write` return a distinct **would-block** result (not a
trap, not a hidden wait), and one `poll(handles, timeout) -> ready` primitive reports readiness. This
is the epoll/kqueue model and is the substrate *every* async runtime is built on.

- "Blocking" is then a thin language layer: `read()` = `poll([h]); read_nb(h)`. A one-connection-at-a-
  time server uses this today.
- A concurrent backend later reuses the exact same primitives: it polls the handles of all parked
  tasks and resumes the ready ones. **The syscall surface never changes** when concurrency arrives;
  only the thing sitting above `poll` does.

**Files are the deliberate exception.** Genuinely async file I/O needs io_uring (Linux-only), so no
one does it portably — even mature async runtimes run file ops on a blocking thread pool. File
primitives are therefore plain blocking `open`/`read`/`write`/`close`, and the "async file" story is
thread-pool offload, a runtime concern, not a primitive concern. We do not over-build files.

## The surface: the open decision

This is where the real weighing is. All of these sit on the same non-blocking + poll substrate; they
differ in how the *language* expresses concurrency, and specifically in whether they suffer the
**function-coloring** problem (does adding async force existing callers to change?).

### A. `async`/`await` (Rust, JavaScript, C#) — colored, stackless

Functions are marked `async`, return futures, and callers `await`. The compiler rewrites an async
function into a state machine; an executor drives the futures.

- Strong: no per-task stack (stackless, cheap to have millions of tasks); explicit suspension points
  (you can see where you yield and where cancellation can happen); no runtime-managed growable stacks.
- Weak: **coloring.** `async` infects the whole call graph; a sync function cannot call an async one
  without becoming async. Shipping blocking `conn.read()` now and adding async later **rewrites every
  caller and the entire HTTP library** (`conn.read()` -> `await conn.read()`). The ecosystem splits
  into sync and async versions of everything. The compiler machinery (state-machine transform,
  self-referential/`Pin`-like concerns) is heavy. This is the trap this doc exists to avoid.

### B. Green threads / goroutines (Go, Erlang) — colorless, implicit, stackful

Every function may block; a runtime scheduler multiplexes tasks onto the (here single) OS thread, and
a blocking I/O call transparently parks the task while a netpoller (`poll`) resumes it when ready.

- Strong: **colorless** — blocking-looking code *is* the concurrent code, so nothing is rewritten
  when async arrives; the most "invisible"/python-like surface; a single `spawn` to start a task.
  Fits the language's invisible-plumbing philosophy.
- Weak: needs a **scheduler plus stackful coroutines** baked into the runtime (save/restore the VM's
  frame stack per task, growable stacks). That is a real runtime feature, though on a single-threaded
  VM the scheduling is only cooperative (park at I/O points), which is simpler. Some overhead per
  task (a stack); preemption of CPU-bound tasks is a known hard part (we can start cooperative-only).

### C. I/O as a capability parameter (Zig's evolving direction) — colorless, explicit

Rather than coloring functions, I/O goes through an `Io` interface value that is passed in, and
concurrency (`async`/`await`, or a `spawn`) becomes *methods on that value*. The same function works
with any backend — blocking, thread-pool, event-loop, io_uring — chosen by whoever supplies the `Io`.
(Zig removed its original colored async around 0.11 and is rebuilding it around exactly this
pass-the-`Io` idea; treat the specifics as a direction, not a fixed spec.)

- Strong: **colorless and backend-agnostic** — no `async` keyword on functions, and the concurrency
  implementation is a swappable value, not baked into the language runtime. Excellent for testing
  (inject a scripted `Io`) and for the WASM-vs-native split (WASM has no sockets, so it gets a
  different `Io`). The runtime stays lean.
- Weak: the `Io` value has to be **threaded through** every function that does I/O — explicit
  dependency injection, some boilerplate. Less "invisible" than green threads, though more honest.

### D. Algebraic effects / effect handlers (OCaml 5, Koka) — colorless, powerful

I/O is an *effect*; a handler (the scheduler) interprets it. Colorless and very general (the same
code runs under different handlers).

- Strong: the most flexible; the scheduler is just a handler; colorless.
- Weak: a large, research-adjacent language feature (typed effects, delimited continuations) far
  beyond the current type system; overkill for a first async story. Noted for completeness, not
  proposed now.

### E. Thread-per-connection (blocking + OS threads)

Simple, but does not scale (a stack per connection) and the WASM target is single-threaded, so it is
not a viable concurrency answer here. Rejected as the model, though a native build may still use a
small thread pool *under* a capability backend (e.g. for files).

## Analysis for this language

Fixed constraints that prune the space:

- **Single-threaded VM, and WASM has no threads or sockets at all.** Whatever we pick must degrade to
  cooperative scheduling on one thread, and the browser build must run everything through a different
  I/O backend (or deny it). This strongly favors a **swappable backend** (C's key idea) regardless of
  the surface, and it means the concurrency is cooperative, which simplifies B and C.
- **"Reliable python", invisible memory management, avoid coloring "if we can be happy".** This
  pushes away from A (coloring is the opposite of invisible) and toward B or C.
- **Keep the runtime lean and shippable in stages.** The scheduler/coroutines are the expensive part;
  we want to *not build them yet* while *not precluding them*.

The synthesis these constraints point to:

- **Substrate:** non-blocking sockets + `poll`, blocking files. (Decided above.)
- **Backend is a swappable capability** (from C / the host-capability idea already in FILE_IO.md and
  TCP_NETWORKING.md): a value that provides the I/O operations, selected per environment (native,
  virtual/test, wasm-denied, and later an async scheduler backend). This is what makes tests and WASM
  work and keeps the async decision reversible.
- **Surface:** a **colorless, blocking-looking API** (`Connection`/`Listener`/`File` methods returning
  `Result`). Whether that is delivered as green threads (B, implicit) or a threaded `Io` capability
  (C, explicit) is the remaining choice — but *both* keep callers unchanged when async arrives, so
  either is safe to build a blocking implementation against **now**.
- **Concurrency implementation is deferred.** Today: one connection at a time, blocking wrapper over
  poll+read_nb. The scheduler (green threads) or the async `Io` backend is a later, additive step that
  reuses the substrate.

Recommendation: **aim the surface at colorless (B or C), reject `async`/`await` (A) for its coloring
cost, and build the blocking implementation now behind swappable-capability types.** The choice
between B (implicit green threads) and C (explicit `Io` capability) does not have to be made to start:
a blocking `Connection.read()` looks identical under both. Lean B for maximum invisibility if we are
willing to invest in a scheduler later; lean C if we prefer a lean runtime and explicit, testable
injection. My mild lean is **C for the backend mechanism (swappable, testable, wasm-friendly) with a
B-flavored implicit/ambient default so ordinary code does not thread `io` by hand** — i.e. capability
under the hood, invisible on the surface.

## What to build now vs defer

Now (async-ready, no scheduler):
- The non-blocking socket primitives + `poll`, and blocking file primitives, as builtins, fallible
  via the status convention (`plans/BUILTINS.md`).
- The swappable I/O capability on the executor (native / virtual-test / wasm-denied), mirroring the
  `FileSystem`/`Network` capabilities already sketched in `FILE_IO.md` / `TCP_NETWORKING.md`.
- The blocking-looking `File`, `Connection`, `Listener`, and `Bytes` language types with `Result`
  methods, one connection at a time.
- An `examples/web_server.ss` on top, single-connection.

Deferred (additive, reuses the substrate):
- The concurrency backend: a cooperative green-thread scheduler (B) or an async `Io` backend (C),
  plus a `spawn`. This is where the surface decision fully lands; nothing built now precludes it.
- A native thread pool under the capability for file offload.
- io_uring or platform-specific fast paths.

## Open questions for a follow-up pass

- B vs C for the eventual concurrency backend (implicit scheduler vs explicit/ambient capability).
- Whether the I/O capability is threaded explicitly, ambient/dynamically-scoped, or global-per-VM.
- The `Bytes`/buffer type's exact shape (over `Array[Byte]`, or a dedicated growable byte buffer).
- Cancellation and timeouts (poll already takes a timeout; task cancellation waits on the scheduler).

Until those are decided, everything under "build now" is safe: it is blocking-looking code over a
swappable capability on a non-blocking substrate, which is common to every candidate surface.
