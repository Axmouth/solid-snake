# Types and Objects

Design direction for the next breadth arc: user-defined types (structs/records), an interface
mechanism, and how both lower to heap objects and engage the memory model. This is a direction
document to assess, not a spec to implement blindly. Companion to LOWERING.md, CODEGEN.md,
BUILTINS.md, and the memory design in `../../solid-snake-vm/plans/memory/`.

## Why this arc, and why now

The language has scalars, strings, functions, control flow, and `print`. The only heap thing is
strings, so reference counting and cycle collection have almost nothing to manage. Structs and
objects are the first aggregates that share and can form cycles, so they are what make the memory
model earn its keep. They are also the prerequisite for doing `for`/iteration right: iteration
should go through an interface (an iterable/iterator), not be special-cased, so interfaces come
before loops over collections.

The existing type scaffolding already anticipates this. `IntermediateType`/`ProcessedType` carry
`Object { properties }`, `Custom { name }`, `Enum`, `Tuple`, `Array`, and `List` variants, and the
parser has a `type` keyword with an `ASTNode::TypeDefinition` that is currently a no-op in
lowering. So the shape is partly carved out already.

## Structs and records

### Surface

Indentation-based, consistent with the rest of the language:

```text
type Point:
    x: Int
    y: Int
```

Construction reuses call syntax rather than a brace literal, to stay close to Python and to reuse
the existing call parser:

```text
let p = Point(1, 2)
```

A call whose callee names a type is construction. A call whose callee names a function is an
ordinary call. Lowering tells them apart by looking the name up in the type table versus the
function table, so no new parser rule is needed for positional construction. Keyword arguments
(`Point(x=1, y=2)`) are a later, more pythonic addition that requires named-argument parsing.

Field read and write:

```text
let a = p.x
p.y = 5
```

Field access is a postfix `.field` in the expression parser, which currently handles only the call
postfix, so this extends that loop. Field assignment extends the assignment statement so the left
side can be an assignable place (a variable or a field access), not only a bare variable. The
existing `parse_expr_or_assignment` structure makes this natural: parse an expression, and if `=`
follows, require the left to be an assignable place.

### Nominal and structural types

The language has both, distinguished by the declaration form:

- `type Name:` (colon block) declares a nominal type: a new identity with its own descriptor,
  constructed with `Name(...)`. Two nominal types with identical fields are still distinct types.
- `type Name = <type>` (the `=` form) declares an alias: a synonym for a shape, compared
  structurally. `type Vec2 = (x: Int, y: Int)` makes `Vec2` interchangeable with that shape.
- `(x: Int, y: Int)` written inline in a type position is an anonymous structural record (a named
  tuple). It uses parentheses, not braces, so it stays in the same paren family as positional
  tuples `(Int, Int)` and avoids introducing braces into a brace-free language. A positional tuple
  and a named record are told apart by whether the elements are `name: type`. Braces are left for
  dict and map literals in value position later.

Comparison and compatibility:

- Nominal types are compared by identity (name), structural types by shape.
- A nominal value is accepted where a structural shape is expected, when its fields match. This is
  one-way only: a bare structural value is not silently a nominal type. So nominal flows into
  structural slots, not the reverse.
- Construction is nominal-only: `Name(...)` builds a named type. Structural types are shapes to
  match against, not things instantiated by an anonymous name, which keeps the two roles distinct
  (nominal is identity plus construction, structural is constraint plus shape).

Parsing note: nominal declarations (`type Name:`) already parse. Switching the inline structural
syntax from the current brace object form to paren named-tuples `(name: Type, ...)` is part of the
structural-type-checking step, since it needs tuple-versus-record disambiguation in `parse_type`.

### Value versus reference semantics

Decision to make early, because it shapes everything downstream. Two options:

- Reference objects (recommended to start): a struct value is a handle to a heap object. Assigning
  or passing it shares the object (and, under RC, bumps a count). This is the uniform, simple
  model, it matches "memory invisible to the user", and it is what RC plus cycle collection is for.
- Value objects (like Rust structs): copied by value, stack-or-inline allocated, no heap unless
  boxed. Faster for small records, but introduces move/copy semantics the user has to feel.

Recommendation: start with reference objects for all structs, so there is one consistent model
and the memory machinery has a clear job. Revisit small-struct value optimization later as an
invisible optimization (see the memory section), not as a user-visible distinction.

### Heap layout and the object header

A struct instance is a heap section. Generalize the string heap layout (`[byte length: u64][bytes]`)
into a typed object header:

```text
[ descriptor id: u32 | refcount: u32 ][ field 0 ][ field 1 ] ...
```

- The descriptor id identifies the type and indexes a type-descriptor table (see Descriptors).
- The refcount supports RC. A non-reference-counted or static object can use a sentinel.
- Fields are laid out at fixed offsets known from the descriptor. Scalar fields inline. Reference
  fields hold a heap section index (the same representation a struct handle uses).

Construction lowers to: allocate the section, write the header, store each field. Field access
lowers to a load at the field offset (the existing `LoadIndirectWithOffsetU64` and
`StoreIndirectWithOffsetU64` already do offset-based access). Reference-typed fields participate
in RC.

## Descriptors

Descriptors are the substrate that makes objects work for both the VM and the language: partly
VM-legible metadata (layout, which fields are references) and partly metadata the language gives
meaning to (finalizers, type identity). A type descriptor carries, at minimum:

- Size and field layout (offsets and types), for construction and access.
- Which fields are references, so the cycle collector can trace them and RC can release them.
- A finalizer/destructor hook, run when the object is freed (the language gives it meaning, for
  example closing a handle), kept optional so most types pay nothing.

This is the natural home for the string header too. Type descriptors and the function registry
(`FuncId`, the VM function table) are the same kind of construct: a table the runtime indexes by
id, one for data and one for code.

## Interfaces

### What they abstract

An interface names a set of method signatures a type can implement, used both for static
polymorphism (a function generic over any type that implements an interface) and, where needed,
dynamic dispatch (a heterogeneous collection of different implementers).

```text
interface Shape:
    def area(self) -> Float

type Circle:
    r: Float

impl Shape for Circle:
    def area(self) -> Float:
        return 3.14159 * self.r * self.r
```

Methods are functions whose first parameter is `self`, so they reuse the existing function
machinery (lowering, the registry, `CallFn`). A method call `c.area()` lowers to a call with `c`
as the `self` argument.

### Dispatch

- Static dispatch (recommended default): when the concrete type is known, the call resolves to a
  specific function id at compile time, with no runtime lookup. This is the common case and the
  fast one.
- Dynamic dispatch (later): a value typed as an interface carries a pointer to a vtable (a small
  descriptor of function ids for that type's implementation), and calls indirect through it.
  Needed for heterogeneous collections, but adds a fat-pointer representation and an indirect
  call, so defer until there is a need.

### Interfaces and generics are intertwined

Static polymorphism needs generics (a function `def largest[T: Ord](items: ...)`). Full generics
are a large feature (monomorphization or dictionary passing). Recommendation: start with concrete
interfaces and methods (no type parameters), which already enables `impl` blocks and method calls,
then add bounded generics as a following step. This keeps each step shippable.

### Iteration, the reason to do interfaces before `for`

Define iteration through an interface so it generalizes across arrays, ranges, and user types:

```text
interface Iterator:
    def next(self) -> Option[Item]

interface Iterable:
    def iter(self) -> some Iterator
```

`for x in xs:` then desugars to: get an iterator from `xs`, loop calling `next`, bind `x`, stop on
the end sentinel. This needs `Option`/enums and at least a little generics, so it sits after the
struct and interface basics. Doing it this way means `for` is not a one-off, and range becomes
just another `Iterable`.

## Type system integration

- Declarations populate a type table mapping a name to a `ProcessedType` (likely `Object`/`Custom`
  with the field map, plus a descriptor id). The lenient form keeps `Custom { name }` until
  resolution binds it to the concrete layout, consistent with the `Ir<IntermediateType>` then
  `Ir<ProcessedType>` flow.
- Field access type-checks against the declared field types. Method calls against the interface
  signatures. Errors are produced at the lenient level (see LOWERING.md), so the strict IR codegen
  consumes cannot hold an ill-typed field access.
- Forward references (a type used before its declaration, mutually recursive types) need a
  declaration-collection pass first, mirroring `collect_function_decls`.

## Memory model interaction

Structs are where RC plus cycle collection start mattering, and the guiding principle stays:
memory management is invisible to the end programmer, with explicit controls strictly opt-in (see
`../../solid-snake-vm/plans/memory/OVERVIEW.md` and the invisible-memory principle).

Baseline: reference-typed values are reference counted. Assignment and passing bump the count,
drops release it, and the descriptor tells the runtime which fields are references to release
transitively. Cycles are handled by the cycle collector, so the user never thinks about it.

### Lesson from Ante (blending borrowing and RC)

Ante (verdagon.dev/blog/ante-blending-borrowing-rc) defaults to borrow checking and opts into RC
with a `shared` keyword. We take the opposite default on purpose, RC-first and invisible, but the
transferable idea is RC-operation elision: keep RC as the semantic model, then remove inc/dec
where a reference is provably unique or borrowed within a scope. Ante frames this as the
difference between "the only reference" (Rust) and "the only usable reference", with a temporary
compile-time uniqueness (a "compile-time RefCell") that grants exclusive access in a bounded scope
without runtime checks.

For us that becomes a later optimization pass, not a v1 feature and not user-visible: where
analysis proves a reference does not escape and is not aliased, elide the RC traffic and possibly
stack-allocate. Also worth borrowing is shape-stability as a safety property (a reference stays
valid under mutations elsewhere), which suits reference objects with fixed layouts. None of this
changes the surface language. It only makes the invisible default cheaper. The explicit opt-in
controls the principle allows (`using`/`with`, `defer`) remain the user-facing escape hatches when
someone does want to be deliberate.

## Codegen and VM touchpoints

- Allocation by descriptor: a way to allocate an object of a given descriptor and write its
  header. Field load/store reuse the existing offset instructions.
- Methods reuse functions and `CallFn`. `self` is the first argument. Dynamic dispatch later adds
  a vtable indirection.
- RC needs increment/decrement operations on reference values and a release path that consults the
  descriptor. The cycle collector is a larger runtime piece (its own plan under `plans/memory/`).
- Passing `self` plus arguments must fit the calling convention's argument registers. The
  argument count is currently capped (see CODEGEN.md), so method arity interacts with that limit.

## Suggested phasing

1. Structs only: declaration, construction, field read and write, lowering to heap objects with a
   header and a descriptor id. Naive or no RC at first (accepting a leak), to keep the step small
   and testable.
2. Type descriptors: the descriptor table, field layout, reference-field marking, optional
   finalizer. Generalize the string header into this.
3. RC on objects: inc/dec on share and drop, release via descriptor. Measure.
4. Interfaces and methods (concrete, no generics): `impl` blocks, static method dispatch.
5. Bounded generics, then `Option`/enums, then `Iterator`/`Iterable` and `for`.
6. Cycle collection.
7. RC-elision and small-object value optimization (the Ante-inspired invisible optimizations).

Each step is shippable and testable on its own.

## Settled decisions

- Nominal via `type Name:`, structural via `type Name = (...)` and inline `(x: Int, y: Int)`,
  with one-way nominal-into-structural compatibility. Construction is nominal-only, `Name(...)`.
- Structural types use parentheses (named tuples), not braces. Braces are reserved for dict and
  map literals in value position.

## Open questions

- Value versus reference structs: start reference-only (recommended), or allow value structs from
  the start. Affects the whole model.
- Keyword-argument construction `Point(x=1, y=2)` as a later addition (needs named-argument
  parsing). Positional `Point(1, 2)` is the starting point.
- Interface dispatch default and when dynamic dispatch is worth its representation cost.
- How much of generics to take on, and monomorphization versus dictionary passing.
- Descriptor format and whether the refcount lives in the header or a side table.
- Mutation and shape-stability: lock field layout once declared, to keep references valid under
  mutation (the Ante shape-stability property).
