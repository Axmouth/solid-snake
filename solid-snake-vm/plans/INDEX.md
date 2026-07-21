# VM plans index and reconciliation

The map of this folder, plus how it relates to `solid-snake-compiler/plans/`. Read this first to
navigate the design corpus. Several of these docs predate features that now exist, so each entry
carries a status: BUILT (realized in code, with a pointer), PARTIAL (some realized), or VISION
(designed, not built). New design files should be added here so nothing is forgotten.

There are two plans folders and they serve different layers. `solid-snake-vm/plans/` is the
runtime and machine foundation, older but load-bearing. `solid-snake-compiler/plans/` is the
front end and the recent feature arcs. Where both describe one topic, this index names the pair so
the two do not drift.

## The runtime foundation (this folder)

- **DESIGN_NOTES.md** (the bible). Memory models, the type system character (nominal for identity
  and authority, structural for data, traits for behavior), the `Owned<T>` versus `Ref<T>`
  sendability lever, spawn-returns-endpoints, channels and message passing as the safe default,
  implied parallelism, object identity and transfer, FFI, the file format, imports, debuggability,
  error handling, safety boundaries, a v1 scope, and open problems. Status: VISION, and it is the
  parent of most other docs here. The memory-direction section (RC by default, cycle collection at
  safepoints, weak refs, explicit resource cleanup) is BUILT in part: RC and the descriptor-driven
  release cascade exist (`solid-snake-vm/src/executor/interpreted/` and the `memory/` subfolder),
  the cycle collector does not.

- **INSTRUCTION_SET_DOCTRINE.md**. The four-layer admission rule (opcode, builtin, std function,
  host function) that keeps the VM language-neutral. This is the standing answer to "the VM is
  becoming language-shaped": a capability earns an opcode only if it is irreducible and needs no
  outside world, otherwise it is a builtin, a std function, or a host function reached through a
  reserved function id. Status: PARTIAL. The layering is largely honored, and reserved-id builtin
  dispatch exists (`FUNC_BUILTIN_FLAG`, the builtin table in
  `solid-snake-vm/src/executor/interpreted/builtins.rs`). Not yet done: moving the typed print
  family out to one host `write` plus std-level formatting, so adding read, time, or random never
  touches the ISA. This is the doc to execute for the VM-neutrality thread.

- **BUILTIN_FUNCS.md**. The in-VM calling convention for builtin and host functions (naming,
  dispatch, the reserved-id path). Status: BUILT for the current builtins, and it is the wiring
  that INSTRUCTION_SET_DOCTRINE's layers 2 and 4 sit on.

- **NATIVE_EXTENTIONS.md**. The cross-language native extension ABI: a C-ABI function shape, a
  register and memory-segment calling convention, async-by-default with an `op_id` plus `poll`
  over an `OpTable`, capability handles, and load-time registration. Status: PARTIAL. The
  op_id-plus-poll completion model is BUILT as the handle-table and `__poll` substrate (the I/O
  arc, `solid-snake-vm/src/executor/interpreted/handles.rs`, and `plans/IO_DESIGN.md`). Not built:
  the C-ABI extension registration that lets a foreign library add builtins. This is the doc for
  the "a language or layer adds its own builtins" thread.

- **CONCURRENCY.md**. The intrinsically-safe multicore model. A shared memory pool reachable only
  through a separate atomic-instruction opcode group, so normal instructions structurally cannot
  touch shared memory and races and aliasing are impossible by construction, plus swappable
  read-only segments for bulk transfer. Status: VISION. This is the low-level mechanism under
  DESIGN_NOTES sections 5, 8, 9, and 11 (Owned/Ref, channels, implied parallelism, transfer). Open
  in the doc: the formal memory model, shared-slot allocation, and segment reuse.

- **IMPORT.md**. VM load-time module linking: `CallImport`, export and import tables, relocation
  versus a call table, and hot reload. Status: VISION. This is a different layer from the
  compiler's `import std.http`, which is compile-time AST inclusion. See the divergence note below.

- **REWRITE_ENGINE.md**. A generic pattern-match-and-replace engine for optimization, meant to run
  over decoded bytecode and IR (and maybe AST). Peephole, fusion, and classic passes are rulesets
  on it. Status: VISION. FUSED.md is one ruleset.

- **FUSED.md**. Fused instructions: combine hot instruction sequences into single closures to cut
  dispatch and register traffic. Status: VISION, and a consumer of REWRITE_ENGINE.

- **BYTECODE_FILE_FORMAT.md**. The on-disk module structure. Status: VISION, and it underpins
  IMPORT.md and separate compilation.

- **EMBEDDING.md**. Using the VM as a scripting engine inside a host application, with the role
  split between host and VM. Status: VISION.

- **DEBUGGER.md**. Breakpoints, stepping, call-stack inspection. Status: VISION.

- **ERRORHANDLING.md**. Empty placeholder. The realized error-handling design lives in
  `solid-snake-compiler/plans/ERROR_HANDLING.md` (Result, Option, `?`, traps). This file should be
  deleted or made a pointer.

- **memory/** subfolder. OVERVIEW.md (reconciliation and decisions), RC.md, GC.md,
  DESCRIPTOR_TABLE.md, RUNTIME_DESCRIPTORS.md. The concrete memory-management plans. Status: BUILT
  in large part (RC, descriptor table, release cascade), with the optional GC as VISION.

## Overlaps and divergences to resolve

- **Two meanings of "import".** The compiler's `import std.http` (`compiler/plans/MODULES.md`) is
  compile-time AST inclusion into one program. The VM's IMPORT.md is load-time linking of
  separately compiled bytecode modules with hot reload. Both are valid and complementary: MODULES
  is the source-level namespace, IMPORT is the binary-level linker, and the seam between them is
  the id-freeze point MODULES already names as where separate compilation could land. The reconcile
  action is to state this layering explicitly in both docs so the shared word does not read as one
  unbuilt-versus-built feature.

- **Concurrency split across folders.** `compiler/plans/IO_DESIGN.md` designs single-threaded M:N
  green threads (BUILT: coroutines, the scheduler, `plans/COROUTINES.md`) and treats multicore as a
  deferred secondary axis. This folder's CONCURRENCY.md and DESIGN_NOTES sections 5 through 11
  design the multicore safety model (VISION). They do not conflict, they stack: green threads are
  the within-a-core concurrency, the atomic pool plus Owned/Ref plus channels are the across-core
  story. The reconcile action is one cross-reference so a reader of either finds the other.

- **The builtin layering is described in three places.** INSTRUCTION_SET_DOCTRINE (what belongs
  where), BUILTIN_FUNCS (how it is called), and the compiler's `plans/BUILTINS.md` plus the
  `@intrinsic.builtin` decorator (how the front end exposes it). These agree and should keep
  cross-references, since the acceleration idea below adds a fourth touch point.

## Live threads from recent sessions, and where they are already answered

- **VM neutrality / pluggable builtins** is INSTRUCTION_SET_DOCTRINE plus NATIVE_EXTENTIONS, not a
  new design. The work is executing them: finish the reserved-id migration, then add the C-ABI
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
  from INSTRUCTION_SET_DOCTRINE and the compiler's decorator docs.
