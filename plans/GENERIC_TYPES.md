# Generic types, generic protocols, and unified iteration

This plan covers parameterized types (`type Box[T]:`), parameterized protocols
(`protocol Iterator[T]:`), and the concrete milestone that motivates them: making `for` iterate
through a single `Iterator[T]` protocol for arrays, lists, and user types alike, instead of
special-casing built-in collections with an index loop. It also records the type-checker carve-out
that rides along, since generic types need real substitution and inference. It is meant to be read
cold.

## Motivation

Generic functions already work by monomorphization: `def id[T](x: T) -> T` is a template instantiated
per concrete argument type. Types and protocols are not yet parameterized, so:

- The prelude `Iterator` protocol hardcodes `next(self) -> Int`. Routing a typed array through it
  loses the element type, so `for x in ["a", "b"]` would type `x` as `Int`.
- Because of that, `for` over arrays and lists currently takes an index-loop desugar
  (`for_over_indexed`), a stopgap that runs alongside the protocol path (`for_over_iterator`) rather
  than through it. Two mechanisms exist where one should.
- `List[T]`, `Map[K, V]`, and a real element-typed `Iterator[T]` cannot be written in the prelude.

The fix is to let the element type flow through the protocol, which is generic protocols backed by
generic types. Once an iterator can be typed `Iterator[T]` with `next(self) -> T`, arrays and lists
conform like any other type, `for` desugars to one protocol path, and the index special-case is
deleted.

## Representation decision

The central fork is how to encode a parameterized type reference such as `Box[Int]` or `Iterator[T]`
inside `IntermediateType`.

Decision: add one variant.

```
IntermediateType::Generic { name: String, args: Vec<IntermediateType> }
```

- A bare type parameter (`T` in a template) stays `Custom { name: "T" }`, matching the existing
  generic-function convention where `substitute_type` swaps a `Custom` whose name is a bound
  parameter. This keeps generic functions unchanged.
- A parameterized reference (`Box[Int]`, `Iterator[T]`, `ArrayIter[T]`) is `Generic { name, args }`.
- Monomorphization collapses a fully concrete `Generic` to `Custom { name: mangle(name, args) }`, the
  instantiated nominal type. So after substitution, an instantiated generic type is just a nominal
  struct with a mangled name, and the rest of the pipeline (descriptors, reference counting, codegen,
  `Custom` heap handles) needs no new cases. `Generic` exists only in templates and pre-substitution
  positions.

Consequence: `substitute_type` must recurse. Today it only swaps a top-level `Custom`. It has to
descend into `Array { inner }`, `List { inner }`, `Generic { args }`, `Tuple`, and `Object` so a `T`
nested anywhere in a field or signature is substituted.

Instantiated-type mangling mirrors the function scheme (`mangle_instance`): the template name with
each concrete argument appended in order, joined by `$`, so `Box[Int]` becomes `Box$Int`. Nominal
identity is by mangled name, so two `Box[Int]` uses share one descriptor.

## Status

Unified iteration is done. `for x in seq:` desugars to one path for every iterable: acquire an
iterator, then loop on `has_next`/`next`. Arrays and lists get prelude generic iterators
(`ArrayIter[T]`, `ListIter[T]`) constructed at the loop, so iterating an array or list of any element
type (including user structs) types the loop variable correctly and dispatches its methods. The old
index-loop special-case is deleted.

Done: steps 1 (syntax and representation), 3 (generic type monomorphization, including the descriptor
id refactor), 5 (prelude iterators), and 6 (unified `for`). Deferred: step 4 (generic protocol
conformance checking) is type-checking polish, not required because method dispatch is structural by
name. Remaining: step 2 (type-checker carve-out) and step 7 (final cleanup).

## Milestone: unify iteration. Ordered steps

Each step is independently committable and keeps the tree green.

### Step 1: syntax and representation

- Add `type_params: Vec<TypeParam>` to `StructDef` and `ProtocolDef` (parsed with the existing
  `parse_type_params`, reused from `FunctionDef`).
- Parse a parameterized reference in type position: an identifier followed by `[T, ...]` becomes
  `Generic { name, args }`. Bare identifiers stay `Custom`. (`List[..]` and `Array[..]` keep their
  keyword forms.)
- Add the `IntermediateType::Generic` variant and thread it through the mechanical match sites
  (`Display`, `type_from_expr`, `try_apply_type_hint`, `try_to_processed` and the `ProcessedType`
  mirror, `BCType::from_ir_type`, the `is_rc` set, pretty-printing). A fully concrete `Generic`
  reaching codegen is a compiler error, since monomorphization should have collapsed it to `Custom`.

### Step 2: type-checker carve-out (in progress, incremental)

The mega-pass (`intermediate_pass1.rs`) started at 4976 lines. After increments 1 through 3 it is
about 4480, with the extracted concerns living in `type_system` and `layout`.

Increment 1 (done): a self-contained `type_system` module holds the per-variable type environment
(`VarTypeMap`, previously entangled with `AnalysisContext`, including a circular `set_type` that took
`&mut AnalysisContext` only to push errors, now returning `Result` so the caller owns error
reporting) and the pure type operations (`substitute_type`, `unify_type_params`, `mangle_instance`,
`mangle_overload`, `method_fn_name`), each with unit tests. The mega-pass delegates to it.

Increment 2 (done): a `ProtocolRegistry` in `type_system` owns the protocol table and the
conformance map, with `register_protocol`, `protocol_methods`, `record_conformance`, and `conforms`.
The scattered `conformances.get(..).contains(..)` checks and the seeding of the built-in `Delete`
protocol now go through it.

Increment 3 (done): a `layout` module owns `StructLayout`, the struct table, and descriptor-id
allocation for structs, arrays, and the list (`LayoutRegistry`). `descriptors()` takes a
finalizer-lookup closure so it stays self-contained while the caller supplies the protocol- and
function-registry-dependent finalizer resolution. `AnalysisContext::descriptors()` and
`struct_layout()` remain as thin delegators, so the external API is unchanged.

Increment 4 (done): `infer_expr_type`, a structural type-inference engine that computes an
expression's type from the environment, struct layouts, and function signatures without emitting IR
or mutating anything. This is the foundation of the typing pass. It immediately replaced the
throwaway-flatten hack in `resolve_expr_type` (the `for`-loop iterable probe), which used to lower an
expression into a discarded temporary and roll back its diagnostics just to learn a type.

The core rewrite, remaining phases (each incremental, tests green throughout):
- Phase 2: a pre-lowering typing walk that annotates every declared variable and expression with its
  resolved type via `infer_expr_type`, replacing the syntactic `type_from_expr` (which returns
  `Indeterminate` for variables and calls) and the lazy back-patching during `flatten_expr_to_var`.
  Start with `VarDecl` and `Assignment` declared types, which currently resolve only as a side effect
  of lowering.
- Phase 3: migrate `flatten_expr_to_var` to consume the annotated types rather than recompute them,
  one expression kind at a time, until lowering no longer performs type inference.
- Phase 4: move the scattered type-mismatch checks into the typing pass, so all type errors are
  reported before lowering and lowering can assume well-typed input.
- Then: group monomorphization (`instantiate_generic`, `instantiate_generic_type`) into the typing
  pass, and fold in generic protocol conformance checking (the deferred step 4). Both are high
  coupling to the function registry, overloads, the pending-instance worklist, and the layout and
  protocol registries.

This is the largest and highest-risk part of the plan. `infer_expr_type` mirrors the type decisions
lowering makes, so the two agree during the migration. The end state is a single source of truth in
the typing pass.

Progress and an architectural finding (increments 6 and 7):
- Increment 6: `fresh_temp_var` now sources a temp's type from `infer_expr_type` (falling back from
  the syntactic `type_from_expr` only for the cases it leaves open), so every temporary carries its
  real type up front. Together with increment 5, temps and declared variables are now typed by the
  one inference engine rather than by scattered lazy back-patching.
- Increment 7: the `if`/`elif`/`while` boolean-condition checks, duplicated at three sites, are
  consolidated into `require_boolean`.
- Finding: a literal "typing pass that runs before lowering" is blocked on a prerequisite. Type
  resolution needs the scope tree and per-variable types, and those are built incrementally by the
  lowering walk (`create_scopes_map_ast`) itself, so `infer_expr_type` only has an environment to
  read because lowering has been populating it. A separate pre-lowering pass would need its own scope
  construction, which means splitting scope-building out of IR emission first. That split is a
  distinct, larger rewrite than the type work itself.

What is delivered without that split: a single inference engine that is the source of truth for temp
and declared-variable types, replacing the scattered and lazy computation, plus consolidated checks.
What the further split would add: two literal passes (build scopes and types, then emit IR against
them), so lowering assumes fully-typed, checked input. That split is the recommended next dedicated
effort, tracked here rather than attempted piecemeal.

### Step 2 (original framing): type-checker carve-out (done last)

Extract a dedicated typing pass from `intermediate_pass1.rs`. Generic-type resolution, substitution,
and element-type inference live here rather than in the lenient side channel that lowering resolves
as a side effect. Scope this as a real seam with a typed surface, not a rename. It may be decomposed
further once its shape is clear. This is the front-end debt paydown that generic types justify.

Ordering: the generics functionality (steps 3 through 6) is built inside the existing mega-pass
first, since generic functions already live there and extending the instance machinery to types is a
natural fit. The carve-out then runs last, as the consolidation, with the full generics test suite as
a regression net and a clear target shape to extract. So the working order is 1, 3, 4, 5, 6, then 2,
then 7.

### Step 3: generic type monomorphization

- Add `GenericTypeTemplate { type_params, fields, methods, conformances }`, collected like
  `GenericTemplate` is for functions.
- Generalize `substitute_type` to recurse (see representation decision).
- Instantiate on first concrete use: substitute field and method-signature types, register a
  descriptor for the mangled instance, hoist its methods as `Type$Args.method`, and queue lowering
  through the existing `pending_instances` worklist. Check each type parameter against its bounds via
  `conformances`, reusing the function-side bound check.

### Step 4: generic protocols

- Parse and store protocol type parameters. A `protocol Iterator[T]` records method signatures that
  mention `T`.
- Conformance substitutes the protocol's type parameters against the conforming type's binding, then
  matches method names, parameter types, and return type as today. A type conforms to `Iterator[Int]`
  by providing `next(self) -> Int`.
- `Range` in the prelude conforms to `Iterator[Int]`.

### Step 5: built-in collection conformance and prelude iterators

- Add prelude iterator types `ArrayIter[T]` and `ListIter[T]` holding the collection and a cursor,
  conforming to `Iterator[T]`, with `has_next`/`next` backed by the `len` and index builtins.
- Give arrays and lists an `iter()` that constructs the matching iterator. Arrays and lists are raw
  heap rather than user structs with method tables, so `.iter()` on a collection type is recognized
  by the compiler and lowered to constructing the prelude iterator with the collection's element type
  as the type argument.

### Step 6: unify the `for` desugar

- Desugar `for x in seq:` to the single protocol path `let it = seq.iter(); while it.has_next(): let
  x = it.next(). Body` for every iterable, including arrays and lists.
- Delete `for_over_indexed` and the array/list branch in the `for` lowering. Keep or retire the
  `resolve_expr_type` probe depending on whether the unified path still needs the iterable's type up
  front.

### Step 7: cleanup, tests, examples, docs

- Element-typed iteration tests (arrays and lists of strings and objects iterate with the right
  element type), generic struct tests, generic protocol conformance tests including a bound violation
  diagnostic.
- Update `examples/` and fold the array/list `for` stopgap note in
  `ROADMAP_GENERICS_STDLIB.md` and `HANDOFF.md` to done.

## Follow-ons unlocked but out of scope here

- Empty `list[T]()` constructor (element type from the annotation).
- Generic collections in the prelude (`List[T]` methods, `Map[K, V]`).
- A full specificity lattice for overlapping generic bounds (the current rule is concrete-then-generic).
