# HTTP server profiling: method and findings

How the HTTP path is profiled, what the numbers were, and where the optimization levers are. The
goal is a grounded answer to which optimization is worth 50 percent and which is worth 5, rather than
guessing. The harness lives in `tools/profiling/` and is meant to be rerun as the levers land.

## Method

Everything runs on a single core, because the scheduler is single-threaded green threads (multicore
is a separate axis, see CONCURRENCY.md). Always measure a `--release` build. A debug build is roughly
six times slower and misleads badly.

Three tools, since heavyweight profilers are often unavailable in a sandbox:

- **A load client** (`tools/profiling/load.py`, `load_ka.py`) drives the server and reports req/s and
  microseconds per request. `load.py` opens one connection per request (the current server shape),
  `load_ka.py` reuses a connection for many requests and frames responses by Content-Length.
- **`strace -f -c`** on the server gives the syscall histogram, which is where the connection-lifecycle
  cost shows up. It roughly triples the runtime, so read the counts and the distribution, not the
  absolute times.
- **VM instrumentation counters** (built, behind the `vm-counters` cargo feature, off by default):
  dispatched instructions, heap allocations, and incref/decref per run, printed to stderr on exit.
  The increments compile out of the normal build, so it pays nothing by default. Build with
  `cargo build --release -p solid-snake-compiler --features vm-counters`, run a bounded program, and
  divide the totals by the request count. The counts are deterministic, so they double as a
  regression gate, and they size the interpreter-internal levers (RC elision, fusion) that strace
  cannot see. Read counts from this build and wall-clock from the plain build, so the counters' own
  cost never contaminates a timing.

Two server shapes bracket the cost. The full `std.http` library server measures the realistic path
(request parsing included). A raw server (`srv_perreq.ss`, `srv_ka.ss`) that reads a request and
writes a fixed response, with no parsing, isolates the socket and scheduler cost from the parse cost.
The difference between them is the parsing cost.

## Findings (release, single core, hello-world response)

Throughput:

| path | req/s | us/req |
| --- | --- | --- |
| full HTTP library, connection per request | ~15,800 | 63 |
| raw socket, connection per request | ~25,000 | 39 |
| raw socket, keep-alive | ~83,000 | 12 |

Where a single request's time goes, triangulated from the three rows and the strace histogram:

- **Connection syscalls** (accept plus close plus two epoll_ctl per connection): about 27 us. Removed
  by keep-alive.
- **HTTP parsing** in the `.ss` library, which is pure interpreter work: about 24 us. Attacked by RC
  elision and instruction fusion.
- **recv, send, and response building**: about 12 us.

Syscalls per request, from `strace -f -c`: about six, dominated by the per-connection group
(accept4, close, and two epoll_ctl). Keep-alive amortizes those across a connection, leaving recvfrom
and sendto, so about two per request.

Memory: resident set is about 11 to 13 MB and essentially flat under load (it grew 84 KB across 6000
requests). Reference counting reclaims each request's allocations immediately, so the heap stays
bounded with no per-request growth. This is lean, well under a typical Node idle footprint and in
Go's range.

Interpreter internals per request, from the `vm-counters` build (two-point measurement subtracting a
1000-request run from a 4000-request run, so fixed setup cancels, and the counts are perfectly
linear):

- dispatched instructions: about 3,865
- heap allocations: about 94
- incref: about 102, decref: about 172, so about 274 reference-count operations

That is a large amount of allocation and reference-count traffic for a fixed-response hello-world.
Most of it is request-parsing temporaries that are uniquely owned and short-lived, which is exactly
what reference-count elision targets. So of the roughly 24 us of interpreter parsing, a large share
is the allocation and reference-count work these counts expose, not raw dispatch.

## The levers, sized

- **Keep-alive is the syscall lever.** It removes a hard 27 us per request. On the raw path that is a
  3.3x jump (25k to 83k). On the full library the ratio is smaller, because once the connection
  syscalls are gone the parse cost dominates, so the estimate is roughly 15.8k to 28k. The server is
  `Connection: close` today (`std.http` defers keep-alive deliberately), so this is unbuilt.
- **The interpreter is the next lever, and it is allocation and reference counting more than raw
  dispatch.** The counters show about 94 allocations and about 274 reference-count operations per
  request. RC elision (skip the retain and release where a value is provably uniquely owned and does
  not escape, which is most temporaries) removes RC operations and the allocations tied to them, and
  instruction fusion cuts dispatch on the roughly 3,865 instructions. The allocation and RC traffic
  is the larger, more concrete target of the two.

## Reference-count elision measurement

`--rc-report` runs a read-only analysis over the typed IR and classifies each emitted retain, so the
elision opportunity is measured before any elision is built. It changes no codegen. Retains fall into
movable categories (an aliasing copy, a call argument, a spawn argument) and kept categories (a
borrowed element load, a store into an aggregate, which are genuine shared references). A movable
retain is one where the source's last real use is the retain site, so passing it is a move rather
than a copy, and it pairs with the moved-from variable's drop, so eliding one elides both.

The move test is loop-aware and conservative, since the whole point is to be safe: a variable carried
into a loop from outside is live across the back-edge, so its last linear use inside the loop is not a
move. The rule requires that for every loop enclosing a use, the variable is also defined inside that
loop, which keeps per-iteration temporaries movable while rejecting loop-carried variables. The
direction is always safe by construction: when the analysis cannot prove a move, it keeps the retain.
Tests pin both directions (a last-use move, a value used again, a loop-carried variable, an aliasing
move, a field-store escape, a borrowed load).

First result on the http hello server: call-arg retains dominate (72 of the 97 movable-category
retains) and 55 are movable, so the calling-convention retain (the caller retains, the callee drops)
is the large lever and most arguments are moves.

### The elision transform (built, conservative first cut)

`elidable_moves` in the lowering decides when a reference-typed variable's last use moves it into a
consumer (a call argument, a spawn argument, or an aliasing copy), and the lowering skips both the
retain at that site and the variable's drop. It is deliberately conservative, so it can only
under-elide, never over-elide: the site must be the last real use (loop-aware), the variable must
appear exactly once at the site, and it must have a single drop the move dominates (approximated by no
control flow between the move and the drop). Measured on the http hello path: incref 102 to 81 and
decref 172 to 151 per request, memory-safe, all suites green.

### Refinements (there is a lot of headroom)

The static analysis found 80 movable retains but the runtime elided about 21 per request, so the gap
is the conservatism plus what actually runs on the hot path. Each refinement widens what is elided, so
each needs its own review since that is where an unsound over-elision would hide.

- **Proper dominance instead of "no control flow between".** The current straight-line rule rejects a
  move that happens before a branch, or in a `match` arm, even when the move still dominates the drop.
  A dominance analysis catches those and enables per-path and multi-drop elision.
- **Full dataflow liveness.** Nested loops, `break`/`continue`, merge points, and multiple reaching
  definitions, replacing the loop-and-linear-last-use approximation.
- **More elision categories.** A value returned moves ownership out of the function, so its drop is
  elidable. A uniquely-owned orphan temporary's drop can become a direct free rather than a
  decrement-and-check, which attacks the roughly 94 allocations per request that RC-op elision alone
  does not touch. A retain and release that cancel within a block regardless of category. A struct or
  enum construction that moves its fields in rather than retaining them.
- **The report counts are static, not runtime-weighted.** Weighting by the per-request hot path would
  bridge `--rc-report` to the runtime `vm-counters` number.

### Guiding model: Rust's analysis as an oracle, not a gate

The north star is to take Rust's ownership and borrow analysis as an internal optimization oracle
while keeping none of its surface. Where the analysis proves a value's lifetime is clean the reference
counting is dropped, and where it cannot the reference counting stays, which is always correct. So the
programmer never sees a move, a borrow, or an ownership error, and no program is ever rejected. This
is the difference from Rust: Rust rejects what it cannot prove, this keeps the refcount.

Under this model the current move elision is only the caller-side, last-use case. The larger lever is
the borrow, Rust's `&T`: a parameter the callee only reads is borrowed, so the caller needs no retain
at all, even when it uses the value again after the call. Realizing it needs a per-function escape
summary (does a parameter get stored into a field, returned, or spawned, or is it only read), which
makes it interprocedural and wants a fixpoint over recursion. It stays fallback-safe: an unknown or
conservatively-escaping callee just keeps the retain, so a wrong summary costs performance, never
correctness. Most parameters are borrows, so this is a much larger category than move elision, and
together they approach a common case with no reference counting, leaving it only for genuine shared
references, escapes into aggregates, and cycles, where the future cycle collector takes over.

## Where this sits

At about 15.8k realistic and 25k raw single-core, an interpreted register VM running a user-space
HTTP library on green threads is in the throughput range of mature dynamic-runtime servers (Node,
CPython asyncio) and much leaner on memory, below AOT-compiled native (Go, Rust, nginx) as expected.
Keep-alive plus the interpreter levers have a clear path toward 30 to 40k single-core.

## Caveats

- The raw numbers exclude parsing, so they bracket the library rather than being its numbers.
- The keep-alive figure may be partly limited by the Python client, but the 3.3x delta over
  per-request is robust because the client is identical on both sides.
- A dedicated load generator (wrk, oha) and a CPU flamegraph (perf, unavailable at
  perf_event_paranoid 4 here) would sharpen the picture and are worth using where available.
