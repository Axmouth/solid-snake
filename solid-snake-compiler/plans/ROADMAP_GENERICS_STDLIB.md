# Roadmap: generics, formatting, and the standard library

This plan covers the next arc of the language after growable lists. It records where the
implementation stands, the one design gap that most near-term features depend on, and a phased plan
to reach a real standard library. It is meant to be read cold, without prior context.

## Where the implementation stands

### Runtime (solid-snake-vm): stable

The register VM, reference counting, and the descriptor table are coherent and do not need
structural change for this arc.

- Object header is `[descriptor id: u64][refcount: u64][payload]` (`OBJECT_HEADER_SIZE` 16,
  `REFCOUNT_OFFSET` 8). Strings and arrays store a length at offset 16 and data at 24.
- Reference counting is driven by a descriptor table. `Descriptor { size, ref_field_offsets,
  finalizer, array_elem_ref }` tells `DecRef`-to-zero how to recursively release an object. Structs
  trace `ref_field_offsets`. Arrays trace inline elements (`array_elem_ref: Some`). A list is a
  struct `{len, cap, backing}` with one universal descriptor whose backing field is a traced
  reference, and the backing array traces its own elements.
- I/O and collection primitives are builtins, not opcodes. A builtin rides `CallFn` with the high
  id bit set (`FUNC_BUILTIN_FLAG`, `BuiltinFn` registry in `opcodes.rs`) and dispatches to a native
  handler in `executor/interpreted/builtins.rs` that reads arguments from R1.. and writes R0.
  Current builtins: `Write*`, `ReadLine`, `ReadInt`, `ArrayLen`, `ArrayGet`, `ListGet`, `ListPush`.
- The executor owns the decoded program (`preprocess_bytecode` stores it), which lets a `Delete`
  finalizer run re-entrantly from inside `DecRef`.

The builtin versus opcode boundary is the intended long-term shape: opcodes are the machine, builtins
are the host-function layer, and anything expressible in the language should live in the prelude or
standard library rather than as a builtin. The typed `Write*` builtins and the integer parse inside
`ReadInt` are documented native intermediates, meant to migrate to in-language standard functions
over the raw `Write` and `ReadLine` once formatting is expressible.

### Compiler front end: works, but carrying debt

Three points are worth naming so they are addressed rather than worked around.

1. `intermediate_pass1.rs` is a single large pass performing declaration collection, method
   hoisting, generic instantiation, overload resolution, lowering, and dead-code elimination
   together. It works, but every feature threads more state through one `AnalysisContext`. The
   pass split has been deferred repeatedly and grows more expensive with each feature.

2. There is no dedicated type checker. Types flow leniently through `Ir<IntermediateType>` and are
   resolved as a side effect of lowering and overload matching. This has held up because
   monomorphization and overloading force call-site types concrete, so exact-match resolution
   suffices. It will not hold up for good type errors or for generic types.

3. Constant folding is aggressive and folds through variables. This means runtime string
   concatenation and string parameters are effectively untested rather than working, because the
   literal cases fold away before reaching codegen. `emit_string_concat` is written but unreachable
   under folding. This is a latent gap.

### The prelude experiment worked, and has hit its ceiling

Writing `Iterator`, `Range`, and `range` in the language and prepending the prelude to every program
was the right approach and scales past one file. Its limit is that `Iterator.next` returns a
hardcoded `Int` because protocols cannot be parameterized. That single constraint is the wall the
next features run into.

## The central dependency: generic types

Nearly every near-term feature funnels into one gap. Generic functions exist (monomorphization via
`substitute_type`, `pending_instances`, `mangle_instance`), but types and protocols are not
parameterized. Without generic types:

- `for` over arrays and lists cannot go through the `Iterator` protocol uniformly, because the
  element type is not `Int`.
- `List[T]`, `Map[K, V]`, and a real `Iterator[T]` cannot be written in the prelude.
- The empty `list()` constructor stays blocked, because there is no element type to infer.

So the plan divides into a pragmatic track that unblocks real programs without generics, and a
foundational track (generic types) that unlocks the actual standard library.

## Phased plan

### Phase 1: `for` over arrays and lists (pragmatic, small) [done]

Done. `for x in seq:` resolves the iterable's static type before lowering (via a speculative,
side-effect-free probe that flattens into a throwaway temporary and rolls back any diagnostics), then
branches: arrays and lists take an index loop, everything else keeps the `Iterator` protocol path.
The whole desugar lowers in one pass inside a dedicated scope so temporaries drop exactly once. A
latent bug surfaced and was fixed along the way: variable-to-variable assignment (`let b = a`) now
carries the source type to the target, which the collection probe and later indexing both rely on.

The iterable's static type is already known at desugar time (`array_inner_types` and the list
element type). Rather than forcing collections through the `Iterator` protocol, branch at desugar:
when the iterable is an array or list, emit an index loop directly.

```
for x in xs:            # xs is an array or list of T
    body

# desugars, in its own scope, to:
let $arr = xs
let $i = 0
while $i < len($arr):
    let x = $arr[$i]    # typed T from the collection element type
    body
    $i = $i + 1
```

`$arr` binds once and is retained on bind and released when the for-scope drops, reusing the
existing scope-drop machinery. `x` is a fresh temp of the element type each iteration. No generics
and no VM changes are required. This is a stopgap until generic protocols exist, at which point
`for` unifies back onto the `Iterator` path. Record it as a stopgap so the two paths are merged
later rather than left divergent.

### Phase 2: runtime strings and formatting (foundational, needed regardless)

This is a prerequisite for formatting and most of the standard library, and it closes the gap where
folding masks the runtime string path.

- Add native builtins `IntToStr`, `FloatToStr`, `BoolToStr` that allocate a headered string,
  reusing the digit logic already present in the write handlers.
- Make `emit_string_concat` reachable and tested with non-constant operands. Add a debug flag that
  disables constant folding so the runtime string path can be exercised in tests.
- Fix string parameters (the type-mismatch gap).

Once this lands, the typed `Write*` builtins can begin migrating to in-language standard functions
over the raw `Write`, which was always the intended end state.

### Phase 3: generic types and generic protocols, with a type-checker carve-out (foundational)

This is the largest item and the real unlock for a standard library. Extend monomorphization from
functions to types, and carve a dedicated typing pass out of the mega-pass while doing it, because
generic types need real substitution and inference regardless.

- Parse `type Box[T]:` and `protocol Iterator[T]:`, reusing `parse_type_params`.
- Add a `GenericTypeTemplate` analogous to the function `GenericTemplate`, instantiated on first
  concrete use, mangled via `mangle_instance`, and registered as a normal descriptor per
  instantiation.
- Generalize `substitute_type` to substitute inside field types and method signatures, not just
  function signatures.
- Replace the hardcoded `Iterator.next(self) -> Int` with `Iterator[T].next(self) -> T`, which makes
  `for` over any iterable uniform and folds Phase 1 back onto the protocol path.
- Unblock `list[T]()` empty construction (element type from the annotation) and allow `List[T]` and
  `Map[K, V]` to be written in the prelude.

Type-checker carve-out: split a dedicated typing and inference pass out of `intermediate_pass1.rs`
as part of this phase. Generic-type resolution should live in that pass rather than being bolted
onto the existing lenient side channel. This pays down front-end debt instead of adding to it, and
gives a home for real type errors.

### Phase 4: standard library and prelude split (the standard-library moment)

With generic types in place, the prelude can express real containers and iterators, so this is when
a standard library becomes worth assembling.

- Grow the single prelude file into a small embedded standard tree, still prepended, not yet
  modularized.
- Write array and list iterators and a generic `Iterator[T]` in the language, so `for` runs through
  one protocol.
- Migrate the typed `Write*` builtins and the parse in `ReadInt` into in-language standard functions
  built on `Write`, `ReadLine`, and the Phase 2 formatting builtins. Keep the native builtin layer
  thin and low-level, as the syscall layer for I/O bytes, collection memory operations,
  number-to-string, and later file and network access.

### Phase 5: list and array polish (small)

- Add list `pop` and `set` as builtins over the existing backing layout. Neither is blocked.
- The empty `list()` constructor is unblocked by Phase 3.

## Modules are deferred on purpose

The standard library is not blocked on a module or import mechanism. It is blocked on generic types.
The prelude-prepend approach is the correct two-layer shape (thin native builtins underneath,
in-language library on top) and scales past one file. Modules become worth building when the prelude
grows large enough to want namespacing, or when user programs span multiple files. The `extend`
ownership gate and the import design are already written to slot in at that point. Pulling modules
forward now would be a large detour that unblocks nothing on the current horizon.

## Recommended order

1. `for` over arrays and lists (Phase 1).
2. Runtime strings and formatting (Phase 2).
3. Generic types and protocols, with the type-checker carve-out (Phase 3).
4. Standard-library assembly and prelude split, including migrating `Write*` and `ReadInt` into the
   language (Phase 4).
5. List and array polish (Phase 5).
6. Modules and imports only when a real second file or namespace pressure appears.

## Open items carried from earlier work

These remain deferred and are not blockers for this arc, but are recorded so they are not lost.

- Early-return drops for non-parameter locals need CFG-based drop insertion. Reference parameters
  are already released on every return path, so functions taking reference arguments do not leak.
- Reference cycles leak until a cycle collector exists.
- Dynamic dispatch (vtables) needs a fat-pointer representation, and becomes relevant when
  heterogeneous collections do.
- Escape-analysis RC elision (drop instead of reference counting for non-escaping single-owner
  objects) is the planned optimization once the above are settled.
