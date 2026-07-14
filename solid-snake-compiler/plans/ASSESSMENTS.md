# Design assessment queue

Noted future assessments, persisted before any is considered for real. Each item should grow into its
own plan doc (or a section of an existing one) before implementation, and nothing here is committed
work yet. The queue exists so design-shaping concerns are checked against as features land, rather
than discovered as blockers later. Meant to be read cold.

## AOT compilation compatibility

Keep the language and IR designed so a full ahead-of-time native compile stays possible. Pick a small
set of likely approaches and check new features against them as they land.

Likely approaches to assess, most probable first:
- **C transpilation from the typed IR.** Probably the easiest path: portable, reuses system C
  compilers and their optimizers, and the natural input layer already exists. Post-monomorphization
  typed IR has no generics left, descriptors and RC operations are explicit, and control flow is
  already flat jumps and labels, so lowering is mostly mechanical.
- Cranelift or LLVM from the same IR (more control, much more work).
- wasm as the portable object format (already a target for the interpreter build, could become a
  compile target instead).

Per-feature compatibility ledger, to start now and keep updated as features land:
- Reference counting and `release_cascade`: fine, becomes calls into a small C runtime library.
- Descriptor table: a static table in the binary.
- Register allocation and spilling: irrelevant under C, variables become C locals and the C compiler
  allocates.
- Builtins and the fallible status convention: plain C functions and a runtime-state field.
- Coroutines (planned, `plans/IO_DESIGN.md`): the hard one under C. Options are fiber libraries
  (ucontext/makecontext, minicoro-style), or a CPS/state-machine lowering. Assess before the
  coroutine primitive's semantics are frozen, so the primitive stays implementable both ways.
- General rule: avoid any feature that requires runtime code generation or introspection of the
  interpreter, either breaks AOT.

## Compiler decorators

A decorator syntax that passes metadata or flags to the compiler rather than doing anything at
runtime. Example shape: `@builtin(id = 25)` on a function declaration makes calls to it lower
directly to that builtin, and a placeholder marker (an `@extern`-like flag, or a rule for bodyless
declarations) states that the body is not implemented in this block.

Why it matters: today builtins are bound through a hardcoded `Builtin::from_name` table in the
compiler. Decorators would move the binding into prelude source
(`@builtin(id = 25)` on `fn __parse_int(s: String) -> Int`), making the prelude self-describing and
the compiler table generic. The same mechanism generalizes to later needs: `@inline` hints, `@test`,
ABI/extern declarations for AOT, optimization pragmas.

Key questions: the initial decorator set (builtin binding plus a placeholder marker may be enough),
compiler-reserved only versus user-extensible later, how unknown decorators are treated (error,
probably), and the surface syntax (a Python-style `@name(args)` line above the declaration fits the
language).

## Static imports and a parallel front end

A module system with static imports, designed so source processing can be parallelized and so memory
per imported module is bounded.

Key questions:
- Parallelism boundary: lexing and parsing are per-file and trivially parallel. Declaration
  collection needs a per-module export table. Type checking and monomorphization cross module
  boundaries (a generic template from one module instantiated with an importer's types), so they need
  a sequential phase or a work queue over a shared instance registry. Assess up to which level
  parallelism pays.
- Retention per level: after a module is processed, decide what is kept. The whole AST, or only
  exported signatures plus typed IR of its functions, or only the declarations the importer's dep
  graph actually references. Generic templates must stay at source/AST level until instantiated,
  which bounds how much can be dropped.
- Dep pruning: keep only the transitively referenced declarations of an import.
- Interactions: the prelude is currently prepended source text, and monomorphization dedup
  (`instantiated` set) would need to be cross-module.

## Inlining, unrolling, and tail calls

Favorability calculations for function inlining and loop unrolling, and a decision on tail call
optimization.

Notes for the assessment: inlining and unrolling want a cost model over the typed IR (body size, call
frequency where known, argument constness feeding the existing constant folding). Inlining composes
with folding and with refined types, since an inlined constant argument narrows the body. TCO is
partly a language-semantics decision rather than a pure optimization: a guaranteed tail-call rule
changes stack-depth guarantees and enables recursive styles, an opportunistic one does not. The
fixed-size frame model makes self-tail-calls cheap (reuse the frame) and general cross-function TCO
harder. Decide guarantee versus opportunistic explicitly.

## Refined types

Types narrowed beyond their base shape and tracked by the compiler: variant narrowing (after a
`case Ok(v)` arm the value is known to be `Ok`), integer value ranges (an Int known in 0..255),
non-emptiness, and similar facts. Effectively an extension of constant folding into a lattice of
flow-sensitive facts, serving both correctness (dead-arm detection, bounds-check elision with proof,
narrowing-based diagnostics) and optimization.

Open decisions, deliberately unmade:
- Internal-only versus user-visible syntax. Internal analysis can evolve freely. User syntax (a
  parameter annotated `Int in 0..255`, or refined aliases) makes refinements part of the language
  contract and freezes their semantics.
- Which borders refinements may cross. If inferred refinements flow across function boundaries,
  changing a function body can implicitly change its inferred contract and break callers at compile
  time. Options: refinements sealed at declared signatures (annotations are the contract, inference
  narrows only locally), whole-program inference (maximum optimization, unstable contracts), or
  inference with explicit opt-in at exports.
- Relationship to `match` exhaustiveness (already implemented) and to array bounds checks.

## Async runtime survey follow-ups

Extend `plans/IO_DESIGN.md` with how production runtimes actually behave, before the scheduler is
designed.

- Node/libuv: network I/O uses the platform poller (epoll, kqueue, IOCP), but file I/O runs on a
  blocking thread pool (default four threads, `UV_THREADPOOL_SIZE`), including on Windows. "Async
  files" in most runtimes are sync-on-a-thread. Confirms the files-stay-blocking decision, worth
  documenting properly with sources.
- Go's blocked-syscall trick: a goroutine enters a syscall on its OS thread, and the runtime monitor
  (sysmon) detects a syscall blocked beyond roughly 20 microseconds and hands the processor to
  another thread so other goroutines keep running. Assess whether a native build wants an analog
  under the capability layer (a small thread pool serving the same role, mainly for files).
- io_uring as a Linux fast path, IOCP specifics on Windows, and what a wasm backend maps Pending to
  (the JS event loop).
- Cancellation and timeout idioms across runtimes (tokio's drop-based cancellation, Go's context,
  structured concurrency in Java/Kotlin), feeding the eventual `spawn` design.
