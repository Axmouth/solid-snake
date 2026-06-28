# Bytecode VM / Language Runtime Design Notes

> Source: folded from a design conversation (descriptors, finalizers vs destructors,
> function table, frame-local slots, root maps, IR shape, module format).
> Reconciled view + decisions live in [OVERVIEW.md](OVERVIEW.md).

## Core problem

The goal is a register-based bytecode VM plus a higher-level language that can support convenient self-referential data structures: linked lists, graphs, cyclic structures, intrusive containers, etc.

The original idea was Rust-like automatic `drop` at end of scope. That breaks down without Rust-like ownership and borrowing rules.

Example problem:

* A linked list node is removed.
* If the removed node is held in a temporary, end-of-scope drop may recursively free neighbors if ownership is modeled incorrectly.
* If the node is unlinked without ever binding it to a temp, there may be no obvious value to drop.
* In graphs/cycles, scope-based cleanup cannot know whether an object is still reachable elsewhere.

Conclusion:

* **Deterministic scope cleanup requires ownership/borrow rules, reference counting discipline, explicit management, or regions.**
* **If arbitrary aliasing and cycles are allowed, tracing GC is the most natural solution.**

---

# 1. Memory management options

## Option A: Manual memory management

Pros:

* Simple VM.
* Deterministic.
* No GC pauses.

Cons:

* Unsafe by default.
* Double-free/use-after-free/leak risk.
* Hard to make “normal” graph/list code ergonomic.

This does not match the desired “it just behaves as expected” language experience.

---

## Option B: Rust-like ownership / borrow checking

Pros:

* Deterministic cleanup.
* No GC needed for most structures.
* Strong safety.

Cons:

* Requires significant type-system and compiler work.
* Self-referential/cyclic structures still often need special handling, arenas, `Rc`, `RefCell`, unsafe-like escape hatches, etc.
* The VM can remain agnostic, but the language frontend becomes complex.

This is viable only if the language is explicitly designed around ownership.

---

## Option C: Reference counting

Pros:

* Relatively easy.
* Deterministic destruction when counts hit zero.
* Works well for trees and mostly-acyclic structures.

Cons:

* Cycles leak unless cycle detection is added.
* Every assignment/mutation needs retain/release behavior.
* Finalizers/destructors remain tricky.
* Graphs are not naturally solved.

Good optional strategy, but not sufficient as the default if cyclic graphs should “just work.”

---

## Option D: Regions / arenas

Pros:

* Very fast.
* Simple bulk deallocation.
* Great for compiler phases, parsers, temporary graphs, batch computations.

Cons:

* Objects must not outlive the region.
* The frontend must enforce or document region boundaries.
* Not a general replacement for GC.

Useful as an additional allocation mode.

---

## Option E: Tracing GC

Pros:

* Cycles work.
* Linked lists, graphs, and self-references become ergonomic.
* “Unlink and forget” works.
* No borrow checker required for memory safety.

Cons:

* Non-deterministic memory reclamation.
* Requires root tracking.
* Finalizers are subtle.
* Runtime complexity increases.

This is the best match for “self-referential object types should just work.”

---

# 2. Recommended memory model

Support multiple strategies, but make tracing GC available:

1. **GC heap**

   * For general heap objects, lists, graphs, cyclic structures.
   * Memory reclamation is automatic and non-deterministic.

2. **Resource / deterministic drop values**

   * For files, sockets, locks, handles, OS resources.
   * Explicit or compiler-inserted `drop`.
   * Prefer move-only semantics for these values.
   * Do not rely on GC finalizers for important resource release.

3. **Regions / arenas**

   * Optional.
   * Useful for temporary lifetimes and compiler/runtime internals.

4. **Stack/frame locals**

   * Per-call-frame storage for locals, temporaries, and spills.
   * Not a user-visible stack language model.

This keeps the VM flexible and lets different frontends choose policies.

---

# 3. GC descriptors

The VM should not need to understand high-level language types. However, a precise GC must know where pointers are.

Use descriptors.

Each heap allocation has a header:

```rust
struct ObjHeader {
    flags: u32,
    size: u32,
    desc_id: u32,
}
```

Each descriptor describes how to trace the object:

```rust
struct Descriptor {
    kind: DescriptorKind,
    trace_info: TraceInfo,
    finalizer: Option<FuncId>,
    flags: u32,
}
```

Possible descriptor kinds:

```rust
enum DescriptorKind {
    PlainNoPointers,
    PointerOffsets,
    PointerBitmap,
    Array,
    CustomNativeTracer,
}
```

Examples:

```text
Node {
    prev: *Node,
    next: *Node,
    value: *Payload,
}
```

Descriptor:

```text
PointerOffsets [0, 8, 16]
```

The GC does not know what `Node` means. It only knows that the object has GC pointers at those offsets.

---

# 4. Descriptor registration

An obvious VM-level design is to have descriptor registration instructions or module metadata.

Possible instructions:

```text
desc.register_plain -> desc_id
desc.register_ptr_offsets [offsets...] -> desc_id
desc.register_bitmap word_count, bitmap -> desc_id
desc.register_array elem_desc_id -> desc_id
desc.register_custom tracer_id, finalizer_func_id -> desc_id
```

Allocation:

```text
obj.new desc_id, size -> rX
obj.new_array desc_id, count -> rX
```

Better long-term design:

* Descriptors live in a module section/table.
* Loader validates them.
* Bytecode refers to descriptor IDs.
* Runtime allocation stores only `desc_id` in the object header.

Avoid storing raw bytecode offsets in objects. Use `FuncId` / function table indices instead.

---

# 5. Finalizers / destructors

Important distinction:

## Destructor

Deterministic.

Used for:

* Files
* Sockets
* Locks
* External handles
* Explicit resource management

Triggered by:

* Explicit `drop`
* Compiler-inserted drop at last use
* `using` / `defer`-style constructs

Should not be tied to GC.

## Finalizer

Non-deterministic.

Triggered by:

* GC discovers object is unreachable.

Finalizers should be treated as a safety net only.

Rules:

* At most once.
* No ordering guarantees.
* May be delayed.
* May never run at process exit.
* Should be idempotent.
* Should not block.
* Should not be relied on for important external resources.
* Resurrection must be handled.

Recommended finalizer algorithm:

1. During sweep, if an unreachable object has a finalizer and was not finalized:

   * Mark it as finalization-pending.
   * Enqueue it.
   * Do not free it yet.

2. Run finalizers later at a safe point or on a finalizer thread.

3. Mark object finalized.

4. Free it during a later GC cycle if still unreachable.

Memory-only objects do not need finalizers.

---

# 6. VM call model and function metadata

Current problem:

* `CALL` only moves the program counter.
* `RETURN` restores a call frame.
* But frame size / number of locals / spills must be known before entering the function.

Solution:

Add a function table.

```rust
struct CodeObj {
    entry_pc: u32,
    nparams: u16,
    nlocals: u16,
    out_area: u16,
    flags: u16,
    name_idx: u32,
    safepoint_map_offset: u32,
}
```

`FuncId` is an index into this table.

`CALL fid, args..., dest` does:

1. Look up `CodeObj` by `fid`.
2. Allocate a new frame with `nlocals` slots.
3. Copy arguments into callee slots.
4. Save return PC and destination.
5. Set PC to `entry_pc`.

`RETURN rX` does:

1. Copy return value from callee slot `rX` to caller destination.
2. Pop frame.
3. Restore return PC.

Do not encode function definitions as executable bytecode instructions. Use metadata tables plus a bytecode blob.

---

# 7. Register VM locals and spills

Do not create heap “eviction tables.”

Use a per-frame locals array.

Even though the VM is register-based, the “registers” are indices into the current frame:

```rust
struct Frame {
    prev: *mut Frame,
    code: *const CodeObj,
    ret_pc: u32,
    ret_dest: SlotRef,
    locals: Vec<Slot>,
}
```

If a function has 77 locals, its frame has 77 slots.

The bytecode can still look register-based:

```text
add r1, r2, r3
call f, r4, r5 -> r6
```

But internally:

```text
frame.locals[1]
frame.locals[2]
frame.locals[3]
```

If the normal operand encoding only supports 64 registers, there are two main solutions.

## Option A: WIDE operands

Add a prefix to widen register indices:

```text
add r1, r2, r3
wide add r65, r66, r70
```

This is simple and flexible.

## Option B: Extended load/store

Keep core ops limited to 64 fast registers and add:

```text
ld_ext r0, slot72
st_ext slot72, r0
```

This makes extended locals explicit but adds extra instructions.

Recommended: use `WIDE` unless there is a strong reason not to.

---

# 8. GC roots and safepoints

With a per-frame locals array, GC roots are easy.

At each safepoint, the compiler emits a bitset saying which frame slots contain GC pointers.

Safepoints may be:

* Function calls
* Backward jumps / loop edges
* Explicit `gc.safepoint`
* Allocation instructions

Example root map:

```text
pc 42:
  pointer slots: [0, 3, 7, 12]
```

During GC:

1. Stop threads or reach safepoints.
2. Walk call frames.
3. For each frame:

   * Use its `CodeObj`.
   * Use current PC/return PC to find the root map.
   * Mark only the listed local slots.

This avoids conservative scanning and avoids keeping dead values alive unnecessarily.

---

# 9. Last-use kill / nulling

Even with precise root maps, it is useful to clear dead GC pointers.

After a variable’s last use:

```text
kill rX
```

or:

```text
mov_null rX
```

For GC objects:

* Nulling shortens lifetime.
* Helps avoid unnecessary retention.
* Helps slot reuse.

For deterministic resources:

* Insert `drop rX`.
* Then kill/null the slot.

This is based on liveness, not lexical scope alone.

---

# 10. Scope metadata

The existing scope tree is useful, but should remain compile-time metadata.

Current structure:

```rust
pub struct ScopeTree {
    pub scopes: Vec<Scope>,
    pub root_index: usize,
}

pub struct Scope {
    pub id: usize,
    pub parent_index: Option<usize>,
    pub vars: HashMap<String, VariableInfo>,
    pub children: Vec<usize>,
    pub repeated: bool,
}

pub struct VariableInfo {
    pub name: String,
    pub id: usize,
    pub declared_span: Span,
    pub declared_at: usize,
    pub last_used: Option<usize>,
    pub last_mutated: Option<usize>,
    pub moved: bool,
    pub scope_id: usize,
    pub is_init_scope: bool,
    pub shadowed: bool,
}
```

This is useful for:

* Name resolution.
* Shadowing.
* Diagnostics.
* Move checking.
* Last-use hints.
* Debug info.
* Scope-aware optimizations.
* Deciding where explicit resource cleanup may be required.

But runtime should not depend on scope trees.

Avoid runtime scope enter/exit unless needed for debugging or `defer`.

For actual cleanup/register allocation, prefer:

* CFG.
* Liveness.
* Live intervals.
* Type information.
* Last-use analysis.

---

# 11. IR shape

Current IR has statements like:

```rust
Assign
Drop
Jump
JumpIf
JumpIfNot
Label
Call
Return
FunctionDef
```

Recommended direction:

Make functions top-level, not statements.

```rust
pub struct TypedIRFunction {
    pub id: FuncId,
    pub name: String,
    pub args: Vec<(String, ProcessedType, TypedIRVar)>,
    pub ret_type: Option<ProcessedType>,
    pub blocks: Vec<TypedIRBlock>,
    pub scope_tree: ScopeTree,
    pub type_map: VarTypeMap,
}
```

Use basic blocks:

```rust
pub struct TypedIRBlock {
    pub label: Label,
    pub stmts: Vec<TypedIRStmt>,
    pub terminator: Terminator,
}
```

Statements:

```rust
pub enum TypedIRStmt {
    Assign {
        target: TypedIRVar,
        value: TypedIRExpr,
    },
    Call {
        function_id: FuncId,
        args: Vec<TypedIRVar>,
        dest: Option<TypedIRVar>,
    },
    Drop {
        target: TypedIRVar,
    },
    Kill {
        target: TypedIRVar,
    },
}
```

Terminators:

```rust
pub enum Terminator {
    Jump {
        target: Label,
    },
    JumpIf {
        condition: TypedIRVar,
        then_target: Label,
        else_target: Label,
    },
    Return {
        value: Option<TypedIRVar>,
    },
}
```

This makes liveness, control-flow, and register allocation easier.

---

# 12. Drop insertion

Do not insert drops purely at lexical scope exit unless the language semantics require that exact behavior.

Better:

1. Determine which types need deterministic drop.
2. Compute last use.
3. Insert `Drop` after last use.
4. Insert cleanup on early return/control-flow exits.
5. Then insert `Kill`.

For GC heap objects, do not insert `Drop`.

For resources:

```text
last use of file_handle
drop file_handle
kill file_handle
```

If `defer` exists, lower it into explicit cleanup calls on all exits from the region.

---

# 13. Register allocation / slot assignment

Pipeline:

1. Build IR.
2. Build CFG.
3. Compute liveness.
4. Compute live intervals.
5. Assign frame slots.
6. Reuse slots when intervals do not overlap.
7. Emit bytecode with slot/register indices.
8. Emit function metadata:

   * `entry_pc`
   * `nparams`
   * `nlocals`
   * root maps
   * debug maps

Naive initial approach:

* Assign one slot per variable ID.
* `nlocals = max_var_id + 1`.

This is crude but valid.

Optimized later:

* Reuse slots by liveness.
* Prefer low slot indices for hot/common values.
* Use WIDE only when needed.
* Separate pointer and non-pointer slots if helpful.

---

# 14. Bytecode module format

Recommended module layout:

```text
Module
  Header
  Function table
  Constant table
  Descriptor table
  Optional debug/scope info
  Optional safepoint/root maps
  Bytecode blob
```

Function table record:

```rust
struct FuncRec {
    entry_pc: u32,
    code_len: u32,
    nparams: u16,
    nlocals: u16,
    flags: u16,
    name_idx: u32,
    root_map_offset: u32,
}
```

Descriptor table record:

```rust
struct DescRec {
    kind: u16,
    flags: u16,
    trace_info_offset: u32,
    finalizer_func: u32,
}
```

Call instruction references function IDs, not bytecode offsets directly.

Allocation instruction references descriptor IDs, not layouts directly.

---

# 15. Indirect calls and vtables

Avoid arbitrary jump-to-register.

Instead use checked indirect calls.

```text
call_indirect table_id, sig_id, index, args... -> dest
```

Or function references:

```rust
struct FuncRef {
    func_id: FuncId,
    env: GcPtrOrRawPtr,
}
```

For closures:

* `FuncRef` stores function ID and environment pointer.
* VM looks up function metadata by function ID.
* Allocates callee frame.
* Places environment in a known slot or frame field.

This supports:

* Function pointers.
* Closures.
* Vtables.
* Dynamic dispatch.
* Trait/interface calls.

Without unsafe arbitrary jumps.

---

# 16. Language-agnostic VM boundary

The VM should provide mechanisms, not high-level language policy.

VM mechanisms:

* Function table.
* Register/frame locals.
* Descriptor table.
* Allocation by descriptor.
* Direct and indirect calls.
* Safepoints/root maps.
* Optional finalizer queue.
* Optional resource drop primitive.
* Optional regions.

Frontend policies:

* Ownership or not.
* GC vs RC vs region allocation.
* Whether finalizers exist.
* Whether resources are move-only.
* Whether `defer`/`using` exists.
* Type system and borrow rules.
* Debug scopes and name resolution.

This keeps the VM suitable for multiple source languages.

---

# 17. Main caveats

## GC caveats

* Need precise root maps or conservative scanning.
* Precise root maps require type/liveness info during bytecode generation.
* Moving GC later requires object references to be updateable.
* Write barriers should be planned if incremental/generational GC is likely.

Even if the first GC is stop-the-world mark-sweep, consider reserving a no-op write barrier instruction/hook:

```text
write_barrier object, field
```

It can be a no-op now and become meaningful later.

## Finalizer caveats

* Do not run finalizers during marking.
* Do not rely on finalizers for resource correctness.
* Need to handle resurrection.
* Finalizers should be at-most-once.
* Finalizer ordering should be unspecified.

## Frame/local caveats

* If bytecode register operands are limited to 64, need WIDE or extended load/store.
* Function metadata must exist before calls can allocate frames.
* Calls need a clear convention for args and return destination.

## Scope caveats

* Lexical scopes do not equal liveness.
* Variables can die before scope end.
* Variables can remain live across nested scopes if captured or used later.
* Use scope metadata for diagnostics and hints, not runtime memory layout.

---

# 18. Suggested incremental implementation plan

## Phase 1: Function metadata and frames

* Add function table.
* Add `nparams`, `nlocals`, `entry_pc`.
* Make `CALL` allocate a frame using callee metadata.
* Treat bytecode registers as frame-local slot indices.

Naive slot assignment:

```text
var_id == slot_index
nlocals = max_var_id + 1
```

## Phase 2: WIDE or extended slots

If more than 64 slots are needed:

* Add WIDE operands, or
* Add `ld_ext` / `st_ext`.

Recommended: WIDE.

## Phase 3: Liveness and kill

* Compute last use.
* Insert `kill`/null after last use.
* Insert deterministic `drop` for resource types.

## Phase 4: GC descriptors and allocation

* Add descriptor table.
* Add `obj.new desc_id, size`.
* Implement stop-the-world mark-sweep.
* Trace from frame locals using root maps.

## Phase 5: Safepoint maps

* Emit root maps per call/allocation/back-edge.
* GC walks frames and scans only pointer slots.

## Phase 6: Finalizers, if needed

* Add optional finalizer function ID to descriptors.
* Add finalization queue.
* Implement at-most-once delayed finalization.

## Phase 7: Optimization

* Slot reuse by live intervals.
* Smaller frames.
* Better register/slot packing.
* Root map compression.
* Optional regions.
* Optional generational GC/write barrier.
* Optional indirect calls/vtables.

---

# 19. Practical conclusion

The simplest coherent design is:

* Keep the VM register-based.
* Make registers frame-local slots.
* Add a function table with `entry_pc`, `nparams`, and `nlocals`.
* Add descriptor-based GC allocation.
* Use precise safepoint root maps.
* Use liveness for `kill` and deterministic resource `drop`.
* Keep scope trees as compile-time metadata.
* Do not create runtime eviction tables.
* Do not rely on finalizers for correctness.
* Use GC for general self-referential/cyclic object graphs.

This gives a language where linked lists, graphs, and self-referential objects “just work,” while still leaving room for manual/resource/region-based strategies where they make sense.
