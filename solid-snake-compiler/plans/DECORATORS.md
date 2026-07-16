# Compiler decorators and intrinsic bindings

**Status: BUILT.** Metadata decorators are implemented as designed below: `@intrinsic.builtin` with
the `...` stub body, symbol resolution through `Builtin::from_symbol`, prelude declarations for every
fixed-signature builtin, and `from_name` shrunk to the compiler-dispatched intrinsics (`print`,
`len`, `push`, `pop`, `set`). The declared signature is validated against the intrinsic at
declaration collection, so drift is a compile error. These are metadata decorators only: they carry
information to the compiler and have no runtime behavior. Full Python-style runtime decorators
(`f = decorator(f)`) would need first-class function values and are a separate future feature that
can reuse this surface syntax. The reserved `@intrinsic.*` namespace will not conflict with it.

A decorator syntax that hands metadata to the compiler rather than doing anything at runtime. The first
and driving use is binding a prelude function to a native builtin, replacing the hardcoded
`Builtin::from_name` table with a self-describing prelude. This doc records the settled design so it can
be built without re-deriving it, and is meant to be read cold.

## Why

Today a builtin is four parallel Rust tables in `intermediate_pass1.rs`: `from_name`, `name`, `arity`,
and `ret_type`. Three of those restate what the prelude signature already says. `def __parse_int(s:
String) -> Int` already carries the name, argument count, argument types, and return type. The only fact
the compiler cannot read off the parsed declaration is which native implementation the function binds to.
So the decorator payload is tiny, and the win is concrete: the four tables collapse to one map from an
ABI symbol to a `BuiltinFn` opcode, and the prelude becomes the single source of truth for a builtin's
signature.

## Two families of decorator

Decorators split into two groups with opposite risk profiles, and the syntax reflects the split.

1. **Intrinsic and ABI bindings.** Prelude and backend authors only. Load-bearing and unsafe in the deep
   sense: bind to the wrong native op and memory safety breaks. These assert that an implementation
   exists out of band. They live under a reserved namespace, `@intrinsic.*`, so the compiler owns that
   whole prefix and a reader sees at a glance that the line is load-bearing. Members so far: `builtin`.
   Later: `extern` and similar foreign or layout bindings.

2. **Hints and pragmas.** User writable, advisory or declarative, safe to get wrong. Flat `@name`, no
   namespace, Python shaped. Not built yet. Expected members: `@inline`, `@test`, later `@deprecated`.
   Library level decorators such as an http framework's `@route("/path")` are ordinary user decorators in
   this family, never intrinsics.

The reserved prefix is a prefix, not a suffix, and the chosen word is `intrinsic` because an intrinsic is
exactly a function the compiler binds specially instead of compiling a body. A dotted name in decorator
position is unambiguous, since there is no expression to confuse it with, the same way Rust reads
`#[a::b]` and Python reads `@app.route`.

## The binding: symbol, not number

An intrinsic binds to a symbol, not a numeric opcode id.

A number is a VM opcode detail leaking into source, and it drifts silently the moment the `BuiltinFn`
enum is renumbered. Numbers earn their place in real ABIs (syscall numbers) only because of binary
stability across a boundary we do not have. We resolve the binding at compile time with both sides in
view, so a readable symbol costs nothing.

The AOT goal settles it. Under a C transpile there is no `BuiltinFn` enum, so a number would mean nothing
to that backend. A symbol is portable: `parse_int` maps to `BuiltinFn::ParseInt` in the interpreter and
to a C function such as `ss_parse_int` in a transpile. The symbol is the ABI. The opcode number stays a
VM-private implementation detail that the compiler owns the mapping for. This is the bridge to
multi-target builtins noted in `plans/ASSESSMENTS.md`: decorators declare the ABI at the language level,
and each target implements the declared symbols.

The symbol defaults to the function's own name, with an optional string override for when the prelude
name and the ABI symbol should differ.

```
@intrinsic.builtin                    # symbol = the function's own name
def __parse_int(s: String) -> Int:
    ...

@intrinsic.builtin("parse_int")       # explicit override when they should differ
def __parse_int(s: String) -> Int:
    ...
```

## The stub body

A function signature with nothing under it is not allowed, so that every `def` still opens a block and no
declaration reads as unfinished. An intrinsic therefore needs a body line that means the implementation
lives out of band, and that line is `...`.

`...` is chosen over `pass` because Python already uses `...` in stub files and Protocol bodies to mean
implemented elsewhere and elided here, which is precisely this case. `pass` means does nothing, which is
wrong for a builtin that does plenty just not here. `...` also composes with any return type without
forcing a fake `return 0` that only exists to typecheck, which matters for `Void` or generic intrinsics
where no honest dummy value exists.

The stub and the binding are two halves of one statement and require each other:

- A `...` body requires a binding decorator. A stubbed function with no decorator is an error, because
  nothing says where the implementation comes from.
- An `@intrinsic.builtin` requires a `...` body. A real body under it is a contradiction and is an error.

Bodyless without a decorator stays an error, and truly empty declarations (no line at all) stay
unsupported by the grammar.

## Not the same as a substitutable fallback

A function with a real body that a backend may replace with a faster native form is a different thing and
must not blur into the intrinsic mechanism. That is an optimization hint on a normally-bodied function, a
member of the hint family (`@inline` shaped), meaning here is the portable truth, substitute if you can.
An intrinsic is the opposite, meaning there is no portable body and every backend must supply one.

- `@intrinsic.builtin` + `...` is the irreducible floor, no fallback exists. This is the current design.
- A hint decorator + a real body is a substitutable fast path. Deferred, and kept separate.

Almost every builtin is the first kind: syscalls, heap, and string primitives with nothing beneath them
to fall back to. The stub floor stays boring and small. If we ever reach for an `@intrinsic.builtin` on
something as high level as http, that is the signal that the thin-primitives principle has been
abandoned, not a feature. http, route, and the request parser stay ordinary Solid Snake code over `net`
over the tcp primitives.

## End to end shape

```
@intrinsic.builtin("parse_int")   # symbol optional, defaults to the function name
def __parse_int(s: String) -> Int:
    ...                            # required stub body, pairs with the binding
```

## Build sketch

Front end (`solid-snake-compiler/src/parser`):
- Lex `...` as a stub-body token.
- Lex a decorator line: `@`, a dotted name, an optional `( args )` with positional-then-`key = value`
  arguments in the Python style, so future intrinsics such as `@intrinsic.extern("write", abi = "c")`
  parse without a grammar change.
- Allow a `def` to carry one or more decorator lines above it, and allow a decorated `def` whose sole body
  statement is `...`.
- Reject an undecorated `...` body and reject a decorated `def` with a real body.

Declaration collection (`intermediate_pass1.rs`, where `from_name` is consulted at `~4630` and `~5089`):
- Read `@intrinsic.builtin` during the declaration pass. Resolve its symbol (override or the function name) to
  a `BuiltinFn` through one symbol-to-opcode map, replacing `from_name` and its `name` / `arity` /
  `ret_type` companions. Arity and return type come from the parsed signature.
- Treat an unknown decorator as an error for now. No user macro or attribute system is built here. The
  narrow reserved-plus-flat split is the whole scope.

## Sequencing

Do this before the file and TCP builtins (`plans/FILE_IO.md`, `plans/TCP_NETWORKING.md`) so those bind
through the clean mechanism instead of growing `from_name` and migrating later.

## Open thread

Whether `@intrinsic.builtin` should also hide the bound name from user code, so the `__` prefix
convention (`__parse_int`, `__status`) stops being spelled by hand and becomes a property the decorator
confers. Decide when the first non-prelude author would otherwise call an intrinsic directly.
