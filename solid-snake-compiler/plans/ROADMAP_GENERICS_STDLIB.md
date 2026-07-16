# Roadmap: runtime strings and the standard library

This is the plan of record for the next arc: runtime string building and formatting, then a real
standard library. It records where the implementation stands and a phased plan with implementation
detail. It is meant to be read cold, without prior context. Generic types, generic-backed iteration,
and the type-system carve-out that these earlier depended on are done (see `GENERIC_TYPES.md`).

## Where the implementation stands

### Language, working today

Variables and reassignment, Int/Float/Bool/String, arithmetic and unary, comparisons, `if`/`elif`/
`else`, `while`, `for x in e` (unified through the iterator protocol for user types, arrays, and
lists), functions with recursion, nominal structs (construction, nested field read and assign),
methods with static dispatch, `protocol` with nominal conformance, `extend`, the `Delete` finalizer,
generics over functions and types (monomorphization), overloading by parameter types, variadic
`print`, `read_int`/`read_line`, arrays, growable lists, and reference counting throughout.

### Runtime (solid-snake-vm): stable

- Object header `[descriptor id: u64][refcount: u64][payload]` (`OBJECT_HEADER_SIZE` 16,
  `REFCOUNT_OFFSET` 8). Strings and arrays store a length at offset 16 and data at 24.
- Reference counting is driven by a descriptor table (`Descriptor { size, ref_field_offsets,
  finalizer, array_elem_ref }`). Structs trace `ref_field_offsets`, arrays trace inline elements, a
  list traces its backing array.
- I/O and collection primitives are builtins, not opcodes: a builtin rides `CallFn` with the high id
  bit set (`FUNC_BUILTIN_FLAG`, `BuiltinFn` registry in `opcodes.rs`) and dispatches to a native
  handler in `executor/interpreted/builtins.rs` reading args from R1.. and writing R0. Current:
  `Write*`, `ReadLine`, `ReadInt`, `ArrayLen`, `ArrayGet`, `ListGet`, `ListPush`.

The builtin versus opcode boundary is the intended long-term shape: opcodes are the machine, builtins
are the host-function layer, and anything expressible in the language should live in the standard
library. The typed `Write*` builtins and the integer parse in `ReadInt` are documented native
intermediates, meant to migrate to in-language standard functions over raw `Write`/`ReadLine` once
formatting is expressible.

### The type system

`intermediate_pass1.rs` is still one large pass, but the type machinery is now carved into
`type_system` (the variable type environment and pure type operations) and `layout` (struct layouts
and descriptor allocation), and a single structural inference engine (`infer_expr_type`) is the
source of truth for temp and declared-variable types. A fully separate typing pass that runs before
lowering is blocked on splitting scope construction out of IR emission, deferred deliberately (see
`GENERIC_TYPES.md`). None of that blocks this arc.

### The latent gap this arc closes

Constant folding is aggressive and folds through variables, so runtime string concatenation and
string parameters are effectively untested rather than working: the literal cases fold away before
reaching the runtime path. `emit_string_concat` is written but unreachable under folding. This is the
gap Phase A closes.

## Phase A: runtime strings and formatting (the unlock)

The prerequisite for formatting and most of the standard library.

- **A1. A no-fold debug flag (`--no-opt`).** Constant folding hides the runtime string path, so it
  cannot be tested today. A flag that disables folding makes non-constant concatenation exercisable
  and is the prerequisite for trusting everything below. Thread it from the CLI and the test harness
  into the folding decision in the mega-pass. Small.
- **A2. Runtime string concatenation and string parameters.** `emit_string_concat` already allocates
  the headered `[descriptor][refcount][len][bytes]` layout. Make it reachable with non-constant
  operands (behind A1) and tested, and fix the string-parameter type gap so functions can take and
  return `String` and pass strings through calls. Medium.
- **A3. Number-to-string builtins.** `IntToStr`, `FloatToStr`, `BoolToStr` as native builtins that
  allocate a headered string, reusing the digit logic already in the write handlers. These names are
  the low-level native identifiers, not a user-facing surface: the language layer builds one unified
  `str` on top of them (A4). Medium.
- **A4. A unified `str` surface, over the builtins.** The user-facing conversion is a single name,
  not three. Two layers, both in the language:
  - Overloaded `str(x)` in the prelude for the scalars, each calling its builtin: `def str(x: Int) ->
    String`, `def str(x: Float) -> String`, `def str(x: Bool) -> String`, and `def str(x: String) ->
    String` (identity). This reuses the overload table, so `str(anything scalar)` resolves by type.
  - A `Display` (or `Show`) protocol, `def str(self) -> String`, so user types participate in the same
    surface by implementing `str(self)`. The scalar `str` overloads are the built-in conformances
    that call the builtins. A struct's `str(customValue)` resolves to its method. This is the
    "shared protocol that calls builtins" shape: the protocol is the extensible face, the builtins
    are what the scalar conformances call underneath.
  - With `str` in place, simple formatting (`print`, string interpolation later) is expressible over
    raw `Write` plus `str`, rather than the typed `Write*` intermediates, setting up Phase B's
    migration.

## Phase B: the standard library

With runtime strings and generic types in place, the library becomes worth assembling.

- **B1.** Grow `prelude.ss` into a small embedded standard tree (still `include_str!`-prepended, not
  modularized). Modules stay deferred (see below).
- **B2.** The `print` half is done: `print` desugars to `write_str(str(arg))` per argument with
  `write_byte` separators and a trailing newline, so the typed `WriteInt`/`WriteFloat`/`WriteBool`
  builtins are retired (their ids 1 through 3 are now unused). The raw output primitives are `Write`,
  `write_str`, and `write_byte`. The `read_int` half is deferred: moving its parse into the language
  needs in-language access to a string's bytes (indexing or iteration over its characters), which does
  not exist yet, so `ReadInt` stays native for now. Keep the native builtin layer thin: the syscall
  layer for I/O bytes, collection memory ops, number-to-string, and later file and network access.
- **B3.** Generic collections. List `pop` and `set` are done (builtins mirroring `push`, with correct
  reference-element RC: `set` retains the new element and releases the old through the full release
  cascade, not a bare decrement). Still open:
  - Empty `list()` is done, via `let`-type annotations. `let x: T = expr` now parses an optional type
    annotation that becomes the variable's declared type (checked against the initializer and used as
    a construction hint). `let xs: List[Int] = list()` builds an empty list whose element type comes
    from the annotation, as an empty backing array wrapped in a zero-length list, then grown by push.
    Ordinary inference still applies wherever the type is determinable from the initializer
    (`let xs = list([1, 2, 3])` needs no annotation). Only a list with no element anywhere in its
    initializer needs one. Inferring an empty container's element type from downstream uses (a first
    `push`, say) is deliberately not done by an ad-hoc scan: doing it properly, unifying across all
    uses rather than guessing from one, belongs to the dedicated inference pass tracked in
    `GENERIC_TYPES.md`, not a special case here.
  - `Map[K, V]` is done for string keys: a native, hashed, open-addressing map (`IntermediateType::Map`,
    a `Map` keyword). `map()` builds an empty map (key and value types from the annotation), `set`
    inserts or updates, `m[k]` reads, `has` tests membership, `len` counts. Keys and values are
    reference counted: `set` retains the key and (for reference values) the value, releasing a
    replaced one. A universal map descriptor with an `is_map` flag drives release, tracing every
    entry's key and its value when values are references. Whether values are references is stored in
    the map object, so one descriptor serves all maps. Non-string keys (`Int`, arbitrary `K`) need a
    hash and equality mechanism (a `Hash`/`Eq` protocol) and are a noted extension. Iterating a map
    (keys, values, pairs) is not built yet.
  - `List[T]`/`Map[K,V]` as generic types written in the language (rather than compiler-special) would
    need array primitives (allocate, set, grow) exposed to the language first, plus, for a language
    `Map`, the hash/equality protocols above.

## Phase D: overloaded constructors (reuses the overload table)

Today construction is a single implicit positional constructor: a call whose callee names a type
matches its arguments against the fields in order. Overloading is a natural fit for giving a type
more than one way to be built (`Point(x, y)` and `Point(scalar)` making a diagonal, say).

Approach, building on the existing overload machinery:
- Register the implicit all-fields constructor as an overload entry under the type name, keyed by the
  ordered field types, so construction resolves through the same overload table as functions and
  methods.
- Allow user-defined constructor overloads under the type name, resolved by argument types. A
  convenience constructor ultimately calls the implicit all-fields constructor to build the object
  (for example `def Point(r: Float) -> Point: return Point(r, r)`, where the inner call resolves to
  the field constructor keyed by `(Float, Float)`).
- Resolution picks the overload whose parameter types match the call, exactly as elsewhere. A user
  constructor whose argument types collide with the field constructor is ambiguous and rejected.

Open design points to settle when starting: the syntax for declaring extra constructors (a free
function named after the type versus an `init`-style member in the type body), and how this reads for
generic types, where the field constructor is per instantiation. Independent of the string and
std-lib work, so it can land whenever convenient.

## Phase C: generic protocol conformance checking (smaller, fits anywhere)

Parameterized protocol references in `type`/`extend` headers (`type Range(Iterator[Int])`), checked
by substituting the protocol's type parameters against the conformance arguments before matching
methods. Folds into the `ProtocolRegistry`. Deferred from the generics work because method dispatch
is structural by name, so it was not required for unified iteration. It is type-checking polish.

## Recommended order

1. Phase A: A1 (no-fold flag), then A2 (runtime concat + string params), then A3 (number-to-string),
   then A4 (the unified `str` surface, overloaded scalars plus the `Display` protocol).
2. Phase B: B1, B2, B3.
3. Phases C (generic protocol conformance) and D (overloaded constructors) wherever convenient. Both
   are independent of the string and std-lib work. D pairs naturally with A4, since the `Display`
   protocol and the constructor overloads both lean on the same overload table.

## Deferred on purpose

- **Modules and imports.** The standard library is not blocked on a module mechanism. The
  prelude-prepend approach is the correct two-layer shape and scales past one file. Modules become
  worth building when the prelude grows large enough to want namespacing, or when user programs span
  multiple files. Pulling them forward now unblocks nothing.
- **The scope/lowering split** that would make type resolution a literal pre-lowering pass. Large, no
  user-facing value now. Do it when good diagnostics become a priority (`GENERIC_TYPES.md`).
- **Early-return drops for non-parameter locals** need CFG-based drop insertion. Reference parameters
  are already released on every return path, so functions taking reference arguments do not leak.
- **Reference cycles** leak until a cycle collector exists.
- **Dynamic dispatch (vtables)** needs a fat-pointer representation, relevant when heterogeneous
  collections appear.
- **Escape-analysis RC elision** (drop instead of reference counting for non-escaping single-owner
  objects) is the planned optimization once the above settle.
