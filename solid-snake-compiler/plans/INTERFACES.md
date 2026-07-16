# Interfaces (Protocols), Methods, and Generics

The design for behavior abstraction: protocols, methods, conformance, and how generics use them.
Companion to TYPES_AND_OBJECTS.md (nominal structs and structural records) and the descriptor and
reference-counting design under `../../solid-snake-vm/plans/memory/`.

## One protocol system, nominal

There is a single protocol system and it is nominal: conformance is explicit and protocols are
compared by identity, not by shape. Structural typing is not used for behavior. The two stay
cleanly split:

- Data shapes use structural records, `(x: Int, y: Int)`, compared by shape.
- Behavior uses nominal protocols, compared by name.

Go-style structural conformance (any type with the right methods conforms automatically) is
deliberately excluded, because it undercuts the explicitness the language wants.

## Protocols

A protocol declares a set of method signatures a type can implement:

```text
protocol Shape:
    def area(self) -> Float
```

The keyword is `protocol` (Python's `Protocol`, Swift's `protocol`). Methods take an explicit
`self` first parameter and use the same `def` syntax as free functions.

## Methods live in the type body

A type's own fields and methods are written together in its block, the way Python keeps methods in
the class body. Conformances known when the type is defined are declared in the header, Python's
base-class style:

```text
type Circle(Shape):
    r: Float

    def area(self) -> Float:
        return 3.14159 * self.r * self.r
```

`type Circle(Shape, Drawable):` lists multiple protocols. Methods that satisfy a declared protocol
live in the body alongside inherent methods.

## extend blocks: split methods and conform retroactively

Conformance is not limited to the type's definition. An `extend` block adds methods or conformance
to a type defined elsewhere, which is what makes "define my own protocol and apply it to an
existing type" possible while staying nominal. One keyword, two uses, each gated by ownership:

- `extend Type:` adds inherent methods. Allowed only when you own the type. This is how a type's
  methods can be split across files within its own module.
- `extend Type(Protocol):` adds protocol conformance, including retroactively to a type you did
  not author. Allowed when you own the type or the protocol.
- `extend ForeignType:` (inherent methods on a type you do not own, with no protocol) is not
  allowed. To add behavior to a foreign type, go through a protocol you own.

```text
protocol Drawable:
    def draw(self)

extend Circle(Drawable):
    def draw(self):
        ...
```

This is Swift's extension model (a type's body plus extension blocks), with Rust's coherence rule
on top. Inherent methods in the body remain the common, pythonic case; `extend` covers the rest.

## Coherence and module-qualified identity

Retroactive conformance raises the orphan problem: two places adding the same protocol to the same
type would conflict. The rule: you may add a conformance only if you own the type or the protocol.

Protocols and types are identified by their fully-qualified path, so `module1.Protocol1` and
`module2.Protocol1` are distinct; the bare name is a local alias resolved by imports. Conformance
lookup and the orphan rule use the qualified identity, so same-simple-name clashes across modules
are fine.

This depends on the module system, which does not exist yet. In a single program the orphan rule
is satisfied trivially because everything is owned locally, and `extend` is intra-module
organization. Design for it now, enforce the checks when modules land.

## Dispatch

- Static dispatch is the default: when the concrete type is known, a method call resolves to a
  specific function id at compile time, with no runtime lookup. This is the common, fast case.
- Dynamic dispatch comes later: a value typed as a protocol carries a vtable (a small table of the
  type's method function ids), and calls indirect through it. Needed for heterogeneous
  collections, so it is deferred until there is a use, since it adds a fat-pointer representation
  and an indirect call.

Methods reuse the function machinery already in place: a method is a function whose first parameter
is `self`, called through the function registry and `CallFn`. The `self` plus arguments must fit
the calling convention's argument registers, so method arity interacts with the argument-register
limit noted in CODEGEN.md.

## Generics

The target is bounded parametric generics at least as expressive as Python's, implemented with a
uniform representation rather than monomorphization:

```text
def largest[T: Ord](items: [T]) -> T
```

Every value already fits a machine register, a scalar value or a heap handle, so a generic
parameter `T` has a uniform representation with no per-type specialization. The operations a
generic body needs (comparison, retain and release, protocol methods) come from the bound's
witness, the table of the conforming type's method ids, passed alongside the value. This gives
write-once-works-for-many reuse without code duplication.

Monomorphization (a specialized copy per type argument, as in Rust or C++) is a later performance
optimization, not a requirement, and the uniform path is the natural default given the register
representation.

## Delete is the first well-known protocol

`Delete` (method `delete(self)`) is the finalizer protocol. A type implementing it has its
`delete` method recorded as its `descriptor.finalizer`, run when the object is reclaimed at
reference count zero. It is runtime-invoked only, never called directly. See
`../../solid-snake-vm/plans/memory/DESCRIPTOR_TABLE.md` for how the finalizer fits the descriptor
and the separation between automatic field release and custom cleanup.

## Build order

1. Methods in the type body (inherent), reusing functions plus `self`, static dispatch. Done.
2. `protocol` declarations and conformance, header form first. Done.
3. `extend` blocks (inherent and conformance), with the ownership gate. Done, except the full
   ownership gate, which waits on modules (a single program owns everything locally). The extend
   target must be a known type today.
4. `Delete` wired to `descriptor.finalizer`.
5. Bounded generics. Done, via monomorphization (see below) rather than uniform representation.
6. Dynamic dispatch (vtables) when heterogeneous collections need it.

Decided: the keyword is `extend` (over `impl` or `extension`). Generics use monomorphization for now
(uniform representation plus witnesses remains the documented long-term option, mainly for separate
compilation of generics across modules; it is not required for whole-program compilation).

## Generics (monomorphization)

A generic function `def name[T: Bound](...)` is a template, not compiled at its definition. At each
call site the type arguments are inferred from the argument types, each bound is checked (the
concrete type must conform to the bound protocols), and a specialized instance is produced by
substituting the type parameters, mangled `name$Type`, registered, and lowered once (deduplicated).
A worklist drains instances after the main pass, so an instance body that calls further generics
pulls in their instances too. Because each instance has concrete types, reference counting, method
resolution, and bounds all resolve statically with the existing machinery, and there is no runtime
witness or representation change. Type parameters appear in the AST as `Custom { name }` whose name
is a parameter; substitution swaps those for the concrete type. Explicit type arguments at the call
site and type parameters in nested positions (containers) are not parsed yet.

Implementation notes for what is done: a method is hoisted to a top-level function named
`Type.method` (the dot cannot appear in a user identifier, so there is no collision) with `self`
typed as the owning type, and `receiver.method(args)` resolves statically to that function with the
receiver passed as `self`. Reference-typed parameters, including `self`, are released on every
return path. Conformance is checked by matching each protocol method's name, explicit parameter
types, and return type against the type's provided method.

Open: how witnesses are represented and passed for generics.
