# Descriptor Table: Concrete Plan

The concrete shape of the descriptor table for the current implementation, and exactly what it is
used for. The conceptual exploration (GC kinds, finalizer-vs-destructor, module format) is in
RUNTIME_DESCRIPTORS.md. This narrows that to what the existing struct and reference-counting code
needs next.

## What exists today to build on

- Object header is `[descriptor id: u64][refcount: u64][fields]` (`OBJECT_HEADER_SIZE` 16,
  `REFCOUNT_OFFSET` 8). The descriptor id is already written at construction but nothing reads it
  yet.
- The compiler holds a `StructLayout` per nominal type: a descriptor id, and fields with byte
  offsets and types.
- `IncRef`/`DecRef` adjust the count. `DecRef` frees the section at zero but does not release the
  object's reference fields, so anything reachable only through those fields leaks.
- The function table (`FunctionMeta` indexed by `FuncId`, installed with `set_functions`) is the
  precedent: a runtime table the compiler populates, indexed by an id baked into the program.

## What a descriptor entry is, here

The descriptor table is a runtime table indexed by the descriptor id in the object header. Given
any object, the runtime looks up how to manage it. For the near term it needs three things:

```rust
struct Descriptor {
    // Total instance size in bytes, so the runtime can allocate by descriptor.
    size: u32,
    // Byte offsets of fields that are themselves reference-counted objects. This is the trace
    // map: reference counting walks it to release children, and a later tracing collector walks
    // the same offsets to mark.
    ref_field_offsets: Vec<u32>,
    // Optional language-defined cleanup, run when the object is freed. A FuncId into the function
    // table, so the two tables cross-link instead of storing raw addresses.
    finalizer: Option<FuncId>,
}
```

This is the `PointerOffsets` kind from RUNTIME_DESCRIPTORS.md, plus a size and a finalizer. Other
kinds (bitmap for huge objects, a dedicated array descriptor with an element descriptor, a custom
native tracer) are extensions, not needed for the first cut.

## How it is built and registered

Mirrors `collect_function_decls` and `set_functions`:

- The compiler already assigns each struct a descriptor id in `collect_struct_decls`. Build a
  `Descriptor` from its `StructLayout`: `size` from the layout, `ref_field_offsets` from the
  offsets of fields whose type is reference-counted, `finalizer` from the type's `delete` method if
  it implements the `Delete` interface (see below).
- Emit a descriptor table in program order (descriptor id is the index) and install it on the VM
  with a `set_descriptors(Vec<Descriptor>)`, like `set_functions`. The ids must line up with the
  ids written into object headers.

## What the table is used for

1. Recursive release on free (the immediate need). `DecRef` to zero becomes:

   ```text
   DecRef(obj):
     count = obj.refcount - 1
     if count == 0:
       desc = descriptors[obj.descriptor_id]
       if desc.finalizer: call it with obj
       for off in desc.ref_field_offsets:
         child = load obj at off
         schedule DecRef(child)
       free(obj)
   ```

   Do the recursion as an explicit worklist (a stack of section indices to release), not native
   Rust recursion, so a long chain cannot overflow the host stack.

2. Bringing strings and arrays under the header. Once a string or array carries a descriptor id
   and refcount header, the same `IncRef`/`DecRef` and recursive release apply uniformly, and they
   stop leaking. An array's descriptor needs element-type info (release each element), which is the
   array-descriptor extension.

3. Allocation by descriptor (optional cleanup). A `NewObject(descriptor_id)` opcode could allocate
   `desc.size` bytes and initialize the header (descriptor id, refcount 1) in one place, replacing
   the compiler emitting raw `Allocate` plus header stores. This centralizes the header ABI in the
   runtime.

4. The cycle collector, later. `ref_field_offsets` is exactly the trace map a tracing or
   trial-deletion cycle collector needs. The descriptor table is the GC's type information too, so
   building it now pays off twice.

## Recursive release versus the Delete interface

A clarification on the idea that a cleanup method could handle recursive release: keep the two
jobs separate.

- Releasing an object's reference fields should be mechanical, driven by `ref_field_offsets`, done
  by the runtime. It must not be a user-written method. Requiring each type's cleanup to remember
  to release every reference field is the same forget-a-branch hazard the type-directed
  retain/release glue avoids, and it cannot express generic containers. So recursive memory
  release is automatic from the descriptor, with no user code.
- The `Delete` interface (method `delete(self)`) is for cleanup that is not memory: closing a
  file, releasing a handle. A type that implements `Delete` has its `delete` method registered as
  the descriptor's `finalizer`, run when the object is freed. This is opt-in and rare, and
  RUNTIME_DESCRIPTORS.md's destructor-versus-finalizer caution applies (treat finalizers as a
  safety net, prefer explicit resource scopes). It is a well-known interface the compiler
  recognizes, runtime-invoked only (never called directly, to avoid double cleanup).

So the descriptor carries both: the offsets for automatic recursive release, and an optional
finalizer for custom cleanup. The interface is how a type supplies the finalizer, not how fields
get released.

Note: `delete` (the `Delete` interface method) runs when an object is reclaimed. The bare keyword
`del` is reserved for a separate future statement, an explicit early unbind/release of a binding
(Python's `del`), which lowers to a `Drop`/`DecRef` of that reference rather than to a finalizer.

## Header note for later

The current header has descriptor id and refcount but no flags word. A tracing or trial-deletion
cycle collector will want mark or color bits. Add a flags slot to the header when that lands. It
does not block the RC use of the descriptor table.

## Strings under RC: concrete plan

Arrays do not exist in the language yet, so the remaining leaky type is the string. Strings have
no reference fields, so they do not need the indirect `{len, cap, buffer}` form for RC: the simpler
inline header works, because recursive release has nothing to recurse and freeing does not need the
descriptor size. Give a string the standard object header followed by its content:

```text
[descriptor id: u64][refcount: u64][byte length: u64][bytes]
```

with the refcount at the shared `REFCOUNT_OFFSET` (8), the length at 16, and bytes at 24. The
descriptor id is a reserved sentinel for strings (an id with no registered descriptor works,
because release falls back to no reference fields and just frees, but a registered empty-ref
descriptor is cleaner).

Live paths are smaller than expected. Literal concatenation is constant-folded at compile time
(even through variable const-propagation), so it becomes a single `StoreConstantArray`, and genuine
runtime concatenation is currently unreachable. So `emit_string_concat` is dead on every reachable
path and is not a rewrite risk. The only live string paths are `StoreConstantArray` (creation) and
`PrintStr` (reading).

Changes:

1. Layout move: `StoreConstantArray` writes the headered layout, `PrintStr` reads length at 16 and
   bytes at 24. Strings get the sentinel descriptor id. `emit_string_concat` is dead, so update it
   for consistency or leave it with a note until runtime concatenation is enabled.
2. RC activation: include `ProcessedType::String` in the three `is_rc` checks (codegen retain and
   release, DCE drop retention, descriptor ref-field filter), so strings are retained, released,
   and freed, and a struct holding a string releases it recursively.

Test targets, both working today: a string field in a struct (`type Box: s: String`,
`print(b.s)` prints its value), for recursive free, and a string created in a loop, for the leak
being closed.

Note: the string type keyword is `String` (not `Str`, which parses as an unknown nominal type).
Broader string support beyond literals, variables, fields, and printing (runtime concatenation,
string parameters) has separate gaps to close, but they do not block bringing the working string
paths under RC.

## First slice

1. `Descriptor` type and a `set_descriptors` registry on the VM, plus the descriptor id already in
   the header (done).
2. Compiler builds and registers the table from `StructLayout` (ref-field offsets, size; finalizer
   left `None` until the `Delete` interface exists).
3. `DecRef`-to-zero does worklist-based recursive release using `ref_field_offsets`.
4. Test a struct holding a struct: freeing the outer releases the inner (heap returns to baseline).

Strings, arrays, `NewObject`, finalizers, and the cycle collector follow.
