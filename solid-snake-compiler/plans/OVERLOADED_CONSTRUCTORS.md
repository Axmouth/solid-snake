# Overloaded constructors (Phase D)

Today a `type Point:` gets exactly one constructor, the implicit all-fields `Point(x, y)`, detected in
`flatten_expr_to_var`'s `ExprKind::Call` arm by name-matching a struct layout and checking arity
against the fields. This phase lets a type declare additional constructors (e.g. `Point()` origin,
`Point(r, theta)` polar) by reusing the existing overload table, so construction dispatches by
argument types like any overloaded call.

## Where it stands (touch points)

All paths `solid-snake-compiler/src/`.

- Overload table: `overloads: HashMap<String, Vec<OverloadEntry>>` (`intermediate_pass1.rs:1259`),
  `OverloadEntry { params, link }` (`:1274`), populated in `collect_function_decls` (`:2099`); first
  occurrence keeps the plain name as link, later ones use `mangle_overload` (`type_system.rs:199`).
  Call sites match `params == arg_types` (free function `~3236`, method `~2695`).
- Struct construction: struct-call detection + `StructNew` emit in the `ExprKind::Call` arm
  (`~3058-3104`); arity checked against `struct_layout(name).fields`.
- Method hoisting: `hoist_methods` (`~1803`) turns a type's methods into `Type.method` overloads.
- `FuncSig`/`function_table` (`~1237`) map an overload link to its id/params/ret.

## Design

Constructors are just functions named after the type, registered as overloads:

- The **implicit all-fields constructor** is registered as an overload of the type name, with
  `params` = the field types and `link` = a canonical constructor link that lowers to the current
  `StructNew` of all fields. So `Point(1, 2)` resolves through the overload table like any call.
- A **user constructor** is written in the type body as a specially named method (e.g. `def new(...)`
  or an `init`), or as a free function returning the type, and registered as another overload of the
  type name. Its body constructs and returns an instance (it can call the all-fields constructor).

Chosen surface (pick at implementation, kept consistent): user constructors are methods named `init`
in the type body, `def init(x: Int): ...` with no explicit `self` result, desugared to a function
returning the type that allocates via the all-fields path and runs the body's field assignments.
Simpler alternative to start: user constructors are ordinary free functions returning the type,
registered as overloads of the type name; no new syntax, just allow a function named like a type.

## Steps

1. Register the implicit all-fields constructor of every struct (and each generic instance) as an
   `OverloadEntry` under the type name, with `params` = field types and a `link` that the construction
   lowering recognizes as "emit `StructNew` of all fields". Do this where struct layouts are collected
   (`collect_struct_decls`, `~2042`) and instantiated (`instantiate_generic_type`, `~2257`).
2. Construction dispatch: change the `ExprKind::Call` struct-construction path (`~3058`) to resolve
   the callee against the type-name overloads (matching `arg_types`), instead of only the all-fields
   arity check. The matched overload's link says whether to emit the built-in `StructNew` or a
   `Call` to a user constructor function.
3. User constructors: allow a function/method whose name is a declared type and whose return type is
   that type to register as an overload of the type name. Validate the return type. If using an `init`
   method form, desugar it (hoist like a method, synthesize the allocate + return).
4. Ambiguity/overlap: reuse the existing exact-match overload resolution (no conversions); a user
   constructor whose params equal the all-fields signature is a conflict, reported clearly.
5. Inference: `infer_call_type`/`infer_expr_type` (`~3914`/`~3859`) already infer a struct-construction
   call's type as the type; ensure they consult the overload set so a user-constructor call also
   infers the type.
6. Tests: a type with the implicit constructor plus a user `Point()` (zero-arg) and a
   `Point(Float, Float)` polar constructor; dispatch by argument types; a reference-field constructor
   is reference counted; a conflicting overload errors; both fold modes.

## Notes

- This is a natural companion to enums (`ERROR_HANDLING.md`): variant constructors are effectively
  per-variant constructors, and both flow through the same overload-dispatch-to-`StructNew` machinery.
- Keep resolution exact-match (no implicit conversions), matching the existing overload rule.
