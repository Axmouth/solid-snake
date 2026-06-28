# Memory Management — Reconciliation & Decisions

**Status:** synthesis layer over four folded design conversations.
**Sources:** [RC.md](RC.md) · [GC.md](GC.md) · [RUNTIME_DESCRIPTORS.md](RUNTIME_DESCRIPTORS.md) · [../DESIGN_NOTES.md](../DESIGN_NOTES.md)
**Purpose:** the sources were written independently and overlap, agree, and in
a few places *conflict*. This doc records what is settled across them, where they
disagree and how to resolve it, how it maps onto the current code, and a single
dependency-ordered build sequence. Read this first; the sources are the detail.

**Source recency matters.** Most-recent-first the order is:
**[../DESIGN_NOTES.md](../DESIGN_NOTES.md)** (newest, broadest synthesis) → `RC.md` →
`GC.md` → `RUNTIME_DESCRIPTORS.md` (oldest). The trajectory on the *default* memory
strategy runs cleanly from GC-leaning (oldest) → **RC-first + cycle collection (newest
two docs)**. The latest and most complete doc lands squarely on RC-first, which settles C1.

**On scope / ambition.** Sequencing below is *ordering, not cutting*. There is no
"post-v1, don't attempt it" tier here — every item is in scope; phases just record what
unblocks what. We plan ambitiously and build in dependency order.

**Guiding principle (user, overriding):** *the application programmer — whoever writes code
in the derived high-level language — should not have to think about memory management, as
much as possible.* (This is about the end-language user, not the VM/compiler author.) It is
a tie-breaker for every decision below.

The default path must require **zero** memory thinking: no annotations, no manual
retain/release, no required `weak`, no forced allocation-mode choice — and it must still be
correct and leak-free. Everything explicit is **strictly opt-in**: available for control,
optimization, or resource handling, but never necessary to write a working program.

Concretely:
- **The cycle collector is on by default** — arbitrary graphs/cycles "just work"; the user
  never *has* to reason about them.
- **Weak references are opt-in optimization, never required** to avoid leaks. If a program
  *needs* a `weak` to not leak, that's a failure of this principle.
- **`Ref<T>` is the implicit default; `Owned<T>` surfaces only at thread boundaries** — and
  even there, prefer inference / `freeze()` over forcing the user to pick an allocation mode.
- **Compiler-inserts `retain`/`release`/`kill`** — never hand-written.
- **Opt-in explicit controls are welcome, not discouraged:** `using`/`with`, `defer`,
  explicit `drop`, `Owned`/arenas, regions. They give the user *more* power when they want
  determinism, resource handling, or speed — the rule is only that the *baseline* never
  forces them.
- **Resources are the honest carve-out.** Files/sockets/locks still need explicit
  `defer`/`with`/`close` (#13) — but that's resource lifetime, not memory bookkeeping, and
  it's still opt-in sugar the programmer reaches for. Memory stays invisible; resources stay
  explicit. Keep that boundary crisp so "invisible memory" remains a real promise.

---

## 0. The one insight that unifies all three

Every strategy the three docs discuss — reference counting, tracing GC, recursive
`drop` of nested structures, ref-aware memcpy — needs the **same** runtime fact:
*given a heap allocation, which of its bytes are pointers, and what does each pointer mean?*

- RC needs it to recursively `release` the children of a dying object ([RC.md §1.3](RC.md)).
- Tracing GC needs it to walk edges from a live object ([GC.md "Approach A"](GC.md)).
- Recursive `drop`/finalization needs it to clean up nested structures ([RUNTIME_DESCRIPTORS.md §3](RUNTIME_DESCRIPTORS.md)).

That fact is the **descriptor**. So the descriptor table is not an RC feature or a GC
feature — it is the shared substrate, and it should be built **strategy-agnostic** and
**first**. This resolves the original "why did I need type/function descriptors and
finalizers" question: descriptors are what make *any* automatic cleanup of nested/typed
data possible at the VM layer, and the finalizer is just the descriptor's optional
`FuncId` into the function table.

```
heap allocation ──desc_id──▶ Descriptor table ─┬─ pointer layout (offsets + per-ptr kind)
                                               └─ finalizer: Option<FuncId> ──▶ Function table
```

---

## 1. Settled across all three sources (treat as decided)

These appear in two or three docs with no contradiction. Build to them.

1. **Raw/pointer register split.** Arithmetic touches `raw[]`, pointers touch `ptr[]`;
   GC/RC only ever inspects `ptr[]`. ([GC.md "Problem 1"](GC.md)) — *already started in
   code, commit `5055c86`; `RegisterFile` already has `raw` and `ptr` arrays.*
2. **Pointers are handles, not raw addresses.** `0 = null`, `handle = section_idx + 1`,
   optional high-bit tag for robustness. ([GC.md §2](GC.md))
3. **8-byte alignment rule** for all references and ref load/store offsets. ([GC.md "Alignment"](GC.md))
4. **Per-allocation descriptor** carrying size, pointer layout, and optional finalizer.
   ([GC.md "Typed"](GC.md) ≈ [RUNTIME_DESCRIPTORS.md §3](RUNTIME_DESCRIPTORS.md))
5. **Function table indexed by `FuncId`** with `entry_pc`/`nparams`/`nlocals`; `CALL`
   allocates a frame sized by callee metadata. References use `FuncId`, never raw
   bytecode offsets. ([RUNTIME_DESCRIPTORS.md §6, §14](RUNTIME_DESCRIPTORS.md))
6. **First GC is non-moving, stop-the-world, mark-sweep.** Handles make moving GC
   *possible later* but unnecessary now. ([GC.md "GC Algorithm"](GC.md), [RUNTIME_DESCRIPTORS.md §17](RUNTIME_DESCRIPTORS.md))
7. **Destructor ≠ finalizer.** Destructors are deterministic (resources, compiler-inserted
   `drop` at last use); finalizers are best-effort GC safety nets (at-most-once, unordered,
   may never run — never rely on them for correctness). ([RUNTIME_DESCRIPTORS.md §5](RUNTIME_DESCRIPTORS.md), [RC.md §9.2](RC.md))
8. **Scope tree stays compile-time only.** Runtime cleanup uses CFG + liveness + last-use,
   not lexical scope; no runtime scope enter/exit, no heap "eviction tables."
   ([RUNTIME_DESCRIPTORS.md §10, §12](RUNTIME_DESCRIPTORS.md))
9. **The VM provides mechanisms; the frontend picks policy.** RC vs GC vs regions,
   whether finalizers exist, ownership rules — all language-level. ([GC.md "Context"](GC.md),
   [RUNTIME_DESCRIPTORS.md §16](RUNTIME_DESCRIPTORS.md))
10. **No cross-thread GC references.** Threads communicate via the separate atomic shared
    pool (see [../CONCURRENCY.md](../CONCURRENCY.md)), not shared GC handles. ([GC.md caveat 6](GC.md))
11. **`Ref<T>` vs `Owned<T>` is the linchpin.** `Ref<T>` = ordinary thread-local graph
    reference (RC/GC-managed, may cycle); `Owned<T>` = closed, self-contained blob with no
    external pointers, the only thing allowed to cross threads. This single distinction
    ties the memory model to the concurrency model. ([DESIGN_NOTES.md §5](../DESIGN_NOTES.md))
12. **Thread-local heap by default; message passing for cross-thread.** Normal instructions
    touch only thread-local memory; shared state only via narrow synchronized instructions;
    payloads cross as `Owned<T>` / transferable arenas. The VM makes illegal sharing
    *unrepresentable* in bytecode. ([DESIGN_NOTES.md §6, §10.3, §20.1](../DESIGN_NOTES.md))
13. **Memory is automatic; resources are explicit.** Never rely on GC/finalizers to close
    files/sockets/locks — those use `defer`/`with`/explicit `close`. Honest semantics over
    magical promises (say "acyclic dies promptly, cycles at safe points"). ([DESIGN_NOTES.md §1.2, §20.2-20.3](../DESIGN_NOTES.md))

---

## 2. Conflicts between the sources, and how to resolve them

### C1 — RC-first vs GC-first → **DECIDED: RC-first + cycle collection at safe points**
- **RC.md** (most recent) frames reference counting as *the* default, cycle collector later.
- **DESIGN_NOTES.md** §3/§18.2/§21 independently lands on the same: "RC by default,
  cycle collection at safe points, weak refs available, explicit resources."
- **GC.md** treats GC as *optional*, layered on when ownership gets awkward.
- **RUNTIME_DESCRIPTORS.md** (oldest) is the lone GC-first voice.

**Decision:** RC is the default reclamation mechanism; a **cycle collector running at safe
points** handles cyclic garbage; **weak references** are available but not mandatory; full
tracing GC is the *fallback* if RC proves too leaky/complex, not the v1 default. This
matches the documented trajectory (older GC-leaning → newer RC-first) and the user-facing
promise it enables: *"acyclic objects die promptly when their last reference drops; cyclic
garbage is reclaimed at defined collection points."*

**Why this is cheaper than it looks (the key reconciliation):** a cycle collector is
itself a *partial tracing collector* — it needs the same descriptor-driven graph walk and
root scanning a full GC needs. So the substrate (Phases 0–4 below: descriptors, handles,
register/slot split, function table, root discovery) is **identical regardless of C1**.
The RC-vs-GC choice only changes the *primary reclaim path* in Phase 5. We are not
building the machinery twice, and choosing RC-first does not strand any tracing work — it
all feeds the cycle collector. The earlier GC-first argument is therefore moot: pick RC.

**Counter-consideration kept on record:** if graph-heavy workloads make non-atomic RC
traffic or destructor cascades hurt, escalating the cycle collector toward a full tracing
GC is the escape hatch — and it reuses everything already built.

### C2 — Descriptor location: `SectionKind` enum vs `ObjHeader.desc_id`
- **GC.md** puts a `kind` (Raw / DynamicRefs / Typed{type_id}) on the section.
- **RUNTIME_DESCRIPTORS.md** puts `desc_id` in an object header + a descriptor table.

**Resolution:** these are the *same model* at different resolutions — in this VM one
allocation = one section. Unify as: **each section carries a `desc_id`; the descriptor
table entry carries the `kind`.** GC.md's `Raw` and `DynamicRefs` are just two built-in
descriptor kinds (`PlainNoPointers` and a "conservative/card-scanned" kind). Card-marking
becomes an implementation detail of the dynamic-refs descriptor kind, not a parallel
mechanism.

### C3 — Roots: pointer-register scan vs per-PC safepoint root maps
- **GC.md** says roots = scan all live `ptr[]` registers (simple; a ptr slot is *always* a
  pointer, so no per-PC bitmap needed).
- **RUNTIME_DESCRIPTORS.md** says roots = per-PC root maps marking which frame slots are
  pointers (precise; avoids retaining dead values).

**Resolution:** they solve different problems. The register split already answers
*"which slots are pointers"* statically (they're in the ptr bank). What's left is
*liveness* — a ptr slot may still hold a stale handle. **last-use `kill`/null**
([RUNTIME_DESCRIPTORS.md §9](RUNTIME_DESCRIPTORS.md)) handles that cheaply. So:
**pointer-register/slot bank + `kill`-after-last-use ≈ precise roots without per-PC
bitmaps.** Per-PC root maps become a later *optimization* (only if profiling shows
over-retention), not a prerequisite.
*Caveat:* this requires extending the raw/ptr split from the 128 fixed registers down to
**frame-local slots** when slots grow past the register file (the WIDE/extended-locals
problem) — a slot must live in ptr-space or raw-space. Keep two slot banks per frame.

### C4 — Per-pointer metadata: GC edge vs RC strong/weak
Tracing GC only needs "is this offset a traceable edge." RC additionally needs
**strong vs weak** per pointer (only decrement strong; weak goes through a control block).
**Resolution:** make the descriptor's pointer layout carry a per-pointer **kind**
(`strong` / `weak` / `owned`). GC ignores the distinction (or treats weak as non-root);
RC uses it. One descriptor format serves both. ([RC.md §3, §7](RC.md))

---

## 3. How this maps onto the current code

| Design element | Current state | Gap |
|---|---|---|
| Raw/ptr register split | `RegisterFile { raw, ptr }` exists (commit `5055c86`) | ptr bank not yet wired through call convention or any instruction |
| Handle encoding (`idx+1`, null=0) | Pointers are bare `section_idx`; `free` uses empty-Vec as null sentinel | No null handle, no tagging; see audit [F8](../../docs/ARCHITECTURE_AUDIT.md) |
| Descriptor table | none | section is `VmMemorySection { bytes }`, untyped |
| Function table / `FuncId` | IR `Call` already carries `FuncId`; VM `CALL` only moves PC | no table; frames are eager-allocated fixed-cap (audit [F4](../../docs/ARCHITECTURE_AUDIT.md)) |
| Frame-local slots sized by `nlocals` | `frame_stack: vec![CallFrame; 65536]`, each ~2 KB | **adopting `nlocals` frames directly fixes audit F4 (the ~128 MB eager alloc)** |
| `Drop` lowering | IR emits `Drop` at scope exit; `bytecode_gen.rs:480 // TODO Deallocate heap types` | no lowering; `Deallocate` opcode is untyped `free(idx)` |
| Mark-sweep / roots / safepoints | none | greenfield |

Two audit findings are *resolved for free* by this work: **F4** (function-table frames
replace the eager 64Ki×2KB allocation) and **F8**'s null-sentinel smell (proper handle
encoding). The in-flight commit `5055c86` is the first step (§1.1 above).

## 4. Connections to the other plans

- **[BYTECODE_FILE_FORMAT.md](../BYTECODE_FILE_FORMAT.md):** the function table and
  descriptor table are the two missing registries; that doc already reserves
  imports/exports/metadata slots. Add `Function table` and `Descriptor table` sections.
- **[IMPORT.md](../IMPORT.md):** `desc_id` and `FuncId` are module-relative → cross-module
  imports/hot-reload need relocation/linking of both id spaces. New constraint.
- **[FUSED.md](../FUSED.md):** a fused superinstruction that spans a safepoint or an
  allocation must preserve root-map / write-barrier correctness. New caveat for the fusion
  pass.
- **[CONCURRENCY.md](../CONCURRENCY.md):** consistent — the atomic shared pool is a
  *separate* heap from the GC heap; no shared GC handles (§1.10).
- **[../DEBUGGER.md](../DEBUGGER.md):** the scope tree and per-PC maps double as debug info.

---

## 5. Single dependency-ordered build sequence

Merged from the three sources' separate plans into one path. Earlier phases unblock later
ones; the RC-vs-GC decision (C1) is needed before Phase 5.

- **Phase 0 — substrate (no policy yet).** Finish the raw/ptr register split through the
  call convention; add handle encoding (`idx+1`, null, optional tag) behind helpers;
  enforce 8-byte alignment for ref ops. *(Resolves audit F8.)*
- **Phase 1 — function table & frames.** Add the function table; make `CALL` allocate a
  frame sized by `nlocals`; treat registers as frame-local slots. Naive `nlocals = max_var_id + 1`.
  *(Resolves audit F4.)*
- **Phase 2 — wide/extended slots.** Add WIDE operands when a function needs >64 slots;
  keep ptr/raw split at slot level.
- **Phase 3 — liveness, kill, deterministic drop.** CFG + liveness + last-use; insert
  `kill`/null after last use; insert `drop` for resource types only (not GC objects).
  Move `Drop` insertion off lexical scope. *(Replaces the `bytecode_gen.rs:480` TODO.)*
- **Phase 4 — descriptor table + descriptor-based alloc.** Section gets `desc_id`;
  descriptor table with pointer layout (offsets + per-ptr kind) + optional finalizer
  `FuncId`. `obj.new desc_id, size`. *(This is the core of the reconstructed idea.)*
- **Phase 5 — RC + cycle collection (C1 decided).** Primary reclaim: retain/release with
  the safe field-store protocol (`retain new; old = field; field = new; release old`),
  descriptor-driven recursive release on zero, iterative release queue to avoid cascade
  recursion. Then weak references (control-block / nulling) for explicit backedges. Then a
  **safepoint cycle collector** (trial-deletion / trace over RC objects) reusing the
  Phase 4 descriptors + Phase 0–1 root discovery. Triggers: allocation pressure, N
  decrements, explicit `collect_cycles()`, task/frame boundary.
- **Phase 6 — verifier.** Enforce register-class, section-kind, alignment, raw-vs-ref
  separation at load time (so bad bytecode errors instead of corrupting the heap).
- **Phase 7 — finalizers (only if needed).** Optional finalizer `FuncId` in descriptors +
  delayed at-most-once finalization queue.
- **Phase 8 — optimization.** Slot reuse by live intervals; per-PC root maps if
  over-retention shows up; typed layouts for hot objects; later: generational/incremental
  GC (write-barrier hook reserved now as a no-op), regions, indirect calls/vtables/closures.

---

## 6. Decision ledger

Choices need to be made — so here they are, with recommendations. **Locked** = settled by
the sources; **Recommend** = my pick, change if you disagree; **Your call** = genuinely a
language-facing taste decision.

| # | Decision | Status | Pick / rationale |
|---|---|---|---|
| C1 | Default memory strategy | **Locked** | RC + safepoint cycle collection; tracing GC as fallback (§2). |
| — | Atomic vs non-atomic RC | **Recommend** | **Non-atomic.** Thread-local heap (settled #12) means refcounts are never touched cross-thread; `Owned<T>` transfer moves ownership, not shared counts. Atomics only if that invariant ever breaks. |
| — | Descriptor pointer metadata | **Locked** | Per-pointer kind (strong/weak/owned) so one descriptor serves RC + cycle collector + future GC (C4). |
| — | Tagged handles | **Recommend** | **Yes, reserve the tag now.** Cheap, and it's the foundation for both use-after-free detection and any future conservative scan. ([GC.md §2](GC.md)) |
| — | `DynamicRefs`/card-marking | **Recommend** | **Defer the card-marked dynamic kind; start `Typed`-only.** Once the compiler emits descriptors, layouts are known, so `Typed` covers the cases; add `DynamicRefs` only if untyped/blob graphs appear. Avoids real complexity early. |
| — | Generation counters in handles | **Recommend** | **Yes, fold into the tagged handle payload** `(tag, generation, index)` — catches use-after-free from section reuse, which already exists today. |
| — | Cross-module `desc_id`/`FuncId` | **Open** | Needs a relocation/link step; design alongside [../IMPORT.md](../IMPORT.md) + [../BYTECODE_FILE_FORMAT.md](../BYTECODE_FILE_FORMAT.md). Not blocking single-module work. |
| — | `defer`/`using` in the language | **Your call** | Drives drop-insertion (Phase 3). Recommend yes — it's the honest resource-cleanup story (#13) and lowers cleanly to explicit cleanup on all exits. |
| — | `Owned<T>` creation model | **Your call** | `OwnedArena` first (enforceable closure, zero-copy transfer), `freeze()` convenience later. ([DESIGN_NOTES.md §5.4](../DESIGN_NOTES.md)) |
