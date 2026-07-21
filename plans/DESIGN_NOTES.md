# VM / Language Design Notes: Memory, Types, Concurrency, and Execution Model

> Source: folded from a broad design conversation — the widest-scope of the set, covering
> memory, types, Owned/Ref, concurrency, parallelism, FFI, modules, tooling, error handling.
> This is the **most recent** of the folded docs and the fullest synthesis; where it and the
> memory-specific docs agree (RC-first + cycle collection, Owned/Ref, explicit resources),
> treat that as the current direction. Reconciliation + decisions: [memory/OVERVIEW.md](memory/OVERVIEW.md).

## Purpose

This document collects the current design conclusions, open problems, tradeoffs, and possible approaches for the bytecode VM and language project.

The project aims to build a practical, expressive language on top of a custom bytecode VM. The intended feel is approachable and ergonomic — closer to Python in day-to-day syntax and object manipulation — while preserving strong static types, high performance potential, controlled concurrency, and some “systems language” power.

The main design tension is that the language wants:

* ergonomic graph/list/object programming;
* automatic memory management;
* deterministic or at least predictable cleanup behavior;
* strong type checking;
* safe parallelism where possible;
* VM-level thread safety;
* a clean boundary between local mutable execution and cross-thread communication.

Some original goals may need to be weakened. That is not a failure; it is the central design work.

---

# 1. Memory Management

## 1.1 Desired properties

The original ideal was:

* automatic memory management;
* no tracing GC if avoidable;
* no Rust-like borrow checker exposed to the user;
* Python-like freedom to write lists, graphs, cyclic structures, and shared references;
* deterministic destruction / reclamation where possible;
* no need for the user to constantly think about ownership.

This combination is extremely difficult. In the general case, Python-like aliasing plus automatic deterministic reclamation without ownership annotations or GC is likely impossible. Arbitrary object graphs, cycles, escaped references, and shared mutation require either runtime tracking, static restrictions, or user discipline.

Therefore the language must choose which promise to weaken.

---

## 1.2 Important distinction: memory cleanup vs resource cleanup

The language should separate:

* **memory reclamation**: freeing heap objects;
* **resource cleanup**: closing files, sockets, locks, handles, transactions, etc.

A major design conclusion:

> Do not rely on GC or cycle collection for resource cleanup.

Resources should use explicit mechanisms such as:

* `defer`;
* `using` / `with`;
* deterministic scope guards;
* explicit `close`;
* RAII-like values where appropriate.

Garbage collection, cycle collection, or RC cleanup may reclaim memory, but should not be the only reliable way to release external resources.

This keeps the runtime honest and avoids unpredictable finalizer behavior.

---

# 2. Candidate Memory Models

## 2.1 Pure tracing GC

### Description

All heap objects are managed by a tracing garbage collector.

### Advantages

* handles cycles naturally;
* supports arbitrary graphs;
* simplest mental model for users;
* easiest route to Python-like ergonomics;
* avoids per-assignment refcount overhead;
* easier to support complex object graphs and language features.

### Disadvantages

* less deterministic reclamation;
* possible pauses;
* more runtime complexity;
* may violate the original aesthetic goal of avoiding “pure GC”;
* finalization semantics must be constrained carefully.

### Possible mitigation

The GC could be made more deterministic by running only at explicit or semi-explicit collection points:

* function return;
* task boundary;
* event loop tick;
* allocation thresholds;
* explicit `gc.collect()`;
* runtime safe points;
* thread-local safe points.

However, collection cannot rely only on boundaries. The runtime also needs emergency pressure triggers:

* heap exceeds configured limit;
* allocation fails;
* fragmentation threshold exceeded;
* thread-local heap grows beyond quota.

A realistic promise would be:

> The collector runs at defined safe points when possible, but may also run under memory pressure.

This is not fully deterministic, but it is explainable.

---

## 2.2 Reference counting only

### Description

Every heap object carries a refcount. References increment/decrement counts. When the count reaches zero, the object is immediately reclaimed.

### Advantages

* deterministic reclamation for acyclic structures;
* conceptually simple;
* good fit for “automatic drops”;
* easy to explain;
* predictable for many programs;
* no large tracing pause by default.

### Disadvantages

* cycles leak unless handled separately;
* refcount updates have overhead;
* atomic refcounts are expensive across threads;
* destructors can cascade;
* naive RC can become expensive in graph-heavy workloads.

### Required additions

Pure RC is not enough if the language wants Python-like graphs.

At minimum, the system needs one of:

* weak references;
* explicit cycle-breaking annotations;
* cycle detection;
* a cycle collector;
* tracing fallback.

Without one of these, cyclic data structures leak.

---

## 2.3 RC + weak references

### Description

Use RC by default. Cycles are avoided by requiring some edges to be marked `weak`.

### Advantages

* simpler than full cycle collection;
* deterministic for most structures;
* gives users explicit tools for parent pointers, caches, observer lists, etc.;
* familiar from several real-world systems.

### Disadvantages

* not fully seamless;
* users must understand cycles;
* graph-like data structures become less ergonomic;
* leaks are possible if users annotate incorrectly;
* weak reference semantics add complexity.

### Possible role

Weak references are probably useful even if not mandatory. They should exist as an optimization and modeling tool, but requiring them for all cycles may undermine the Python-like goal.

Good use cases:

* parent pointers;
* caches;
* observer lists;
* back-references;
* non-owning links;
* runtime registries.

---

## 2.4 RC + cycle collector

### Description

Use RC for prompt reclamation of acyclic objects, plus a cycle collector that finds unreachable strongly-connected groups.

### Advantages

* preserves RC’s deterministic feel in common cases;
* handles arbitrary cyclic graphs;
* more seamless for users;
* avoids requiring annotations for every graph;
* can run cycle collection at safe points.

### Disadvantages

* more complex runtime;
* cyclic garbage is not reclaimed immediately;
* cycle collection can pause;
* finalization/destructor behavior needs strict rules;
* possible complexity with thread-local heaps and transferred objects.

### Possible semantic rule

A clean user-facing promise:

> Acyclic objects are reclaimed promptly when their last reference is gone. Cyclic garbage is reclaimed at defined collection points.

This is honest and understandable.

### Collection triggers

Possible cycle collector triggers:

* function boundary;
* task boundary;
* event loop tick;
* after N allocations;
* after N refcount decrements;
* heap usage threshold;
* explicit runtime call;
* memory pressure.

This model may be the best compromise if the language wants ergonomic graphs without pure tracing GC.

---

## 2.5 Hybrid RC + tracing fallback

### Description

Use RC as the primary mechanism, but retain a tracing collector as a fallback/backstop for cycles or hard cases.

### Advantages

* prompt reclamation in most cases;
* cycles handled automatically;
* flexible implementation strategy;
* can begin with RC and add tracing later;
* allows future optimizations.

### Disadvantages

* more complex to explain;
* may feel inconsistent if not documented clearly;
* hardest runtime to implement correctly;
* can accumulate the costs of both RC and GC.

### Coherent rule

To avoid semantic confusion, document it as:

> Memory is reclaimed immediately when possible. Otherwise, unreachable memory is reclaimed during defined collection phases.

This is acceptable if users understand that “deterministic” applies mainly to acyclic objects and explicit resources, not all memory.

---

## 2.6 Region / arena-based allocation

### Description

Allocate groups of objects together in regions/arenas and free the whole region at once.

### Advantages

* fast allocation;
* predictable cleanup;
* good for temporary data;
* useful for transferable blobs;
* may fit compiler internals, parsers, requests, jobs, VM frames.

### Disadvantages

* not seamless for arbitrary graphs;
* region lifetime must be managed;
* can retain too much memory if regions are coarse;
* may require user-visible concepts or compiler inference.

### Likely role

Arenas are probably valuable as an optimization and as a foundation for `Owned` transferable data, but should not be the only general memory model.

---

# 3. Recommended Memory Direction

The most practical language design appears to be:

1. **RC by default** for prompt reclamation.
2. **Cycle collection at safe points** for cyclic garbage.
3. **Weak references** available but not mandatory.
4. **Explicit resource cleanup** via `defer`, `with`, or equivalent.
5. **No arbitrary user finalizers during cycle collection**, or finalizers must be severely constrained.
6. **Memory pressure can force collection**, even outside preferred boundaries.

This gives a credible middle path:

* ergonomic enough for Python-like structures;
* deterministic enough for many acyclic cases;
* honest about cycles;
* implementable;
* extensible.

A possible v1 could start simpler:

* RC;
* weak references;
* explicit `collect_cycles()` or safepoint cycle collector;
* no complicated finalizers.

Then evolve.

---

# 4. Type System Goals

## 4.1 Desired character

The language should feel accessible while supporting stronger abstractions than basic dynamic languages.

Desired features:

* static type checking;
* sum types / tagged unions;
* expressive data modeling;
* interfaces / traits;
* possibly both nominal and structural typing;
* clean function signatures;
* type-directed optimization opportunities.

---

## 4.2 Nominal typing

Nominal typing means names matter. A value is of type `UserId` because it was declared as `UserId`, not merely because it has the same shape as another type.

### Advantages

* strong domain modeling;
* prevents accidental compatibility;
* good for security-sensitive values;
* clearer API boundaries;
* useful for opaque types and invariants.

### Use cases

* `UserId`;
* `SecretId`;
* `FileHandle`;
* `Transaction`;
* `Owned<T>`;
* capability tokens;
* VM handles.

---

## 4.3 Structural typing

Structural typing means shape matters. A value matches a type if it has the required fields/methods.

### Advantages

* ergonomic;
* flexible;
* good for small interfaces;
* useful for scripting-like convenience;
* works well with data transformation and records.

### Risks

* accidental compatibility;
* unclear API boundaries;
* harder error messages;
* potential performance/compiler complexity;
* can weaken invariants if overused.

---

## 4.4 Interfaces / traits

Interfaces or traits define behavior contracts.

Potential forms:

* nominal traits: a type explicitly implements a trait;
* structural interfaces: a type satisfies a shape automatically;
* hybrid approach: structural for plain records, nominal for behavioral interfaces.

### Recommendation

Use all three concepts, but give them distinct roles:

* **Nominal types** for identity, invariants, resources, and capabilities.
* **Structural types** for plain data shapes and convenience.
* **Traits/interfaces** for behavior.

A possible rule:

> Data can be structural; authority and invariants should be nominal.

This preserves ergonomics while avoiding dangerous accidental compatibility.

---

# 5. Owned vs Ref Types

## 5.1 Motivation

The VM needs a way to distinguish normal heap references from data that can safely cross thread boundaries.

The idea:

* `Ref<T>`: ordinary heap graph reference;
* `Owned<T>`: self-contained, closed blob of data.

This is one of the most important design levers.

---

## 5.2 Ref values

`Ref<T>` values are normal graph-like references.

Properties:

* ergonomic;
* can participate in cycles;
* cheap to pass locally;
* likely thread-local by default;
* may be RC/GC-managed;
* not directly transferable across threads unless converted.

---

## 5.3 Owned values

`Owned<T>` values are closed, self-contained blobs.

Properties:

* no external pointers;
* safe to move between threads;
* can be placed in transferable heap segments;
* may support zero-copy transfer;
* good for message passing;
* good for VM-level concurrency safety.

A possible invariant:

> An `Owned<T>` contains everything it can reach, and reaches nothing outside itself except immutable/global/runtime-approved constants.

---

## 5.4 Creating Owned values

There are two major approaches.

### Approach A: freeze/copy

Convert a normal graph into owned form:

```text
owned = freeze(ref_graph)
```

This may copy or serialize the graph into a closed representation.

Advantages:

* ergonomic;
* can work on arbitrary data;
* easy user model.

Disadvantages:

* may be expensive;
* must detect unsupported references;
* needs clear failure behavior;
* object identity semantics get tricky.

### Approach B: owned arena allocation

Allocate directly into an owned arena:

```text
arena = OwnedArena()
x = arena.alloc(...)
owned = arena.finish()
```

Advantages:

* closure is easier to enforce;
* can support zero-copy transfer;
* strong VM invariant;
* efficient for message passing.

Disadvantages:

* more explicit;
* less seamless;
* user must choose the allocation mode.

### Likely recommendation

Support both eventually:

* start with explicit `OwnedArena` for correctness and performance;
* later add `freeze()` for convenience.

---

# 6. VM Concurrency Model

## 6.1 Current design idea

The VM is thread-aware at the instruction level.

Core idea:

* normal instructions operate only on thread-local memory;
* shared state is accessible only through special synchronized instructions;
* communication uses a synchronized pool for coordination;
* larger data is passed through a shared/transferable memory pool;
* heap segments or owned blobs can be atomically transferred between threads.

This aims to give Rust-like thread safety properties at the VM level rather than through a full Rust-like language borrow checker.

---

## 6.2 Thread-local by default

Default rule:

> Ordinary heap objects belong to one VM thread and cannot be touched by other threads.

Advantages:

* no data races on normal objects;
* avoids global atomic refcounting;
* improves locality;
* simplifies most instructions;
* makes unsafe sharing unrepresentable.

---

## 6.3 Shared synchronized pool

The VM may expose a special shared pool for synchronization.

Only specific instructions can operate on it, likely with atomic semantics.

Possible uses:

* atomic counters;
* flags;
* queues;
* rendezvous objects;
* channel metadata;
* thread wakeups;
* shared handles;
* coordination cells.

Important caveat:

The shared pool should not become “normal memory, but dangerous.” It should be narrow, typed, and semantically constrained.

---

## 6.4 Shared / transferable memory pool

For larger data, the VM can support transfer of `Owned<T>` blobs or heap segments.

Principle:

* synchronized memory coordinates;
* transferable memory carries payloads.

This avoids copying large data through atomic cells.

---

## 6.5 The handoff invariant

The critical invariant:

> A transferred object graph must be closed.

That means:

* no pointers from the transferred graph back into the sender’s local heap;
* no hidden references into thread-local stacks;
* no borrowed views into sender memory;
* no mutable aliases remaining in the sender thread unless explicitly shared/atomic/immutable.

Without this invariant, handoff breaks memory safety.

---

## 6.6 How to enforce closed transfer

Possible approaches:

### Approach A: Owned-only transfer

Only `Owned<T>` can cross threads.

This is the cleanest model.

### Approach B: runtime graph validation

At transfer time, inspect the graph and reject it if it contains external references.

Advantages:

* flexible;
* allows normal objects to be transferred.

Disadvantages:

* runtime cost;
* complex;
* harder to make zero-copy;
* edge cases around identity and cycles.

### Approach C: copy/serialize transfer

Copy the graph into a new thread-local heap on receive.

Advantages:

* safe;
* simple conceptual model;
* no aliasing across threads.

Disadvantages:

* slower;
* changes object identity;
* may be expensive for large data.

### Approach D: transferable arenas

Only objects allocated inside a transferable arena can be moved.

Advantages:

* efficient;
* clear closure;
* good VM invariant;
* can move whole segments.

Disadvantages:

* more explicit;
* user/compiler must choose arena allocation.

### Likely recommendation

Use `Owned<T>` / transferable arena as the primary mechanism. Add copy/freeze convenience later.

---

# 7. Bootstrap Communication Between Threads

## 7.1 The “first contact” problem

If threads communicate through shared synchronized memory, how do they agree on the first address or rendezvous point?

Do not rely on magic addresses.

## 7.2 Recommended solution: spawn returns endpoints

The VM should provide a bootstrap primitive.

Example concept:

```text
handle = spawn(fn)
```

`spawn` creates:

* a new VM thread/task;
* an initial rendezvous object;
* one endpoint for the parent;
* one endpoint for the child.

These endpoints may be backed by synchronized pool objects.

This gives both sides a safe initial communication channel without address guessing.

---

# 8. Channels, Messages, and Shared Data

## 8.1 Channels as VM primitives

Even if the language does not expose channels heavily, the VM should probably have an internal endpoint/channel abstraction.

A channel can carry:

* small immediate values;
* handles;
* `Owned<T>` payloads;
* references to transferred heap segments;
* status/error messages.

## 8.2 Message-passing as the safe default

A possible concurrency rule:

> Cross-thread communication happens by message passing. Shared mutable state exists only through special synchronized objects.

This is a strong, explainable model.

---

# 9. Implied / Automatic Parallelism

## 9.1 Goal

The language may eventually detect independent computations and parallelize them automatically.

The intended promise is not:

> The compiler parallelizes everything.

The honest promise is:

> The compiler may parallelize code when it can prove doing so preserves sequential semantics.

---

## 9.2 Semantic rule

Parallelism should be an optimization, not a semantic requirement.

The result of a program should be the same as if it ran sequentially, unless the programmer explicitly uses concurrency primitives.

This keeps the model sane.

---

## 9.3 Safe starting points

Do not start with general automatic parallelization.

Start with narrow cases:

* pure functions;
* independent expressions;
* data-parallel loops;
* map/reduce-style operations;
* explicit `parallel` blocks;
* immutable inputs;
* `Owned<T>` values with no shared mutable aliases;
* compiler-proven non-overlapping data.

---

## 9.4 Dependency detection

The compiler/VM may analyze:

* read/write sets;
* purity;
* effects;
* ownership/ownedness;
* mutation;
* function calls;
* global state access;
* synchronized memory use.

Any unknown effect should block automatic parallelization.

Rule:

> If uncertain, do not parallelize.

---

## 9.5 Caveats

Automatic parallelism can become a research project if unconstrained.

Risks:

* hard effect inference;
* confusing performance;
* scheduler overhead;
* nondeterministic timing bugs;
* hidden contention;
* difficult debugging;
* user expectations becoming too high.

Therefore it should be introduced as an optimization tier, not a core v1 promise.

---

# 10. Bytecode and Instruction Design

## 10.1 Current principle

Instructions should encode the VM’s safety model.

Normal instructions:

* operate on local stack/registers;
* access thread-local heap;
* cannot touch shared memory.

Shared instructions:

* operate on synchronized pool objects;
* are atomic or otherwise controlled;
* have explicit semantics.

Transfer instructions:

* move `Owned<T>` or heap segments;
* validate closure if needed;
* invalidate sender-side handles after move.

---

## 10.2 Instruction categories

Possible categories:

* arithmetic;
* control flow;
* stack/register movement;
* object allocation;
* field access;
* function call;
* closure/function object creation;
* RC/GC metadata operations, if explicit;
* owned arena operations;
* freeze/copy operations;
* synchronized atomic operations;
* channel send/receive;
* thread spawn/join;
* module import;
* FFI call;
* type/runtime checks;
* debug/trace instructions.

---

## 10.3 VM-level thread guarantees

The VM should make illegal sharing unrepresentable at the bytecode level.

For example:

* no instruction can load a normal thread-local object from another thread;
* only `Shared<T>` or synchronized cells can be atomically accessed;
* only `Owned<T>` can be transferred;
* after transfer, sender loses usable access;
* receive creates ownership in the target thread.

This allows the VM to enforce important safety properties even if the language remains ergonomic.

---

# 11. Object Identity and Transfer

## 11.1 Problem

If objects can be frozen, copied, transferred, or moved between threads, object identity becomes tricky.

Questions:

* Does an object keep identity after transfer?
* Does copying preserve or duplicate identity?
* Can two references point to the same transferred object?
* What happens to weak references?
* What happens to cycles?
* Are object addresses stable?
* Are handles logical rather than physical?

## 11.2 Possible rules

For `Owned<T>` transfer:

> Move preserves logical identity inside the owned graph, but invalidates sender-side access.

For freeze/copy:

> Freeze creates a new owned value. Identity is preserved only within the copied graph, not relative to the source graph.

For immutable constants:

> Immutable global values may be shared by reference if the VM guarantees immutability.

---

# 12. FFI

## 12.1 Why FFI is dangerous

FFI can violate almost every VM invariant:

* memory safety;
* thread safety;
* ownership;
* GC/RC correctness;
* resource cleanup;
* exception/error semantics;
* scheduling assumptions.

## 12.2 Recommendation

Keep FFI narrow at first.

Possible constraints:

* FFI only operates on primitive values and explicit buffers;
* no raw access to VM object internals initially;
* FFI calls declare effects;
* FFI calls are blocking unless marked otherwise;
* FFI cannot hold VM references across calls unless pinned/handled explicitly;
* FFI boundaries are unsafe or explicitly trusted.

## 12.3 FFI and memory management

FFI must define:

* who owns buffers;
* who frees memory;
* whether callbacks are allowed;
* whether FFI may store references;
* whether VM heap may move;
* whether GC/CC can run during FFI;
* whether FFI can be called from multiple VM threads.

A conservative v1:

* pass copies or owned buffers;
* require explicit release functions;
* no callbacks at first;
* no retained VM references across FFI.

---

# 13. Modules and File Format

## 13.1 File format goals

The VM needs a bytecode file/module format.

The format does not need to be clever at first. It should be:

* versioned;
* inspectable;
* validated;
* extensible;
* stable enough for tooling;
* able to reject unknown incompatible features.

## 13.2 Suggested structure

A simple module file could contain:

* magic header;
* VM bytecode version;
* feature flags;
* constant pool;
* type table;
* function table;
* bytecode section;
* debug info section;
* import table;
* export table;
* checksum/hash;
* optional metadata.

## 13.3 Design rule

> Prefer boring and debuggable over clever.

A slow, simple, versioned format is fine for v1.

---

# 14. Imports and Module System

## 14.1 Problems to solve

The module system must answer:

* how names are resolved;
* how imports are loaded;
* whether imports are static or dynamic;
* how circular imports behave;
* how module initialization works;
* how version mismatches are handled;
* how native/FFI modules are represented;
* how bytecode compatibility is checked.

## 14.2 Recommendation

Start with static, explicit imports.

Avoid clever dynamic import behavior until the VM and file format are stable.

Possible rule:

> Module imports are resolved before execution. Module initialization is explicit and runs once.

---

# 15. Debuggability and Tooling

## 15.1 Required tools

A serious VM needs tooling early.

Useful tools:

* bytecode disassembler;
* bytecode verifier;
* module inspector;
* runtime trace mode;
* heap stats;
* allocation counters;
* thread state inspector;
* GC/RC/cycle collector diagnostics;
* channel/message tracing;
* FFI call tracing.

## 15.2 Why this matters

Without tools, every runtime issue becomes mysterious.

For this project, tooling is not polish; tooling is infrastructure.

---

# 16. Error Handling

## 16.1 Language-level errors

The language should decide between:

* exceptions;
* result types;
* checked errors;
* panic/fatal errors;
* mixed model.

Given the project’s systems ambitions, it may make sense to separate:

* recoverable errors;
* programmer bugs;
* VM/runtime faults;
* FFI faults;
* resource exhaustion.

## 16.2 VM-level failure modes

The VM should define behavior for:

* allocation failure;
* stack overflow;
* invalid bytecode;
* failed import;
* failed FFI call;
* failed transfer validation;
* channel closed;
* thread panic;
* uncaught language error;
* memory limit exceeded.

---

# 17. Safety Boundaries

## 17.1 What the VM should guarantee

Possible guarantees:

* type-correct bytecode cannot corrupt VM memory;
* normal heap objects are thread-local;
* only synchronized instructions access shared state;
* transferred owned values are closed;
* invalid bytecode is rejected before execution;
* FFI is outside the safe core unless constrained;
* resources require explicit cleanup.

## 17.2 What the VM should not promise too early

Avoid promising:

* full deterministic memory reclamation for arbitrary graphs;
* automatic parallelization of all safe-looking code;
* zero-copy transfer for every object;
* transparent hot transfer of arbitrary reference graphs;
* finalizers that always run at predictable times;
* FFI safety without restrictions.

---

# 18. Possible v1 Scope

A credible v1 should avoid solving everything.

## 18.1 VM v1

* bytecode execution;
* core instructions;
* function calls;
* typed values;
* heap allocation;
* basic object model;
* RC or simple GC;
* module file format;
* bytecode verifier;
* disassembler;
* basic imports.

## 18.2 Memory v1

Option A:

* RC;
* explicit weak refs;
* simple cycle collector later.

Option B:

* simple tracing GC;
* explicit resource cleanup;
* later RC optimization.

Option C, preferred if manageable:

* RC;
* cycle collection at safe points;
* no complex finalizers;
* explicit resources.

## 18.3 Concurrency v1

* thread-local heaps;
* spawn primitive;
* channel endpoints;
* send/receive of simple values;
* `Owned<T>` or copied messages;
* no arbitrary shared heap access.

## 18.4 Type system v1

* nominal types;
* records;
* sum types;
* interfaces/traits;
* structural typing only for plain data or later.

## 18.5 FFI v1

* primitive calls;
* explicit buffers;
* no retained VM refs;
* no callbacks initially.

---

# 19. Open Problems

## 19.1 Memory

* Exact RC implementation strategy.
* Whether to use atomic or non-atomic RC.
* How to handle cycles.
* Whether cycle collection is mandatory in v1.
* Whether tracing GC is acceptable as v1.
* How to handle finalizers.
* Whether object addresses can move.
* How to expose memory limits.
* How to tune collection points.

## 19.2 Owned / Ref

* Exact syntax for `Owned<T>` and `Ref<T>`.
* Whether `Owned` is user-visible, compiler-visible, or both.
* How to convert `Ref` to `Owned`.
* Whether conversion copies, freezes, or moves.
* How to reject non-closed graphs.
* How to represent cycles inside `Owned`.

## 19.3 Concurrency

* Channel design.
* Thread scheduling.
* Whether VM threads map to OS threads.
* Whether tasks/fibers exist separately from threads.
* How blocking FFI interacts with scheduling.
* How shared synchronized memory is typed.
* How to avoid synchronized pool becoming a general unsafe heap.

## 19.4 Type system

* Structural vs nominal boundaries.
* Trait/interface coherence.
* Generic types.
* Type inference.
* Effect tracking.
* Purity annotations for parallelization.
* How much type information survives into bytecode.

## 19.5 File format and modules

* Stable bytecode versioning.
* Debug info format.
* Import resolution.
* Native module representation.
* Compatibility checks.
* Package layout.

---

# 20. Key Design Principles

## 20.1 Make the safe thing representable

Do not rely only on conventions. Encode safety in the VM:

* thread-local objects cannot be accessed cross-thread;
* only `Owned` crosses boundaries;
* shared memory requires special instructions;
* unsafe FFI is explicit.

## 20.2 Prefer honest semantics over magical promises

If memory is only mostly deterministic, say so.

If auto-parallelism only applies when proven safe, say so.

If cycles are collected later than acyclic objects, say so.

A clear limitation is better than a false abstraction.

## 20.3 Keep resources explicit

Memory management can be automatic. Resource management should be explicit and reliable.

## 20.4 Build tooling early

A VM without a verifier, disassembler, and runtime diagnostics will be painful to evolve.

## 20.5 Start boring, then optimize

Do not begin with the most elegant possible design.

A boring file format, narrow FFI, simple module system, and conservative concurrency model are acceptable.

---

# 21. Current Best-Fit Design Direction

The strongest coherent design at this stage appears to be:

* statically typed language with nominal types, sum types, traits/interfaces, and possibly structural typing for plain data;
* bytecode VM with strict thread-local execution by default;
* special synchronized instructions for shared coordination;
* `Owned<T>` / transferable arenas for cross-thread payloads;
* channels or endpoints as the main communication abstraction;
* RC-first memory model with cycle collection at safe points, or tracing GC with deterministic-ish safepoints if RC becomes too complex;
* explicit resource cleanup;
* narrow FFI;
* simple versioned module file format;
* automatic parallelism only as a conservative optimization for proven-safe cases.

This preserves the project’s core ambition without requiring impossible guarantees.

---

# 22. Non-Goals for Now

For sanity, the project should not try to solve these in v1:

* fully automatic deterministic memory management for arbitrary graphs with no GC/cycle collector;
* full Rust-like safety without ownership or borrowing constraints;
* arbitrary zero-copy cross-thread object sharing;
* general automatic parallelization;
* unrestricted FFI;
* perfect finalization semantics;
* highly optimized file format;
* full package ecosystem.

These can be future research directions, but they should not block a usable VM.

---

# 23. Summary

The VM project is valuable precisely because it sits at the boundary between ergonomics and systems constraints.

The core insight so far:

> Python-like graph ergonomics, deterministic cleanup, no borrow checker, and no GC cannot all be fully preserved. The design must choose a principled compromise.

The most promising compromise is:

* ergonomic references locally;
* explicit owned/closed values across boundaries;
* RC or hybrid memory management;
* cycle collection or tracing at controlled safe points;
* explicit resource cleanup;
* VM-enforced thread isolation;
* conservative automatic parallelism.

This is still ambitious, but it is no longer magical. It is a design space that can be implemented, documented, tested, and evolved.
