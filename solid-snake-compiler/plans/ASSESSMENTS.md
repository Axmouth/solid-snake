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
  coroutine primitive's semantics are frozen, so the primitive stays implementable both ways. This is
  the one planned feature that genuinely constrains the coroutine API design; keep it C-fiber-able.
- Preemption fuel checks (planned, `plans/IO_DESIGN.md`): AOT-clean by construction, because the
  checks are compiler-inserted in the IR rather than fused into the interpreter loop — under C each
  lowers to a decrement-and-branch calling the fiber yield.
- General rule: avoid any feature that requires runtime code generation or introspection of the
  interpreter, either breaks AOT.

### Builtin and runtime portability (the real open question)

Builtins today are Rust functions that manipulate the interpreter directly (read R1.., allocate rc
strings on `VmHeap`, write R0). Under a C transpile there is no VM, no registers, no
`VmInterpretedExecutor`, so builtins cannot be reused as-is. Two things need a per-target
implementation: the **runtime core** (heap, reference counting, `release_cascade`, descriptors,
alloc, string layout) and the **builtins** on top of it. Neither is optional; every target needs a
heap and RC. The design question is how to avoid an N-builtins by M-targets reimplementation blowup.

Options considered (leaning noted, not decided):

1. **Reimplement builtins per target.** Each backend has its own copy. Simple, but painful and
   drift-prone unless the builtin *set* is small. Current honest lean: with the thin-primitives
   principle keeping builtins to a handful of syscall/heap/string ops, "reimplement per target" is a
   bounded job (a few functions in Rust for the interpreter, a few in C for the transpile), not
   open-ended. This may genuinely be easier than the abstraction approaches below.
2. **Ship the VM as a Rust library the transpiled output links.** Rejected as real AOT: it bundles
   the whole interpreter (heap, RC, dispatch) into the "compiled" program, and builtins still speak
   the register ABI, so it is a VM-shaped runtime, not a native one.
3. **Generalize the builtin/runtime boundary behind an abstract interface** (a runtime trait: alloc,
   read-arg, write-ret, heap access) so one builtin *source* works against the interpreter impl or a
   C-runtime impl. Costs an indirection layer; must be monomorphized/inlined so the interpreter hot
   path pays nothing, and risks `unsafe`/vtable creep if done carelessly. The clean version: builtins
   never touch registers directly, only the runtime interface.
4. **A small hand-written C runtime library + builtins in C for that target.** Two total
   implementations (Rust interpreter, C transpile), not N by M, if the set stays small.

Key realization tying this to decorators: `@builtin(id = ...)` decouples the *language-side*
declaration of a builtin (its prelude signature and which primitive it is) from its *implementation*
(which lives per target). The prelude stays target-agnostic; each backend provides implementations
for the declared builtin ids. So **decorators declare the builtin ABI at the language level, and each
target implements that ABI** — which is the bridge between the decorator work and multi-target
builtins, and is what makes "reimplement per target" a small, clean job rather than a mess. The
whole thing hinges on keeping the builtin set genuinely thin (the I/O design already commits to
this).

## Compiler decorators

The design is now settled and lives in `plans/DECORATORS.md`. That doc is the reference; the notes below
are the earlier assessment that led to it, kept for the reasoning. Verdict in short: a reserved
`@intrinsic.builtin("symbol")` binding (symbol optional, defaults to the function name, symbol not number) with
a required `...` stub body, plus a flat `@name` family for user hints, doing this before the file and TCP
builtins.

A decorator syntax that passes metadata or flags to the compiler rather than doing anything at
runtime. Example shape: `@builtin(id = 25)` on a function declaration makes calls to it lower
directly to that builtin, and a placeholder marker (an `@extern`-like flag, or a rule for bodyless
declarations) states that the body is not implemented in this block.

Why it matters: today builtins are bound through a hardcoded `Builtin::from_name` table in the
compiler. Decorators would move the binding into prelude source
(`@builtin(id = 25)` on `def __parse_int(s: String) -> Int`), making the prelude self-describing and
the compiler table generic. The same mechanism generalizes to later needs: `@inline` hints, `@test`,
ABI/extern declarations for AOT, optimization pragmas.

Assessment: this is judged a better design than the current hardcoded `Builtin::from_name` match,
which couples every builtin name to a compiler-internal enum arm. Decorators make the prelude
self-describing (the builtin's signature and its binding live together in source) and the compiler's
binding table generic, and they become the language-level declaration of the builtin ABI that each
compile target implements (see the AOT builtin-portability section above). The exact spelling
(`@builtin(id = 25)` was a rough sketch; the name, and whether the binding is an id, a symbol, or a
string, are all open) matters less than the shape: a metadata annotation on a declaration that the
compiler reads.

Key questions: the initial decorator set (builtin binding plus a placeholder/`@extern` marker for a
bodyless declaration implemented elsewhere may be enough to start), compiler-reserved only versus
user-extensible later, how unknown decorators are treated (error, probably), and the surface syntax
(a Python-style `@name(args)` line above the declaration fits the language). Do NOT design a general
user macro/attribute system now; the narrow compiler-reserved version is the win. Route-style
decorators for the eventual web framework (see static imports below) are a plausible later user of
the same mechanism, but not a driver for the first version.

Sequencing: worth doing before the file and TCP builtins land, so those bind through the clean
mechanism instead of growing the `from_name` table and migrating later.

## Static imports, a standard library, and an idiomatic server

The guiding light for the web server is not the minimal version that merely works, but a sample that
*feels* like the language can do it properly: importing a `net`/`http` module from a standard library,
so a user reads it and thinks "I could build something here," not "this is a hardcoded demo." That
target implies real features, which we do not force early but design toward:

- **Static imports and a module system** — so `import std/net` (or similar) is a real thing, not
  everything prepended like the current prelude. The prelude becomes the always-imported core; the
  rest of std (`net`, `http`, later more) is imported on demand.
- **A standard library layout** — an embedded std tree (`plans/ROADMAP_GENERICS_STDLIB.md` Phase B
  began this) where `http` is ordinary Solid Snake code over the `net` types over the TCP primitives,
  proving the thin-primitives principle end to end.
- **Ergonomic surface, plausibly decorators** — e.g. route registration for the http framework could
  use the decorator mechanism (a `@route("/path")` on a handler), which is why decorators and this
  item are linked. Not a first-version driver, but the kind of thing that makes the sample feel like a
  real language rather than a syscall demo.

The point: assess these as "with our premises and design, what does an idiomatic
import-a-module-and-serve setup look like," and build toward it deliberately, rather than shipping the
smallest thing that opens a socket. It is fine for this to take time; the first server can be
single-connection and small, but the *shape* (std import, http-over-net-over-tcp, room for route
sugar) should be the one we are aiming at.

### Module system design (the front-end mechanics)

A module system with static imports, designed so source processing can be parallelized and so memory
per imported module is bounded. Design the *semantics* first (visibility/exports, the ownership gate
already noted for `extend`, cyclic imports, how std is resolved), and treat parallelism as a
nice-to-have that falls out later rather than a driver.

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
