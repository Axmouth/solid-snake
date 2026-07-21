# Generic protocols (Phase C)

**Status: BUILT.** Protocols declare type parameters (`protocol Iterator[T]`), conformance
references carry arguments (`type Range(Iterator[Int])`, `type ArrayIter[T](Iterator[T])`), and
`verify_conformance` checks a type's methods against the protocol signatures with the arguments
substituted in. Concrete types are checked in `check_conformances`. Generic conformers are checked
per instance at instantiation, after the instance's methods are registered, with the template's
bindings substituted into the reference. Conformance is recorded under the bare protocol name (what
`T: Bound` checks consult) plus the mangled instance (`Iterator$Int`). A reference with the wrong
argument count and a substituted-signature mismatch are both clear errors naming the expected
method. The prelude `Iterator` is parameterized and `Range`/`ArrayIter[T]`/`ListIter[T]` conform.
One planned step turned out unnecessary: the `for` desugar already types the loop variable through
static overload resolution of the concrete iterator's `next`, so no desugar change was needed, and
`for` over a `List[String]` binding `String` elements is covered by test.

The original plan follows.

Protocols are monomorphic today: `protocol Iterator: def next(self) -> Int` hardcodes the element type
to `Int` (see `prelude.ss` and its `Iterator.next -> Int` comment), and conformance is checked by
exact name + parameter types + return type in `check_conformances`. This blocks a protocol whose
signature depends on a type parameter, e.g. `Iterator[T]` yielding `T`, or a `Container[T]` protocol.
This phase makes protocols parameterizable and checks conformance against the substituted signatures,
so iteration and future collection protocols type their element correctly instead of assuming `Int`.

## Where it stands (touch points)

All paths `solid-snake-compiler/src/`.

- `ProtocolRegistry` (`type_system.rs:133`): `protocol_table: HashMap<String, Vec<ProtocolMethod>>`,
  `conformances: HashMap<String, HashSet<String>>`. `register_protocol` (`:162`),
  `protocol_methods` (`:172`), `record_conformance` (`:177`), `conforms` (`:183`). `ProtocolMethod`
  has `name, params, ret, span`. Seeded with `Delete` (`:143`).
- `collect_protocol_decls` registers protocol method sigs. `check_conformances`
  (`intermediate_pass1.rs:1910`) matches a type's `Type.method` overloads against a protocol's method
  sigs (exact name + params + ret).
- Protocol references appear in `type`/`extend`/`enum` headers as `conformances: Vec<String>` (parsed
  by `parse_conformance_list`, `statement.rs:452`), currently bare names with no type args.
- Monomorphization tools reused here: `substitute_type` (`type_system.rs:230`), `unify_type_params`
  (`:268`), `mangle_instance` (`:210`). Generic types already carry `type_params`.
- Prelude iterators `ArrayIter[T]`/`ListIter[T]` and `Range` conform to `Iterator` and rely on the
  `for` desugar (`intermediate_pass1.rs:~4471`) calling `iter`/`has_next`/`next`.

## Design

A protocol may declare type parameters and use them in its method signatures:

```
protocol Iterator[T]:
    def has_next(self) -> Bool
    def next(self) -> T
```

A conformance reference supplies the arguments: `type Range(Iterator[Int]):`,
`type ArrayIter[T](Iterator[T]):`. Conformance is checked against the protocol's signatures with the
reference's type arguments substituted in. So `ArrayIter[T]` conforming to `Iterator[T]` requires
`ArrayIter$Int.next -> Int` when instantiated at `Int`, matching the substituted `next(self) -> T`.

Bounds (`type_params` with `bounds`, already parsed) use the same machinery: `T: Display` means every
concrete `T` must `conforms` to `Display`.

## Steps

1. Parser: extend `parse_conformance_list` (`statement.rs:452`) to parse optional type arguments on a
   protocol reference, `Iterator[Int]` / `Iterator[T]`, producing `(protocol_name, Vec<TypeRef>)`
   instead of a bare `String`. Update `StructDef`/`ExtendDef`/`EnumDef` `conformances` to carry the
   args. Protocol declarations gain `type_params` (reuse `parse_type_params`).
2. Registry: `ProtocolRegistry` stores each protocol's `type_params` alongside its methods. Add
   `protocol_methods_substituted(name, args) -> Vec<ProtocolMethod>` that `substitute_type`s the
   params into each method's `params`/`ret`.
3. Conformance check (`check_conformances`): for a `type T(Proto[Args])`, look up
   `protocol_methods_substituted(Proto, Args)` and match each against `T.method` overloads (existing
   logic, now against substituted sigs). Record conformance to `Proto` (and, if useful for lookups,
   to the mangled `Proto[Args]`). Report a clear error naming the missing/mismatched method with the
   expected substituted signature.
4. Generic conformers: when `instantiate_generic_type` (`~2257`) creates `ArrayIter$Int`, substitute
   the conformance args too (`Iterator[T]` -> `Iterator[Int]`) and check conformance for the instance.
5. Bounds: where a generic parameter has bounds (`T: Display`), check each concrete argument
   `conforms` to the bound at instantiation (partly done for function/type generics. Extend to protocol
   bounds).
6. Iterator generalization: change the prelude `Iterator` to `Iterator[T]` with `next(self) -> T`, and
   `ArrayIter[T]`/`ListIter[T]`/`Range` to conform accordingly. Update the `for` desugar so the loop
   variable's type is the iterator's `T` (from the conformance args) rather than assumed `Int`. This
   is the visible payoff: `for x in list_of_strings` types `x` as `String`.
7. Tests: a user `protocol Container[T]` with a conforming generic type. The `Iterator[T]` change so a
   `for` over a `List[String]` binds a `String` loop variable and dispatches its methods. A
   conformance error when a substituted signature does not match. Both fold modes.

## Notes

- This composes with the deferred pre-lowering typing pass (`GENERIC_TYPES.md`): protocol conformance
  is a type-level check and belongs in that pass once it exists, but can live in `check_conformances`
  now.
- Dynamic dispatch (vtables) is separate and still deferred. This phase keeps static dispatch.
