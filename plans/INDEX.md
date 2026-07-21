# Plans index and reconciliation

One `plans/` folder at the repo root is the single source of truth for design docs, covering both
the compiler front end and the VM runtime. It was consolidated from two former folders
(`solid-snake-compiler/plans/` and `solid-snake-vm/plans/`). Read this index first to navigate.

Each runtime-foundation entry carries a status, since several predate features that now exist:
BUILT (realized in code, with a pointer), PARTIAL (some realized), or VISION (designed, not built).
When you add a design file, add a line here so nothing is forgotten.

## Front end and recent arcs (compiler side)

Mostly current and self-describing. Grouped by theme.

- **Language surface**: PARSER, FUNCTIONS, TYPES_AND_OBJECTS, INTERFACES, GENERIC_TYPES,
  GENERIC_PROTOCOLS, MATCH_MATRIX, DECORATORS, SYNTAX_POLISH, OVERLOADED_CONSTRUCTORS.
- **Lowering and codegen**: LOWERING, CODEGEN, BUILTINS (front-end builtin exposure),
  NATIVE_BACKEND, KNOWN_BUGS (the fixed-bug ledger, Bugs 1 through 10).
- **Errors and I/O**: ERROR_HANDLING (Result, Option, `?`, traps), FILE_IO, TCP_NETWORKING,
  IO_DESIGN (the single-threaded concurrency and reactor design), COROUTINES (green threads, BUILT).
- **Collections and data**: MAP_ITERATION, NON_STRING_MAP_KEYS, GROWABLE_BUFFER (stride-generic
  growable backing plus programmable strings; stages 1a and 1b BUILT and reviewed).
- **Modules and stdlib**: MODULES (compile-time AST imports, BUILT v1), HTTP (std.http, BUILT),
  WEB_SERVER_TARGET, ROADMAP_GENERICS_STDLIB, TEST_HARNESS, ASSESSMENTS (the futures ledger).
- **Performance**: PROFILING (HTTP server profiling method and findings, single-core throughput and
  memory, the harness in `tools/profiling/`), RC_ELISION (the ownership-oracle model, move and
  borrow elision BUILT with the edge-case ledger), INLINING (the assessment that inlining plus
  unrolling plus fusion is the dispatch-count lever, VISION).

## Runtime foundation (VM side), with build status

- **DESIGN_NOTES.md** (the bible). Memory models, the type system character (nominal for identity
  and authority, structural for data, traits for behavior), the `Owned<T>` versus `Ref<T>`
  sendability lever, spawn-returns-endpoints, channels and message passing as the safe default,
  implied parallelism, object identity and transfer, FFI, the file format, imports, debuggability,
  error handling, safety boundaries, a v1 scope, and open problems. Status: VISION, and it is the
  parent of most other runtime docs. Its memory-direction section (RC by default, cycle collection
  at safepoints, weak refs, explicit resource cleanup) is BUILT in part: RC and the
  descriptor-driven release cascade exist (`solid-snake-vm/src/executor/interpreted/` and the
  `memory/` subfolder), the cycle collector does not.

- **INSTRUCTION_SET_DOCTRINE.md**. The four-layer admission rule (opcode, builtin, std function,
  host function) that keeps the VM language-neutral. The standing answer to "the VM is becoming
  language-shaped": a capability earns an opcode only if it is irreducible and needs no outside
  world, otherwise it is a builtin, a std function, or a host function reached through a reserved
  function id. Status: PARTIAL. The layering is largely honored, and reserved-id builtin dispatch
  exists (`FUNC_BUILTIN_FLAG`, the builtin table in
  `solid-snake-vm/src/executor/interpreted/builtins.rs`). Not yet done: moving the typed print
  family out to one host `write` plus std-level formatting, so adding read, time, or random never
  touches the ISA. This is the doc to execute for the VM-neutrality thread.

- **BUILTIN_FUNCS.md**. The in-VM calling convention for builtin and host functions (naming,
  dispatch, the reserved-id path). Status: BUILT. Dispatch now runs through a per-executor
  registry (BUILTIN_REGISTRY.md, BUILT), so a host can add or override a builtin without editing
  the core.

- **BUILTIN_REGISTRY.md**. The pluggable builtin registry: dispatch is a table lookup, the core
  installs a default set, a host extends or overrides it. Status: BUILT (in-process Rust handlers;
  the cross-language C-ABI stays NATIVE_EXTENTIONS's future).

- **NATIVE_EXTENTIONS.md**. The cross-language native extension ABI: a C-ABI function shape, a
  register and memory-segment calling convention, async-by-default with an `op_id` plus `poll`
  over an `OpTable`, capability handles, and load-time registration. Status: PARTIAL. The
  op_id-plus-poll completion model is BUILT as the handle-table and `__poll` substrate (the I/O
  arc, `solid-snake-vm/src/executor/interpreted/handles.rs`, and IO_DESIGN.md). Not built: the
  C-ABI extension registration that lets a foreign library add builtins. This is the doc for the
  "a language or layer adds its own builtins" thread.

- **CONCURRENCY.md**. The intrinsically-safe multicore model. A shared memory pool reachable only
  through a separate atomic-instruction opcode group, so normal instructions structurally cannot
  touch shared memory and races and aliasing are impossible by construction, plus swappable
  read-only segments for bulk transfer. Status: VISION. This is the low-level mechanism under
  DESIGN_NOTES sections 5, 8, 9, and 11 (Owned/Ref, channels, implied parallelism, transfer). Open
  in the doc: the formal memory model, shared-slot allocation, and segment reuse.

- **IMPORT.md**. VM load-time module linking: `CallImport`, export and import tables, relocation
  versus a call table, and hot reload. Status: VISION. A different layer from MODULES.md, which is
  compile-time AST inclusion. See the divergence note below.

- **REWRITE_ENGINE.md**. A generic pattern-match-and-replace engine for optimization, meant to run
  over decoded bytecode and IR (and maybe AST). Peephole, fusion, and classic passes are rulesets
  on it. Status: VISION. FUSED.md is one ruleset.

- **FUSED.md**. Fused instructions: combine hot instruction sequences into single closures to cut
  dispatch and register traffic. Status: VISION, a consumer of REWRITE_ENGINE.

- **BYTECODE_FILE_FORMAT.md**. The on-disk module structure. Status: VISION, underpins IMPORT.md
  and separate compilation.

- **EMBEDDING.md**. Using the VM as a scripting engine inside a host application, with the role
  split between host and VM. Status: VISION.

- **DEBUGGER.md**. Breakpoints, stepping, call-stack inspection. Status: VISION.

- **memory/** subfolder. OVERVIEW (reconciliation and decisions), RC, GC, DESCRIPTOR_TABLE,
  RUNTIME_DESCRIPTORS: the concrete memory-management plans. Status: BUILT in large part (RC, the
  descriptor table, the release cascade), with the optional GC as VISION.

## Overlaps and divergences to resolve

- **Two meanings of "import".** MODULES.md's `import std.http` is compile-time AST inclusion into
  one program. IMPORT.md is load-time linking of separately compiled bytecode modules with hot
  reload. Both are valid and complementary: MODULES is the source-level namespace, IMPORT is the
  binary-level linker, and the seam between them is the id-freeze point MODULES already names as
  where separate compilation could land. Reconcile action: state this layering in both docs so the
  shared word does not read as one unbuilt-versus-built feature.

- **Concurrency stacks, it does not conflict.** IO_DESIGN.md designs single-threaded M:N green
  threads (BUILT: coroutines, the scheduler, COROUTINES.md) and treats multicore as a deferred
  secondary axis. CONCURRENCY.md and DESIGN_NOTES sections 5 through 11 design the multicore safety
  model (VISION). Green threads are the within-a-core concurrency, the atomic pool plus Owned/Ref
  plus channels are the across-core story. Reconcile action: one cross-reference each way.

- **The builtin layering is described in three places.** INSTRUCTION_SET_DOCTRINE (what belongs
  where), BUILTIN_FUNCS (how it is called), and BUILTINS plus the `@intrinsic.builtin` decorator
  (how the front end exposes it). These agree and should keep cross-references, since the
  acceleration idea below adds a fourth touch point.

## Live threads from recent sessions, and where they are already answered

- **VM neutrality and pluggable builtins** is INSTRUCTION_SET_DOCTRINE plus NATIVE_EXTENTIONS, not
  a new design. The work is executing them: finish the reserved-id migration, then add the C-ABI
  extension registration.

- **Intrinsically safe concurrency** is CONCURRENCY.md plus DESIGN_NOTES `Owned<T>`/`Ref<T>`,
  channels, and transfer rules. `Owned<T>` (a closed, self-contained blob that reaches nothing
  outside itself) is the sendability type the safety guarantee rests on.

- **Programmable strings and a growable buffer** connect to DESIGN_NOTES `Owned`/arena allocation
  and to IO_DESIGN's open `Bytes`/buffer-type question. The raw memory primitives
  (`Allocate`/`Deallocate`/`Memcpy`/`MemSet`, kept as opcodes by the doctrine) are the substrate a
  language-level String builder is built on.

- **Optional native acceleration with a pure-language reference, differentially tested** is a new
  idea not yet in any doc. It fits as a fifth note on the builtin layer: a function may carry both a
  language body (the spec and portable fallback) and an optional builtin override, selected at
  compile time, with an auto-generated equivalence test. It wants its own short plan, cross-linked
  from INSTRUCTION_SET_DOCTRINE and the decorator docs.
