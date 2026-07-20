# HTTP: a real server library on the concurrency substrate

**Status: BUILT and adversarially reviewed, all three findings fixed (review outcomes section).** Criteria 0 through 7 are implemented
and verified: scripted tests cover chunking identity, refusals, the 500 path, pipelined leftover
bytes, and out-of-order serving; a real-socket test speaks genuine HTTP/1.1 at a compiled server;
`examples/http_server.ss` served real curl requests live (200 with file contents, 404, 405).
Building it surfaced and fixed two compiler gaps: spawn now instantiates generic task bodies, and
conformance checking normalizes concrete generic instances in protocol signatures
(`Result[Response, Error]` was previously unsatisfiable).

**Status: PLANNED, acceptance criteria locked.** The predecessor target (`plans/WEB_SERVER_TARGET.md`)
is fully built: string processing, `Result` error handling, file I/O, TCP, and green threads all
exist. What remains is the layer that makes an HTTP server something a user writes in a few honest
lines instead of hand-parsing request bytes: `Request` and `Response` types, a correct parser over
the streaming read contract, and a serve loop that dispatches to user code. This doc fixes the
acceptance criteria and the design decisions before the build. Meant to be read cold.

## What this arc is

An `http` library layer, written in the language, landing as the first standard library module
rather than growing the prelude. That sequencing is deliberate: http is large enough (a parser,
types, a serve loop) that putting it in the always-included prelude would bloat every program and
entrench a temporary home. So the arc starts with the smallest module mechanism that makes a real
`std` possible, then builds http inside it. The library sits on `Listener`/`Connection`
(`plans/TCP_NETWORKING.md`) and the green threads (`plans/COROUTINES.md`), and none of the http
code touches the VM: if a change to Rust code seems needed, the design is wrong or a genuine
substrate gap has been found, and either way it goes back to the plan first.

## Step 0: minimal static imports

Assessed and designed in `plans/MODULES.md`, which is the authority on the mechanism (a
`SourceId` on every span backed by a registry of shared per-file entries, AST-level inclusion,
the embedded module registry). The summary here is the surface contract. The smallest thing that is right, not a placeholder. `import std.http` at the top of a program
makes the module's declarations available and is an error anywhere but the top. Modules are
resolved at compile time from sources embedded in the compiler exactly like the prelude (a real
module search path can come later without changing the surface). A module can itself import, and
the compiler includes each module once no matter how many import paths reach it.

Version 1 keeps names flat: importing a module brings its public names into the program's single
namespace, and a collision between an imported name and a user name (or between two imported
modules) is a clear compile error naming both sources. Qualified access (`http.serve`) and
selective import (`from std.http import Request`) are deferred until name resolution grows
namespaces, and the syntax is chosen so they can arrive without breaking `import std.http`.
Programs that import nothing compile byte-for-byte as today, which keeps every existing test and
golden meaningful. The prelude stays what it is: the implicit core every program gets. The rule of
thumb for what goes where is that the prelude holds what the language itself leans on (iterators,
`Result`, string helpers, the I/O seam) and modules hold what a program opts into.

## Acceptance criteria

0. **Imports are real and minimal.** `import std.http` works as specified in Step 0: compile-time
   resolution, single inclusion under diamond imports, flat names with clear collision errors,
   import-free programs unchanged byte-for-byte. Proven by source tests for each of those and by
   every existing golden staying identical.
1. **The user-facing shape is small and colorless.** After `import std.http`, a complete
   file-serving or routing server is expressible as: define a handler type, implement the
   `Handler` protocol on it (`handle(self, req: Request) -> Response`), call
   `http_serve(listener, handler)`. No callbacks, no state machines, no async coloring. Dispatch
   works without first-class functions by making `http_serve` generic over the conforming handler
   type, resolved by monomorphization, which is exactly what generic protocol conformance was
   built for.
2. **Requests parse correctly off a stream, not a string.** A request arriving split across any
   number of reads (request line, headers, and body cut at arbitrary byte boundaries) parses
   identically to one arriving whole. The parser reads until the header terminator, then reads
   exactly `Content-Length` body bytes, and bytes after the body on the same connection are not
   consumed. Proven with scripted connections delivering the same request in one, two, and
   byte-by-byte chunks.
3. **`Request` and `Response` are honest types.** `Request` carries method, target path, version,
   headers as a string-keyed map with case-insensitive lookup, and body. `Response` carries status
   code and body, allows setting headers, and serializes with the correct status text, a correct
   `Content-Length`, and `Connection: close`. Convenience constructors cover the common statuses
   (at least 200, 400, 404, 500).
4. **Malformed input gets a response, never a trap.** A bad request line, a header without a colon,
   an invalid `Content-Length`, or a connection that closes mid-request must produce a 400 (or a
   clean connection drop when nothing arrived), and the server keeps serving. Oversized input is
   bounded: the parser enforces a cap on the header block and on `Content-Length`, answering 431
   or 413 instead of buffering without limit. A handler-side failure that the handler surfaces as
   an `Err` becomes a 500. No malformed or hostile client input may trap the VM or kill the accept
   loop, proven by scripted-connection tests for each case.
5. **Concurrency carries through.** `http_serve` spawns a task per connection, and the out-of-order
   proof from the green-thread arc holds at this layer: a scripted slow client that pends its
   request does not delay a fast client's response, asserted from the sent log. The handler stays
   single-threaded-looking throughout.
6. **The example is the payoff.** `examples/http_server.ss` serves files from a directory over real
   sockets with correct 200 and 404 behavior, replaces the hand-parsing in `examples/web_server.ss`,
   reads like the README's idiom, and is covered by the golden harness in both fold modes. A real
   end-to-end test drives it with genuine HTTP bytes over a real socket.
7. **Honest limits recorded.** Version 1 is HTTP/1.1 with `Connection: close` on every response,
   which is spec-correct: a server may always close. Keep-alive, chunked transfer encoding, TLS,
   trailers, and pipelining are out of scope and listed as such where the library is documented,
   each a deliberate deferral rather than an accident. Nothing in the parser design (notably the
   unconsumed-bytes rule in criterion 2) may foreclose keep-alive later.

## Settled design decisions

Settled at build start (the open questions the criteria left, plus one discovered gap).

- **`spawn` must learn generic targets first.** Probed before building: `spawn task(g, n)` where
  `task` is generic fails with "spawn requires a concrete function". The per-connection task body
  is necessarily generic over the handler type, so spawn's lowering gains what call lowering
  already has, instantiation through the monomorphization worklist. Compiler work, not VM, so it
  stays within this arc's rules.
- **Handler signature returns `Result`.** `handle(self, req: Request) -> Result[Response, Error]`,
  so a handler-side failure surfaces as an `Err` and the library turns it into a 500 (criterion
  4). Criterion 1's original sketch said bare `Response`; the `Result` form matches the
  language's error-handling convention everywhere else and costs one `Ok(...)` per return.
- **Naming.** Types `Request`, `Response`, protocol `Handler`, free functions prefixed `http_`
  (`http_serve`, `http_ok`, `http_not_found`) while the namespace is flat. Convenience response
  constructors are free functions because overloaded constructors do not exist yet.
- **Headers lowercase at parse.** Keys are lowercased into the map (HTTP permits losing the
  original casing), via a `to_lower` written with `byte_at` plus an alphabet-string lookup, since
  no byte-to-string intrinsic exists and header names are short.
- **The read buffer.** A `HttpReader` type holding the `Connection` and a `String` buffer of
  unconsumed bytes. Reading a request consumes exactly the header block plus `Content-Length`
  body bytes; whatever follows stays in the buffer (the keep-alive-compatible rule).
- **Caps.** Header block capped at 8192 bytes (answer 431), declared body length capped at
  1048576 bytes (answer 413), invalid `Content-Length` is a 400.
- **Serving shape.** `http_serve(server, handler)` loops forever; `http_serve_n(server, handler,
  count)` serves a bounded number of connections and returns, used by tests and any program that
  wants a natural end. Both spawn a task per connection; main's idiom stays `spawn` plus
  `scheduler_run()`.

## Build order

1. **Compiler: spawn of generic functions.** Mirror call lowering's instantiation in
   `lower_spawn`, with tests for spawning a generic directly and from inside another generic's
   instance.
2. **Response.** Type, status-text table, serialization with correct `Content-Length` and
   `Connection: close`, convenience constructors. Pure string-level tests.
3. **Request parsing.** `to_lower`, header-block parsing into the lowercased map, request-line
   parsing, the `HttpReader` streaming loop with caps and the unconsumed-bytes rule. Scripted
   connection tests: same request whole, split in two, byte by byte; malformed request line;
   header without a colon; oversized header block; bad and oversized `Content-Length`.
4. **Dispatch and serving.** `Handler` protocol, the generic per-connection task, `http_serve`
   and `http_serve_n`, the out-of-order concurrency proof at the http layer.
5. **The example.** `examples/http_server.ss` file server replacing `web_server.ss`, golden in
   both fold modes, real-socket end-to-end test with genuine HTTP bytes.
6. **Docs, then the adversarial review agent over the whole arc, then its fixes.**

## Adversarial review outcomes (2026-07-19)

An adversarial review agent audited the whole arc. Three findings, all confirmed and fixed, plus
a scrutinized-correct list so the effort is not repeated.

1. **FIXED, moderate: response splitting through `with_header`.** A header value built from
   client-controlled bytes (a reflected request body, which is raw Content-Length-delimited data
   and may contain CRLF) could inject header lines or a premature body. Fix: `http_strip_crlf`
   removes CR and LF from both name and value in `with_header`. Test
   `http_with_header_strips_crlf`.
2. **FIXED, minor: duplicate `Content-Length` took the last value.** Conflicting lengths
   desynchronize body framing (a smuggling hazard once keep-alive exists). Fix: a repeated
   content-length header is a 400. Test `http_duplicate_content_length_is_refused`.
3. **FIXED, minor: header-cap boundary was chunk-dependent.** The in-loop guard and the post-loop
   guard used inconsistent limits, so a request near 8192 bytes was accepted or refused based on
   transport chunking, violating the parse-identically property at the cap edge. Fix: gate on
   `len(buffer) >= cap` while searching and `header_end + 4 > cap` after, one consistent quantity.
   Test `http_header_cap_is_chunk_independent`.

Scrutinized and found correct: `verify_conformance` normalization introduces no false positives
(swapped or different generic instances stay rejected); `http_find` boundaries; `http_trim_left`;
negative and overflowing Content-Length (caught by `< 0` and the body cap); malformed
request-line and header refusals; connection closed on every `http_conn_task` arm with no
double-close; pipelined leftover bytes retained; spawn of a generic handler emits balanced
retains and drops (`live_count` and heap assertions hold across every http test). One recorded
caveat, not a code bug: a handler that traps (rather than returning `Err`) poisons the VM, since
`http_conn_task` cannot catch traps; handlers route failure through `Result`.

## Performance note (found via the review's cap test)

A byte-by-byte 8 KB request drove the whole suite from under a second to ~176 seconds: `fill`
rebuilds the buffer string on every read and `read_request` re-scans from offset 0 with
`http_find` on every fill, so streaming a large request is O(n^2) in both the buffer concat and
the terminator search. Fine for realistic requests arriving in few reads, pathological under
adversarial byte-at-a-time delivery. Recorded as a real limit; the fix (resume the terminator
search from where the last scan left off, and a buffer that appends without full recopy) waits on
a mutable byte-buffer type, tracked with the keep-alive follow-up.

## Hello-world performance assessment (informal, live)

A minimal `Hello, World!` server measured live over real sockets. Not a committed test (numbers
are machine-dependent), but the decomposition is the useful part. All responses verified correct.

Where the time goes, per request (loopback, one connection per request since v1 is Connection:
close):

- **Server CPU: under 5us/request.** Measured from `/proc/<pid>/stat`: 2000 requests consumed
  less than one 10ms clock tick of server CPU. The interpreter is not the bottleneck.
- **TCP connect: ~21us** (connect-only round trip to the server).
- **Syscall time: ~30us/request** (strace: ~8 syscalls per request, two accept4 with one EAGAIN,
  fcntl, two epoll_ctl for register+deregister, recvfrom, sendto, close).
- **Full request round trip: ~280us p50.** The gap above the measured pieces is cross-process
  scheduler and wakeup latency: the client and server are separate processes, and each request
  is a ping-pong (connect, request to response) whose latency is dominated by the OS scheduling
  the two processes back and forth, not by any work either does.

Throughput: ~3300 req/s from a sequential raw-socket client, ~3800 req/s from eight concurrent
client processes. Concurrency barely raises it because the server is single-threaded: every
connection is serviced on one OS thread, so the ~266us of per-request latency-bound work is the
serialization point. (An earlier 925 req/s figure with 16 Python threads was the Python GIL
starving the client, not the server; and an earlier ~1ms sequential figure was Python `urllib`
per-call overhead, ~1230us, versus ~284us for a raw-socket client against the same server.)

What this says about "is it slow": the server's own overhead is negligible. The per-request cost
is TCP connection setup plus cross-process latency, both consequences of one connection per
request. The two levers, in order:

1. **Keep-alive** (recorded deferral): reusing a connection amortizes connect, both accept4, both
   epoll_ctl, fcntl, and close across many requests, leaving ~2 syscalls (recvfrom, sendto) per
   request and one cross-process round trip. This is the single largest win and the honest reason
   v1 looks "slow" at connection-per-request. It waits on a mutable byte-buffer type (the parser's
   O(n^2) buffer concat and terminator re-scan also want that type).
2. **Multi-threaded scheduling**: the throughput ceiling (~3800 req/s) is one OS thread. Running
   the green-thread scheduler on several OS threads (or a work-stealing runtime) would scale with
   cores. A deeper architecture item, separate from the library.

Minor server-side costs found and not worth fixing yet: accepted sockets do not set TCP_NODELAY
(negligible for a single write then close), and mio issues a separate fcntl per accept rather than
accept4 with SOCK_NONBLOCK.

## Hello-world throughput sanity check (informal, live)

A minimal `Hello, World!` server (`Hello(Handler)` returning `http_ok`) measured live over real
sockets, not a committed test (wall-clock numbers are machine- and load-dependent, so this is a
sanity check rather than a regression gate). All responses verified correct.

- Sequential (one client, Connection: close each): ~770 req/s, p50 1.2ms, p95 1.5ms.
- 16 concurrent clients, 1000 requests: ~925 req/s, all correct, p50 17ms, p95 31ms.
- Python `ThreadingHTTPServer` under the same 16-client load: ~475 req/s, p50 2.8ms.

The read: throughput is roughly double Python's stdlib threaded server despite running on a
single OS thread, because the green-thread scheduler avoids per-request thread overhead. Latency
under concurrency is higher (one thread serializes the actual CPU work while Python spreads it
across cores), which is the expected shape for cooperative single-threaded concurrency and is the
honest tradeoff v1 makes. Nothing here is alarmingly slow or implausibly fast, which was the point
of running it.
