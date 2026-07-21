# I/O and concurrency design

This decides the shape of the I/O primitives and the concurrency model *before* writing file or
network builtins, because the choice is hard to change later and quietly dictates whether the language
can grow an async story without rewriting every caller. Meant to be read cold.

The reframe that makes the rest fall out: **"async" is not about `async`/`await`. It is about doing
I/O concurrently, serving many connections without a thread per connection.** `async`/`await` is one
*surface* for that, not the problem. So the design has two layers decided almost independently: the
**readiness substrate** (the primitive way the VM waits for I/O) and the **concurrency surface** (how
the language expresses "run these I/O tasks together").

## The completion model (the core)

Every I/O call resolves to one of two outcomes:

- **Ready(value)**: it completed now, the value is the result.
- **Pending**: it did not complete now. The call materializes an **op handle** (one operation in
  flight, readable through `__last_op()`), to be waited on and then fetched.

There is exactly one primitive that ever *waits*: **`poll(ops, timeout)`**, which sleeps until one
of the given ops completes (or the timeout elapses), and one fetch (`__op_result_str` /
`__op_result_int`) that consumes a completed op's buffered result exactly once. Everything else
returns immediately. The outcomes ride the fallible-builtin status convention
(`plans/BUILTINS.md`): `__status()` returns `0` for Ready, `1` for Pending, `2+` for a real error.

Ops are distinct from resources, deliberately: a `File` or `Connection` handle is long-lived and
names a thing, an op handle is one operation against that thing and lives from Pending to fetch.
This is libuv's split between handles and requests, and it is what io_uring and IOCP speak
natively. It also removes two problems the resource-readiness alternative has: files stop being a
fiction (OS readiness does not exist for regular files, but a file read op completing is fully
real), and two tasks waiting on the same resource stop being ambiguous, since each parks on its own
op.

The whole point: **`poll` is the one thing a runtime is built around, and the runtime, not the I/O
op, decides what "Pending" means.** The op's contract (Ready/Pending, plus a handle you can poll) is
identical in every runtime. Only the reaction to Pending differs:

- **Synchronous runtime:** on Pending, call `poll([this_op], forever)` to wait for just this one,
  then fetch its result. One task at a time, the thread parked in the kernel.
- **Asynchronous runtime:** on Pending, park the task on its op and **yield**. The scheduler calls
  `poll([all parked ops], timeout)` once and resumes whichever tasks' ops completed. Many tasks,
  one parked thread.

Same Ready/Pending contract, same `poll` primitive. The only difference is wait-for-one versus
yield-to-scheduler. That single seam is where sync becomes async, and nothing above it changes.

## How blocking I/O actually works (so the substrate is grounded)

A blocking `read` on a socket is **not** a busy-wait. It is a `recv()` syscall. If no data is ready,
the kernel **deschedules the thread** (marks it waiting on that socket, off the run queue) and it uses
**zero CPU**. When a packet arrives the kernel wakes it. Blocking I/O is efficient *per operation*.
Its only cost is that it ties up a whole thread per waiting op, which is why thread-per-connection
does not scale, and why async exists (not because blocking wastes CPU, which it does not).

`poll(2)`/`epoll_wait(2)` is the *same kind of wait* (it parks the thread) but on a *set* of fds,
returning when any is ready. So one parked thread waits on thousands of sockets. Then you do
non-blocking reads on the ready ones. That is the reactor, and it is why async scales.

Consequence for us: the "blocking" prelude loop below is **not busy-waiting**. `__poll` is
`epoll_wait`/`poll(2)`. It kernel-parks exactly like a blocking `recv` would, so the single-connection
server is as efficient as plain blocking sockets, already in the async-ready shape.

```
let data = __tcp_recv(handle, max)      # Ready(data), or Pending with an op materialized
if pending:
    let op = __last_op()
    __poll([op], forever)               # kernel-parks the thread, zero CPU
    data = __op_result_str(op)          # fetch the completed result exactly once
```

## Layered architecture

```
protocol libraries        HTTP Request/Response, routing, framing   (language code)
  |
blocking-looking API      Connection, Listener, File, Bytes         (language types)
  |
runtime seam              on Pending: wait-for-one (sync) | yield-to-scheduler (async)
  |
syscall primitives        non-blocking socket and file ops + poll             (builtins)
```

Two principles hold regardless of the concurrency surface:

- **Thin primitives.** Builtins are the syscall boundary and nothing above it. If HTTP needs a new
  builtin, the primitive set was too high-level. For a web server the builtin surface is TCP + a byte
  buffer. HTTP is a library.
- **The language API is behind types, not raw handles.** User and library code talks to `Connection`,
  `Listener`, `File`, `Bytes` with methods, never a raw handle or `poll`. That boundary is what lets
  the runtime seam swap without touching callers.

## The substrate: non-blocking + poll (decided)

Sockets are non-blocking. `accept`/`recv`/`send` complete immediately or report Pending with an op
materialized. One `poll(ops, timeout)` waits for completions. Files share the **same semantic contract**, with one difference below the
capability: OS-level readiness does not exist for regular files (`poll(2)` reports them always
ready), so a file backend that ever wants real Pending must be completion-shaped internally (a
thread pool or io_uring, the same bridge described for IOCP later in this doc). The v1 native
backend simply completes file operations inline and always reports Ready, which the contract
permits since no caller may assume Ready. What is banned is a synchronous-completion *contract*: an
operation that promises to finish inside one builtin call can never be made task-blocking by any
future runtime, because a builtin is one instruction and blocking inside it stalls the whole VM.
Blocking may live in a backend, never in a contract. A first version of file I/O violated this and
was reverted (`plans/FILE_IO.md`).

The syscall backend is a **swappable capability** on the executor (`Real` native / `Virtual` scripted
for tests / `Denied` for wasm), so tests and the browser build select a different implementation of
the same primitives.

## The surface: colorless, with a swappable backend

This is the open decision. All candidates sit on the same readiness substrate and differ only in
whether adding async **colors** functions (forces existing callers to change).

- **A. `async`/`await`** (Rust, JS): colored, stackless. Cheap tasks and explicit suspension points,
  but `async` infects the whole call graph: shipping blocking `conn.read()` now and adding async later
  rewrites every caller and the HTTP library (`conn.read()` -> `await conn.read()`). The trap this doc
  exists to avoid.
- **B. Green threads** (Go, Erlang): colorless, implicit, stackful. Blocking-looking code *is* the
  concurrent code (the runtime parks a task at its `poll` point and resumes it), so nothing is
  rewritten. The most invisible, python-like surface. Costs a scheduler plus stackful coroutines in
  the runtime (save/restore the VM frame stack per task). On a single-threaded VM the scheduling is
  only cooperative (park at I/O points), which is simpler.
- **C. I/O as a capability** (Zig's evolving direction): colorless, explicit. I/O goes through an
  `Io` value passed in. Concurrency (`spawn`/`await`) are methods on it. The same function works with
  any backend (blocking, thread-pool, event-loop) chosen by whoever supplies the `Io`. Lean runtime,
  excellent for tests and the wasm/native split, but threads an `io` parameter through I/O code.
- **D. Effects** (OCaml 5, Koka): colorless and general (the scheduler is a handler), but a large,
  research-adjacent language feature far beyond the current type system. Noted, not proposed.
- **E. Thread-per-connection**: does not scale and wasm is single-threaded. Rejected as the model
  (a native build may still use a small thread pool *under* the capability for file offload).

Constraints that prune the space: the VM is single-threaded and wasm has no threads or sockets, so
concurrency must degrade to cooperative single-thread scheduling and the browser must run through a
different backend, which favors a swappable backend regardless of surface. And "reliable python,
invisible plumbing, avoid coloring if we can be happy" pushes away from A and toward B/C.

**Recommendation: a B-style *surface* (invisible, blocking-looking, with a `spawn`) over a C-style
*swappable backend* at the VM boundary. Reject `async`/`await` for its coloring cost.** In practice
this means: Solid Snake code never sees an `io` value (B, ambient), while the swap points are the VM
`Network`/`FileSystem` capability (for real/test/wasm syscalls) and the `poll`/`spawn` runtime seam
(for sync-vs-async), both invisible to language code. We can still expose an explicit handle later
(pass a scheduler to run a subtree under a different backend, for testing), but the default surface is
invisible. The concurrency *implementation* (the scheduler + coroutines) is deferred. The blocking
implementation built now is byte-for-byte forward-compatible.

## What it looks like in practice

### Builtins (Rust, in the VM): thin, non-blocking, one syscall each

```
__tcp_listen(port) -> handle        # non-blocking listening socket, handle into a socket table
__tcp_accept(listener) -> handle    # Ready(conn handle) or Pending (no pending connection)
__tcp_recv(conn, max) -> String     # Ready(bytes) or Pending (no data)
__tcp_send(conn, data) -> Int       # Ready(count written) or Pending (not writable)
__tcp_close(handle)
__poll(ops, timeout) -> Int         # the only blocking call: kernel-park until an op completes
__file_open(path, mode) -> handle   # same contract as sockets; v1 backend always reports Ready
__file_read(handle, max) -> String
__file_write(handle, data) -> Int
__file_close(handle)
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

### Prelude types (Solid Snake): where blocking is synthesized (the seam)

```
type Connection:
    handle: Int

    def read(self, max: Int) -> Result[String, Error]:
        while true:
            let data = __tcp_recv(self.handle, max)
            let s = __status()
            if s == 0:                        # Ready
                return Ok(data)
            if s == 1:                        # Pending
                __poll(self.handle, 0 - 1)    # <-- the runtime seam. today: kernel-park
            else:
                return Err(Invalid("recv"))

    def write(self, data: String) -> Result[Int, Error]:
        ... same poll-then-send loop ...

    def close(self):
        __tcp_close(self.handle)

type Listener:
    handle: Int
    def accept(self) -> Result[Connection, Error]:
        while true:
            let h = __tcp_accept(self.handle)
            let s = __status()
            if s == 0: return Ok(Connection(h))
            if s == 1: __poll(self.handle, 0 - 1)
            else: return Err(Invalid("accept"))

def listen(port: Int) -> Result[Listener, Error]:
    let h = __tcp_listen(port)
    if __status() == 0:
        return Ok(Listener(h))
    return Err(PermissionDenied)
```

### User code (a sample program, all language): blocking-looking

```
def handle(conn: Connection) -> Result[Int, Error]:
    let request = conn.read(4096)?          # blocking-looking; ? bails on error
    let response = build_response(request)  # pure string/Bytes work, no I/O primitives
    let n = conn.write(response)?
    conn.close()
    return Ok(n)

def main():
    match listen(8080):
        case Ok(server):
            while true:
                match server.accept():
                    case Ok(conn): handle(conn)      # one connection at a time, today
                    case Err(e): print("accept failed")
        case Err(e): print("cannot bind")
```

HTTP parsing, `Request`/`Response`, and `Bytes` are ordinary types over `read`/`write`, with no HTTP
builtins.

### What changes when async arrives

The builtins do not change. The `Connection`/`Listener` API does not change. `handle()` does not
change. Only two things move, both invisible to user code:

1. **The `__poll` seam** inside the prelude methods. Today `__poll` kernel-parks the whole VM. With a
   green-thread scheduler it becomes "yield *this* task. The scheduler polls *all* parked tasks'
   handles at once and resumes the ready one." Same call site, the C-style swap now at the scheduling
   level.
2. **One `spawn`,** and the server loop gains exactly one word:

```
                    case Ok(conn): spawn handle(conn)   # the only delta to go concurrent
```

`spawn` starts a green thread. `handle` runs unchanged, its `read`/`write` transparently parking on
I/O. That is the colorless win: `handle` was never rewritten, no function was colored, no `await` was
added.

## Task representation: stackful vs stackless, and why a bytecode VM inverts the tradeoff

The surface candidates above sort along two axes that are worth naming, because they explain why
runtimes that look similar are not.

- **Stackless** (Rust futures, JS, C#, C++20 coroutines): the compiler rewrites an async function
  into a state machine. There is no per-task stack. Locals that live across a suspension are stored
  in the task object, and suspension can only happen at explicit `await` points. Tasks are very
  cheap, but the transform is heavy compiler machinery and it is what makes functions colored.
- **Stackful** (Go, Erlang, Java virtual threads, Lua coroutines): each task owns a real call stack,
  and suspending switches stacks. Any call depth can suspend without its callers knowing, which is
  what makes the model colorless. Native implementations pay for managing machine stacks (growth,
  guard pages).

Secondary axes: cooperative vs preemptive scheduling (Go added preemption in 1.14, Erlang counts
reductions, this VM would start cooperative-only), and single-threaded vs work-stealing
multi-threaded (this VM is single-threaded, and wasm requires that anyway).

So tokio and goroutines are genuinely different animals despite both being "M:N over epoll": tokio is
an executor plus reactor driving stackless colored futures written with `async`/`await`, while Go
integrates stackful colorless tasks with a runtime scheduler and netpoller. History worth knowing:
Rust had stackful green threads before 1.0 (`libgreen`) and removed them (RFC 230) because a
mandatory runtime did not fit a systems language, choosing stackless `async`/`await` years later.
Stackful-coroutine libraries for Rust exist (the `may` crate) but stay niche because they fight the
language's grain. The strongest recent precedent for the colorless direction is Java's Project Loom
(virtual threads, Java 21): stackful green threads slid under existing blocking APIs, scaling them to
millions of tasks without changing caller code.

The decisive insight for this project: the usual argument against stackful (machine stacks are
expensive to manage) does not apply to a bytecode VM, because the VM already owns its stack as a
plain data structure. A task is a saved `(frame_stack, stack_top, program_counter)` context, and
suspend/resume is swapping which context the interpreter loop runs. This is exactly how Lua
coroutines, Python greenlets, and Ruby fibers work. For this VM, stackful green threads are therefore
both the most invisible surface and the cheapest implementation, while stackless `async`/`await`
would require a real compiler transform and would color every I/O caller. The tradeoff that is hard
for native languages is inverted here, and green threads win on both axes.

## Where each piece lives: the VM stays language-neutral

A standing constraint: the VM must not become shaped like the language's concurrency model. The
design satisfies it. The VM gains exactly one new capability, **general coroutines**: create an
execution context from a function, resume a context, and let the running one yield back. That
primitive knows nothing about I/O, tasks, `Result`, or scheduling. It is the same neutral facility as
Lua's `coroutine.create`/`resume`/`yield` or the wasm stack-switching proposal, and it is
independently useful (generators, cooperative iteration).

Everything else lives above the VM:

```
scheduler, spawn, ready queue, parked set    prelude/std, ordinary language code
non-blocking I/O ops + poll                  host capability (already swappable)
coroutine switch                             the one VM primitive
register machine                             unchanged
```

The scheduler is language code in the same way gevent's loop is Python code rather than part of
CPython. It keeps a ready queue and a parked set, and on a yield it parks the yielding task's handle
and resumes the next ready task, using the coroutine primitive plus `__poll`.

The seam is one prelude helper, `wait_op(op)`, called by the I/O methods on Pending:

- No scheduler present (today): `wait_op` is `__poll([op], forever)`. Poll-one, kernel-park. The
  coroutine feature stays dormant, and a non-concurrent program never touches any of this.
- Scheduler present (later): `wait_op` yields the current coroutine with its op. The scheduler
  does the poll-all over every parked task's handle and resumes tasks as they become ready.

Both variants are language code, so `Connection.read()` and user code are byte-identical under both,
and the VM only ever sees "a coroutine yielded" or "poll was called".

The only way to avoid even the coroutine primitive is the event-loop-without-coroutines model:
poll-all plus a hand-written state machine per connection (callback style). That needs zero VM
changes but gives up linear `conn.read()` code. One neutral VM primitive buys colorless linear code
with the entire scheduler in userland, which is the better deal. A native backend
(`plans/NATIVE_BACKEND.md`) would supply the same primitive as real fibers, and the identical
userland scheduler and prelude ride on top unchanged.

Scheduler sketch, deferred but recorded so the primitives fit it: a task is a saved context plus a
status (ready, or parked on handle H). The run loop runs the current task until it yields at a
Pending I/O. When no task is ready, the scheduler calls `poll(all parked handles, timeout)` and marks
the woken tasks ready. `spawn(f)` allocates a fresh context entering `f` and pushes it on the ready
queue, and is what creates the other work that makes poll-all pay off.

### The wakeup path, precisely

What happens when `poll` reports a ready handle differs between the two models, and the difference
is the whole reason coroutines exist.

In the event-loop model (the proof-of-concept below), control lands at the top of the loop, always.
Nothing was suspended, so nothing resumes: per-connection logic is decomposed into phase
transitions, the continuation exists only as data (a phase field plus buffers), and the loop
re-derives what the woken connection was doing, runs one transition, and falls back to the top. The
programmer is the compiler turning linear code into a state machine, which is why the model is
correct but miserable to write by hand.

In the coroutine model, control lands inside `wait_op` at the parked task's saved program counter.
The full round trip: a task's I/O call reports Pending and materializes an op, `wait_op` records
(task, op) in the scheduler's parked map and switches to the scheduler context. The scheduler runs
ready tasks and, when none remain, calls `poll(parked_ops, timeout)`. Poll returns the index of a
completed op, the scheduler maps it to the parked task and switches to it. The task wakes at the
instruction after its own switch, so `wait_op` simply returns, the I/O method fetches the op's
buffered result, and the user's linear code continues, never knowing it was parked. The suspended
frame stack is the continuation, nothing is re-derived.

Two details are load-bearing. **Poll returns only completed ops, and the fetch consumes the result
exactly once.** A completed op stays completed until fetched, so draining several completions is
repolling with timeout zero, and fetching after a successful poll is guaranteed. Fetching an
incomplete or already-fetched op is a recoverable error through the same generation check as every
handle. And **"current task" is scheduler-owned state**, a variable the scheduler sets before
switching into a task so `wait_op` knows who to park. All of it is userland, the VM still sees only
switches, polls, and fetches.

This also settles `__poll`'s return shape: the index of one completed op, with completed ops
staying fetchable so no completeness bookkeeping exists anywhere.

### The minimal VM footprint (assessed): two builtins, possibly zero new instructions

Pushing "the VM stays neutral" to its floor: the only thing that cannot live above the VM is the
context swap itself. The interpreter runs one `(frame_stack, stack_top, pc)` and something must change
which one it runs. Language code cannot, and the compiler-level alternative is the state-machine
transform, which is the colored `async` rewrite this doc rejects. So the irreducible engine capability
is: the executor holds N contexts instead of one, plus a switch. That floor carries no notion of task,
scheduler, fairness, or I/O.

The switch does not even need to be an instruction. Builtins already mutate executor state
(`last_status`), and a builtin can swap the live context and set the pc, after which dispatch simply
continues in the resumed context. The plausible entire VM surface is therefore two builtins:

- `__ctx_new(f) -> id`: allocate a context entering the function `f`, in a context table on the executor.
- `__ctx_switch(id)`: save the current context, continue the target. Symmetric: no resume/yield
  pair, no parent links. "Yield" is just switching to the scheduler's context, whose id the userland
  scheduler tracks itself.

Everything that looks like it needs engine support has a userland home:

- **Fuel** needs no VM state at all in its semantic form: the counter is an ordinary variable and the
  compiler-inserted check is ordinary emitted code (`fuel = fuel - cost; if fuel <= 0:
  __ctx_switch(...)`). A fused check opcode is a later interpreter *optimization*, not a semantic
  change, so neutrality and performance decouple cleanly.
- **Completion** is a userland shim: `spawn` wraps the task body in a prelude function that runs it,
  notifies the scheduler, and switches away forever. A context returning off its root frame is
  compiler-guaranteed unreachable. The VM at most traps on it as a bug.
- **Values across switches** ride the existing calling convention and the status register.

The one genuine wrinkle is **abandoned contexts**: a parked context's frames hold reference-counted
values, registers are untyped, and the VM cannot release a dead context's references without
compiler-emitted ref maps (GC-map machinery to avoid). The neutral answer is cooperative cancellation
at the language level: cancelling a task means resuming it with a "cancelled" status so it unwinds
through its own returns and drops. That is errors-as-values applied to cancellation, and the same conclusion
Go and tokio converged on. V1 needs none of it: the scheduler never abandons a parked task, and
program exit frees the heap wholesale.

Precedent for exactly this split: Lua (coroutines in the engine, everything else in Lua) and
greenlet/gevent (a C switch primitive, the scheduler in Python). Under a C transpile the two builtins
map directly onto a fiber library's create/swap, so the minimal surface is also the AOT-portable one.

## Architecture versus surface, stated once

Everything in this doc below the surface section (capabilities, handles, the poll seam, the poller,
the eventual reactor and scheduler) is the *architecture*: how the runtime waits, tracked per
handle, swappable per backend. `async`/`await` is one possible *surface* over such an architecture,
and the one this design rejects for its coloring cost. The proof the two are separate: nothing in the
handle table, the Pending seam, or the backends cares what surface sits above them. The identical
substrate would serve an `async`/`await` language unchanged. So "the language has no async/await" and
"the runtime has an async-capable architecture" are both true, permanently, and neither constrains
the other.

## Handles: generation-tagged, capability-owned

An I/O handle in language code is an opaque `Int` (always wrapped in a type such as `Connection`,
never handled raw by user code). It packs a **slot index plus a generation counter** into a handle
table owned by the capability layer, slotmap-style. Closing a slot bumps its generation, so a stale
handle kept after close fails cleanly as a recoverable error instead of hitting whatever object was
allocated into the reused slot. That is the classic fd-reuse ABA bug, designed out rather than
debugged later. Entries carry a kind (listener, connection, later pipe, child process, file stream). The
kind check makes "recv on a listener" a clean error too. Language code never sees an OS fd, which is
also what frees the backend to be something other than an fd (a virtual test socket, a uring
buffer). Ops live in the same table under their own kind: a resource handle names a long-lived
thing, an op handle names one operation in flight from Pending to fetch, and the kind check keeps
the two from being confused. A later streaming file API takes slots in the same table.

There are two handle tables in the full picture, and neither substitutes for the other. The host
table above answers "is this handle real and what does it denote": validity, generations, the OS
mapping, the sandbox. A language-side table answers "who is waiting on this handle and what happens
next": the scheduler's parked map from handle to task, or the event-loop program's parallel
handles-and-states arrays. The host cannot own the second one, because what-to-do-on-ready is a
continuation or a state struct, language values the VM has no business understanding. Denotation
and safety live host-side, meaning and scheduling live language-side.

## Completion-based backends (io_uring, IOCP) fit under the same contract

Ready/Pending plus `poll` is deliberately *semantic*, not epoll-shaped. A readiness backend
(epoll/kqueue) implements it directly. A completion backend implements it by submitting the
operation internally on the first call, reporting Pending, waiting on its completion queue inside
`poll`, and returning the buffered completion when the op is retried: Ready, same as ever. This is
precisely how libuv presents readiness-style semantics over IOCP and what mio's AFD bridge does on
Windows. Consequence: io_uring is a swappable fast path *inside* the `Network` capability, invisible
to everything above, adoptable later without any language or prelude change. The honest caveat:
surfacing readiness forgoes a slice of io_uring's peak throughput (full submission batching wants
the whole runtime completion-shaped), which is the right trade for one contract across all backends
at this project's scale. The "reactor" as a named component only appears with the scheduler
(poll-all over the parked set). The blocking v1 uses the same capability-internal poller poll-one,
so nothing is thrown away when the reactor arrives.

## The host side: a poller, not a runtime

What the Rust side must supply is smaller than it first looks, and naming the altitude prevents
reaching for the wrong dependency. An async runtime like tokio is four things: a reactor (epoll wrapper),
an executor (task queue), a task representation (futures), and a timer wheel. In this design the
executor, the tasks, and the timers all live *above* the VM (the userland scheduler plus the coroutine
primitive), so the host only needs the bottom layer: non-blocking syscalls plus one poll-all. Reusing
tokio would duplicate our top half, force async-colored Rust through the VM internals, and quietly bring
along its blocking thread pool. So the decision is: **own runtime, and the "runtime" on the host side is
deliberately just a poller.**

Concretely: std sockets with `set_nonblocking(true)` cover the ops, and the wait goes through `mio`
(decided, since Windows matters). `mio` is acceptable as a dependency *at this altitude only*: a thin
portable poller (epoll/kqueue/IOCP) with no threads, no executor, and no tasks, which is exactly the
layer we need and nothing more. It exists precisely to absorb the OS-specific depth we want to avoid,
including the genuinely nasty part: Windows IOCP is completion-based, not readiness-based, and mio
internally bridges it (via AFD) to present the same readiness semantics as epoll, so our Ready/Pending
substrate holds unmodified on Windows. Anything that ships an executor is the wrong shape.

Per-OS testing stays shallow because of the capability split: everything above the syscall boundary
tests against the `Virtual` backend on any platform, and only the thin `Real` backend (a few mio calls
and std::fs, which is already portable) needs a per-OS CI matrix.

**No hidden threads** is a standing constraint, not an implementation detail: concurrency here is one
thread plus a reactor, and a thread must never appear implicitly under an innocent-looking call. The one
sanctioned future exception is the file-offload pool inside the file backend, and it will be explicit
and opt-in when it exists. Until then the honest consequence must be stated: the v1 file backend
completes operations inline, so a slow file operation stalls every green task until the offload
backend lands. The contract already accommodates that backend (file ops may report Pending and
complete through `poll`), so closing the gap is a backend swap, not an API change. Regular files
cannot go through OS-level `poll` at all (`poll(2)` reports them always ready), which is *why* every
runtime (libuv, tokio) thread-pools file I/O rather than polling it, and why the file backend is
completion-shaped internally rather than readiness-shaped.

**Timers need no kernel handles.** A sleeping or timed-out task is a deadline the scheduler tracks (a
deadline heap), and `poll`'s timeout argument is set to the nearest deadline. That one argument is the
entire timer mechanism. `sleep(t)` parks the task with a deadline. When `poll` returns (readiness or
timeout), the scheduler wakes whichever deadlines have passed. timerfd and kqueue timers exist as fast
paths but buy nothing at our scale. So the handle table stays sockets (later pipes, child processes).
Timers unify through the timeout, and files do not unify at all.

**The sync runtime is the async scheduler with one task.** Poll-one on Pending is not a different
design from poll-all. It is the same seam with a parked set of size one. That is the cleanest statement
of why nothing written for the blocking runtime is thrown away when the scheduler lands: the scheduler
generalizes the wait, it does not replace it.

## Preempting CPU-bound tasks: fuel, not signals

Cooperative scheduling's classic weakness is a compute-heavy task starving the rest (it never reaches
an I/O point, so it never yields). Native runtimes find preemption genuinely hard. Go needed years and
async signals (SIGURG) plus safepoint machinery, because interrupting native code at an arbitrary
machine instruction leaves state a scheduler cannot safely walk. A bytecode interpreter is in the
opposite position, the same inversion as stackful coroutines: the dispatch loop owns every instruction
boundary, and a task context is plain owned data, so **every instruction boundary is already a safe
suspension point**.

Preemption therefore degenerates to **fuel counting** (Erlang's reductions, Wasmtime's fuel): the
scheduler gives the running task a budget, the interpreter decrements it and, at zero, suspends the
task exactly as if it had yielded at a Pending I/O: requeue at the back of the ready queue, resume the
next task. Round-robin fairness falls out. Nothing about it is OS-specific: no signals, no timers, no
threads, identical behavior on Linux, Windows, and wasm (where returning control periodically is not
just fairness but a hard requirement of the event loop).

Cost and placement: a per-instruction decrement taxes the hot dispatch loop, and the standard fix is to
check only on **back-edges and function entries**: long-running computation must loop or recurse, so
checking there bounds any straight-line burst by the longest basic block, and straight-line code pays
nothing (the same insight as JVM safepoint polls). When no scheduler is active the check still executes
but can never fire (fuel parked at a sentinel maximum), a predictable never-taken branch, so a
non-concurrent program pays effectively nothing and no second compilation variant exists.

**The checks are compiler-inserted, not VM-embedded (decided).** Two placements were possible: a
counter fused into the interpreter's dispatch loop (the Wasmtime shape), or explicit check operations
the compiler emits into the IR at back-edges and function entries. The IR placement wins on every axis
that matters here:

- **AOT portability.** A dispatch-loop counter is interpreter-only machinery. A C transpile has no
  dispatch loop, so that mechanism evaporates exactly when preemption gets hard, and native code would
  need a second story (historically: signals, the thing this design avoids). An IR-level check lowers
  mechanically in both backends: one cheap opcode in the interpreter (decrement, yield the coroutine at
  zero), and `if (--fuel <= 0) fiber_yield();` in C. One semantics, two trivial lowerings.
- **VM neutrality.** The VM's entire contribution is a fuel counter (beside `last_status`) and the
  already-planned coroutine yield. Scheduling policy, budgets, and check placement all live above it.
- **Static costing.** With checks in the IR, the compiler aggregates: each check carries an immediate
  equal to the statically summed cost of the region since the previous check, so fuel drains in coarse,
  accurate chunks and the runtime does one decrement-and-branch per loop iteration. Later work
  composes: inlining merges check regions, and refined types that bound a trip count could batch a
  loop's checks (every N iterations) or hoist them.

Native-cost honesty: per-back-edge checks in compiled output cost real percentage points, which is why
Go rejected inserted checks and chose async signals (SIGURG) for tight loops. In an interpreter the
check is noise (dispatch dominates), and for a C transpile a few percent for portable, signal-free
preemption is the right trade at this scale, with batching as the escape hatch. Go's original
prologue-only placement is also a warning: checking only at function entries leaves call-free tight
loops unpreemptible, so back-edge checks are not optional.

Limits, stated honestly: fuel cannot interrupt *inside* one instruction, and a builtin call is one
instruction, so a blocking file read or a large memcpy runs to completion (the file-stall caveat above,
not a new problem). And this is preemption of *scheduling*, not parallelism: one task runs at a time
regardless. Erlang calls exactly this model preemptive scheduling, and it is all a single-threaded VM
needs.

Sequencing: nothing to build now. The only design constraint it places today is one the coroutine
design already meets: suspension must be legal at any instruction boundary, which owned-data contexts
give for free. Fuel lands with the scheduler: the compiler pass that inserts costed checks, one check
opcode, and a counter on the executor.

## Choosing the scheduler: three tiers over one protocol

How a program selects which scheduler serves its I/O, designed ahead of the scheduler itself so the
seam is shaped for it. The model is a `Scheduler` protocol (roughly `wait_op(op)`, later
`spawn` and `sleep`) with nearest-wins resolution across three tiers:

1. **Default.** The ambient scheduler the `wait_op` seam consults. Today poll-one kernel-park,
   later the std green-thread scheduler. Invisible, the colorless surface unchanged.
2. **Global hook.** A compile-time binding choosing one scheduler for the program, the analog of
   Rust's `#[global_allocator]`, which is also a compile-time binding and not a runtime one. That
   detail matters here: a runtime-chosen global of protocol type would need dynamic dispatch, which
   the language does not have, while a compile-time hook (a metadata decorator such as
   `@io_scheduler`, or a set-once resolved statically) monomorphizes the seam against one concrete
   type per program. Zero cost, no vtables needed.
3. **Type-parameter override.** An optional extra generic defaulting to the ambient type:
   `def serve[S: Scheduler = Ambient](...)`. This is Rust's allocator API shape exactly
   (`Vec<T, A: Allocator = Global>`): a type selects the implementation, the default type resolves
   to whatever the global hook chose, and no instance is ever threaded through signatures. Scheduler
   state lives in a module-level singleton owned by each implementation, and the type names which
   singleton the seam consults. Selection is compile-time at every tier, so dynamic dispatch is
   never needed rather than merely deferred. Costs one contained generics feature the language does
   not have yet: default type parameters, with the default substituted when the caller does not
   instantiate. Value-passing alternatives were considered and rejected as the default surface:
   Zig-style parameter threading colors call graphs through signatures (Python spent years
   deprecating asyncio's `loop=` parameters for this), and a runtime-chosen instance would need
   vtables. This tier is deferred behind the others and is the least important of the three, kept
   because it is cheap to fit once default type parameters exist.

The nearest tier wins: type-parameter override beats global hook beats default, the same resolution
as C++ pmr (per-object memory resource falling back to the global default resource).

**The one-reactor rule bounds the override tier.** On a single thread, exactly one scheduler can
park the thread at a time, so freely mixing wait strategies is a liveness footgun: a call that
overrides to the blocking scheduler inside a green-threaded program parks the whole thread on one
handle and starves every other task, the same disease the file-contract revert removed, recreated
at user level. Two poll-all schedulers mixed fragment the parked set the same way. The semantically
safe forms are the program-level choice, a closed subtree run to completion under another scheduler
(a nested run loop, coherent but restricted, and asyncio forbids nesting for a reason), and
library-explicit generics where the author owns the consequences. The type-parameter form at least
makes an override visible in the signature. The eventual design must enforce this rule or fail
loudly, not document it quietly.

One boundary stays sharp: the scheduler chooses *how to wait*, never *what may be touched*. The
syscall capability (Real/Virtual/Denied) is embedder-owned sandboxing beneath all three tiers, and
no scheduler choice can bypass it. A sandboxed program handed a custom scheduler still has no
filesystem or network beyond what the capability grants.

The only constraint this places on present work is already satisfied: the seam consults the current
scheduler through one resolution point (the single `wait_op` helper) rather than hardcoding a
wait, so all three tiers drop in behind it later without touching any I/O method above.

## The wasm wrinkle

On native, `__poll` kernel-parks the thread, which is efficient. In the browser you **cannot block the main
thread** (it hangs the page) and there is no epoll, only the JS event loop, so "Pending" there must
mean "yield to the event loop," never "block." This is the one place a purely-blocking implementation
genuinely cannot exist, and a real reason the scheduler backend matters *eventually*. It does not
affect the web server, which is native-only (browsers do not do raw TCP. The wasm build denies
networking). But it is why the readiness model is the right foundation: the same Solid Snake code can
target both later (native parks, wasm yields) without the code knowing.

## Build now vs defer

Now (async-ready, no scheduler):
- The non-blocking socket and file primitives + `__poll`, as builtins, fallible via the status
  convention. File operations complete inline (always Ready) in the v1 backend, under the same
  Ready/Pending contract as sockets.
- The swappable `Network`/`FileSystem` capability on the executor (`Real` / `Virtual` / `Denied`),
  mirroring the sketches in `FILE_IO.md` / `TCP_NETWORKING.md`.
- The blocking-looking `File`, `Connection`, `Listener`, and `Bytes` language types with `Result`
  methods, one connection at a time.
- An `examples/web_server.ss` on top, single-connection.

Deferred (additive, reuses the substrate, user code unchanged):
- **DONE: the proof-of-concept poll-all server** (`examples/poll_server.ss`, plus the scripted
  out-of-order test `poll_all_event_loop_serves_out_of_order`). Verified against two real clients:
  a connection that held its request for 300ms did not delay one that was ready, which was served
  in under a millisecond. Findings it forced, exactly as intended: `__poll` takes a `List[Int]`
  rather than an array (an event loop grows and shrinks its pending set, and the builtin walks the
  list's backing internally so nothing dangles), the reserved register band widened to support
  calls with up to seven arguments, and real listeners bind with SO_REUSEADDR via mio so restarts
  do not trip over TIME_WAIT. It also flushed out a live constant-folding bug
  (`plans/KNOWN_BUGS.md` Bug 7). A convenience layer above `__poll` (a protocol-generic poll over
  whatever collection) can come with the scheduler API; the builtin keeps one concrete layout.
  The original description follows.
- A proof-of-concept poll-all server, immediately after TCP and **before any coroutine work**:
  an ordinary language program holding an array of handles, calling `__poll` over all of them, with
  a state struct per connection (the event-loop-without-coroutines model above). It proves
  many-connections-on-one-thread on the real substrate, forces the `__poll` handle-set shape
  (array in, ready index out) to be decided, and costs no VM changes. To be exact about what it is:
  the PoC is not a scheduler behind the seam, it is a program that never uses the seam, calling the
  raw non-blocking ops directly and holding continuations as data. Without coroutines the seam
  admits exactly one implementation (poll-one and fetch), because reacting to a different op's
  completion means suspending the current computation, which is definitionally what coroutines are.
  The alternatives are all known-bad: re-entrant dispatch grows the live stack unboundedly, a
  state-machine transform is the colored path already rejected, and callbacks need first-class
  functions. So the ladder is: substrate proves the primitives, the PoC proves the reactor half,
  coroutines prove the seam, and only then does the `Scheduler` protocol name a real choice.
- **DONE: the context builtins.** Built at the coroutine milestone as designed. The builtin-swap
  question resolved cleanly: a builtin swaps the live context on the real dispatch path with no
  opcode needed, because the loop pre-increments the counter, so a saved counter always resumes
  just past its own switch call.
- **DONE: the concurrency backend** (`plans/COROUTINES.md`). The cooperative green-thread
  scheduler runs as prelude code over global cells, `spawn` is a compiler-lowered statement, and
  the seam's yield branch is live. The web server serves concurrently with its I/O code unchanged,
  which was the entire promise of this document.
- A native thread pool under the capability for file offload.
- io_uring or platform-specific fast paths.

## Open questions for a follow-up pass

- The coroutine primitive's exact API: largely answered above (two builtins, `__ctx_new` and a
  symmetric `__ctx_switch`). Still open are the context-id representation (plain Int vs a handle
  type), whether contexts surface to users as generators too, and whether an explicit scheduler
  handle is exposed for testing subtrees.
- Preemption of CPU-bound tasks: answered above (fuel counting on back-edges and calls). What remains
  open is only the budget size and whether user code can adjust it.
- The `poll` handle-set passing shape (a small array of handles), and cancellation/timeouts.
- The `Bytes`/buffer type's shape (over `Array[Byte]`, or a dedicated growable byte buffer).
- Runtime survey follow-ups (node/libuv file handling, Go's blocked-syscall handoff) are queued in
  `plans/ASSESSMENTS.md`.

Everything under "build now" is safe regardless of those: it is blocking-looking code over a swappable
capability on a non-blocking readiness substrate, common to every candidate surface.

## Scheduler invocation convention (design item)

Today a concurrent program must end `main` with `scheduler_run()`, and a `spawn` without it silently
does nothing. That is a real footgun: a server that binds and then hangs with no diagnostic, because
the accept task was queued but never drained. The fix is to make the scheduler ambient rather than a
call the programmer must remember.

- **Implicit drain.** The compiler appends a scheduler drain to the end of `main` (after the user's
  code), so a `spawn` always runs to completion without an explicit `scheduler_run()`. The explicit
  call stays available for the case where a program wants to interleave its own code with the drain,
  but the common case needs nothing.
- **Elision when unused.** A whole-tree analysis that finds no `spawn` and no poll or async I/O in
  the reachable program elides the scheduler machinery entirely, so a non-concurrent program pays
  nothing. This is the same reachability question the doctrine already wants for dead builtins.
- **Diagnostic fallback.** Until the implicit drain lands, a `spawn` in a program with no reachable
  `scheduler_run()` should at least be a descriptive warning rather than a silent hang.

This pairs with the "colorless, invisible surface" goal above: needing to call `scheduler_run()` by
hand is exactly the kind of concurrency bookkeeping the surface is meant to hide.
