# Memory Management Design Notes for the VM

> Source: folded from a design conversation (reference counting + cycles focus).
> Reconciled view + decisions live in [MEMORY_OVERVIEW.md](OVERVIEW.md).

## Context

The VM uses a low-level, assembly-like bytecode. The language is currently planned to use reference counting as its main memory-management strategy. The central issue is that plain reference counting cannot reclaim cyclic object graphs.

Example:

```text
A -> B
B -> A
```

Even if nothing outside the cycle references either object, both objects still have nonzero reference counts, so they never get freed.

The design question is: what minimum runtime and compile-time machinery is needed to make reference counting practical, and what approaches exist to avoid or mitigate cycles?

---

# 1. Minimum Needed for Garbage Collection

Even with low-level bytecode, any form of automatic memory management needs a few core pieces.

## 1.1 Managed heap

Objects that participate in GC or reference counting must be allocated through a VM-controlled allocator, not arbitrary raw memory.

The allocator should know:

```text
object address
object size
object type/layout
reference count or mark bits
```

## 1.2 Object header

Each heap object should have a small header.

Possible minimum layout:

```c
struct ObjHeader {
    uint32_t ref_count;
    uint16_t type_id;
    uint16_t flags;
};
```

Depending on the design, the object may also need size info, destructor/drop function, or pointer-layout metadata.

## 1.3 Object layout metadata

The runtime needs to know which fields inside an object are references.

For reference counting, this matters when:

```text
object is created
object field is overwritten
object is destroyed
```

For tracing GC, this matters when walking the object graph.

Possible approaches:

```text
type_id -> metadata table
object header points to type descriptor
fixed layouts for built-in object kinds
```

## 1.4 Root set

For tracing GC, the runtime must know all roots:

```text
VM stack
call frames
virtual registers
globals
native/host references
```

For pure reference counting, root tracking is less central, but the VM still needs to correctly increment/decrement references held in these places.

## 1.5 Reference update protocol

Every operation that creates, copies, moves, stores, or destroys references must obey the ownership rules.

For reference counting, the basic operations are:

```text
retain(obj): obj.ref_count += 1
release(obj): obj.ref_count -= 1; if zero, destroy(obj)
```

Field update must be careful:

```text
old = object.field
retain(new)
object.field = new
release(old)
```

Retaining the new value before releasing the old value avoids problems when assigning an object to itself or when destructors have side effects.

---

# 2. Reference Counting

Reference counting is attractive because it is simple and deterministic.

When an object’s count reaches zero, it can be immediately destroyed.

Advantages:

```text
simple mental model
deterministic destruction
no stop-the-world tracing pause required
good fit for low-level VM design
```

Problems:

```text
cycles leak
every reference assignment has overhead
destructors can cascade deeply
threaded refcounting needs atomics or ownership discipline
borrowed/non-owning references can dangle if unsafe
```

The fundamental cycle problem:

```text
external root -> A -> B
              B -> A

remove external root

A.ref_count == 1
B.ref_count == 1

Neither reaches zero.
Both leak.
```

---

# 3. Weak References

A weak reference does not increase the target object’s reference count.

This can break cycles when one edge in the cycle is non-owning.

Example:

```text
Parent -> Child: strong
Child -> Parent: weak
```

When the parent dies, it releases the child. The child’s backreference to the parent does not keep the parent alive.

This is a good model for:

```text
parent pointers
observer/listener lists
caches
backedges in trees
graph annotations
```

But weak references introduce safety questions.

A weak reference may point to an object that has already been freed. To make this safe, the VM needs one of:

```text
weak refs become null when target dies
weak refs point through a control block
weak refs are unsafe and must be manually disciplined
weak refs are only allowed in constrained compiler-checked patterns
```

A safe weak reference usually needs indirection:

```text
WeakRef -> ControlBlock -> Object?
```

When the object dies:

```text
ControlBlock.object = null
```

Then weak access checks whether the target is still alive.

Caveat: this makes weak references more expensive than raw pointers.

---

# 4. Manually Breaking Cycles

The simplest policy is to keep reference counting and require programmers or the compiler to avoid strong cycles.

Examples:

```text
parent owns child
child weakly references parent

list owns nodes
node weakly references list

object owns callback
callback weakly captures object
```

This can work well if the language has clear ownership conventions.

However, it is not fully automatic unless the compiler can infer or enforce which edges are owning.

---

# 5. Cycle-Aware Reference Counting

A hybrid approach keeps reference counting but adds a cycle detector.

This is what some real systems do conceptually: reference counting handles most objects immediately, while a separate cycle collector occasionally detects isolated cycles.

Basic idea:

```text
objects with nonzero refcounts may still be unreachable
look for groups of objects only referenced by each other
reclaim those groups
```

Possible triggers:

```text
manual collect_cycles()
after N allocations
when memory pressure is high
at end of frame/tick
during idle time
```

Advantages:

```text
keeps deterministic destruction for most objects
solves cycles automatically
less invasive than switching entirely to tracing GC
```

Caveats:

```text
more complex runtime
objects with finalizers/destructors complicate cycle collection
cycle detection may introduce pauses
requires object graph traversal metadata
```

This is probably the best “eventual upgrade” if pure reference counting becomes too leaky.

---

# 6. Compile-Time Approaches

Some models try to solve cycles before runtime by making ownership explicit or inferable.

## 6.1 Ownership model

Each object has one clear owner. Other references are borrows or weak references.

This prevents cycles because ownership cannot be mutual.

Example:

```text
A owns B
B may borrow A
B cannot own A
```

Benefits:

```text
no runtime cycle collector needed
clear destruction order
efficient compiled code
```

Costs:

```text
harder compiler
more restrictive language
users must understand ownership
shared mutable graphs become harder
```

This is the strongest compile-time solution.

## 6.2 Borrowing

A borrowed reference does not own the object.

Borrowing allows temporary access without affecting refcounts.

Kinds:

```text
shared borrow: many readers
mutable borrow: one exclusive writer
```

Compiler must ensure borrowed references do not outlive the owner.

This reduces reference-count traffic and avoids accidental ownership cycles.

## 6.3 Linear or affine types

A linear value must be used exactly once. An affine value may be used at most once.

These systems make ownership transfer explicit.

Good for:

```text
resources
files
buffers
unique objects
manual-free-like safety
```

But they can feel restrictive in a general-purpose language.

## 6.4 Region-based memory

Objects are allocated into regions/scopes. The whole region is freed at once.

Example:

```text
enter region
allocate many objects
use them
exit region -> free all
```

Advantages:

```text
fast allocation
fast cleanup
cycles inside region do not matter
low runtime overhead
```

Problems:

```text
objects cannot easily outlive their region
long-lived dynamic graphs are hard
may retain too much memory until region exits
```

Regions are very useful as an optimization or optional feature, but probably not enough as the only memory model.

## 6.5 Escape analysis

The compiler checks whether an object escapes its local scope.

If it does not escape, it can be stack-allocated or freed automatically at scope exit.

Example:

```text
function f() {
    x = new Object()
    use(x)
}
```

If `x` never leaves `f`, it does not need heap allocation or refcounting.

Benefits:

```text
transparent to user
reduces heap pressure
reduces refcount operations
```

Limits:

```text
does not solve general cycles
cannot handle highly dynamic escaping structures
requires conservative fallback
```

Escape analysis is best treated as an optimization, not the main memory model.

---

# 7. Possible Language-Level Design

A practical design could use multiple reference kinds:

```text
own/strong reference
weak reference
borrowed reference
raw/unsafe reference, maybe only in unsafe code
```

Example semantics:

```text
let a = new Node()
let b = new Node()

a.child = strong b
b.parent = weak a
```

Or with inferred defaults:

```text
object fields are strong by default
backrefs must be weak
temporary locals may be borrowed
compiler inserts retain/release
```

For a simple language, a good first version might be:

```text
locals: strong by default
object fields: strong by default
explicit weak fields available
compiler inserts retain/release
manual or optional cycle collection later
```

---

# 8. VM Bytecode Implications

If the VM bytecode is low-level, memory management operations need to be explicit or compiler-inserted.

Possible bytecode operations:

```text
ALLOC type_id
INCREF r1
DECREF r1
STORE_FIELD obj, field, value
LOAD_FIELD dst, obj, field
WEAK_STORE_FIELD obj, field, value
WEAK_LOAD dst, weakref
DROP r1
```

Better: make high-level object operations responsible for refcount correctness so bytecode authors cannot easily forget it.

For example, instead of exposing raw field writes:

```text
STORE_FIELD object, field, value
```

The VM internally performs:

```text
retain(value)
old = object.field
object.field = value
release(old)
```

This is safer than requiring bytecode to manually emit retain/release around every field mutation.

---

# 9. Important Caveats

## 9.1 Destructors can cascade

When one object reaches zero, it may release other objects, which release more objects.

This can cause deep recursive destruction.

Mitigation:

```text
use an explicit release queue
process decrements iteratively
avoid recursive destructor chains
```

## 9.2 Finalizers are dangerous

Finalizers/destructors can make collection harder, especially with cycles.

Problems:

```text
object resurrection
undefined destruction order
cycles containing finalizers
side effects during memory cleanup
```

Keep finalizers limited if possible.

Prefer deterministic `close`, `dispose`, or `defer` for external resources.

## 9.3 Weak references need validity checks

A weak reference that does not keep the object alive must not become a dangling pointer.

Safe weak refs require either nulling, generation checks, or control blocks.

## 9.4 Reference count overhead

Every assignment may become retain/release traffic.

Optimizations:

```text
borrow locals where possible
move instead of copy
elide redundant inc/dec pairs
stack-allocate non-escaping objects
batch decrements
```

## 9.5 Host/native integration

If native code can hold VM objects, those references must be visible to the memory manager.

Options:

```text
native handles increment refcounts
native roots registered with VM
native references only valid during callback
```

---

# 10. Recommended Path

A reasonable staged design:

## Stage 1: Basic reference counting

Implement:

```text
object headers with ref_count and type_id
retain/release
field metadata
safe field assignment
deterministic destruction
```

Success criteria:

```text
acyclic objects are freed immediately
field overwrites release old values
locals/globals maintain correct counts
destruction does not recurse unsafely
```

## Stage 2: Weak references

Add:

```text
weak fields
safe weak access
weak nulling or weak control blocks
```

Use weak refs for:

```text
parent pointers
observer links
backreferences
cache entries
```

Success criteria:

```text
common parent-child cycles no longer leak
accessing a dead weak target is safe
```

## Stage 3: Compiler assistance

Add:

```text
ownership annotations
borrowed temporaries
move semantics
escape analysis where easy
retain/release elision
```

Success criteria:

```text
compiler reduces unnecessary refcount operations
common code does not need manual memory annotations everywhere
ownership mistakes are caught early
```

## Stage 4: Optional cycle collector

If leaks from arbitrary cycles become a real problem, add a tracing cycle detector over refcounted objects.

Success criteria:

```text
unreachable cycles are eventually reclaimed
normal acyclic objects still die immediately
cycle collection can be triggered predictably
```

---

# 11. Overall Conclusion

Reference counting is a good first memory-management strategy for a small VM because it is understandable, deterministic, and relatively easy to implement.

The main unsolved problem is cycles.

The meaningful approaches are:

```text
explicit weak references
ownership/borrowing rules
region allocation
escape analysis
linear/affine types
hybrid reference counting plus cycle detection
```

The most practical path is probably not to solve everything at once.

Start with safe, correct reference counting. Add weak references for obvious backedges. Design the object model so every object knows its layout. Then the VM remains compatible with a future cycle detector or tracing collector if the language later needs one.

The key design rule is:

```text
Every reference must have a known ownership meaning.
```

If the VM and compiler always know whether a reference is strong, weak, borrowed, or unsafe, then memory management remains tractable even with a low-level bytecode.
