# Error handling: enums, match, Result/Option

The model is errors-as-values: fallible operations return `Result[T, E]` or `Option[T]`, the caller
handles them, and a program recovers instead of trapping (the web-server target must answer a bad
request with a response, not abort). This is built on a general tagged-union `enum` with pattern
`match`, so it also fills the type-system gap rather than being a one-off. Exceptions (unwinding) were
rejected as less reliable and a heavier runtime feature.

## Decisions

- `Result` and `Option` are ordinary generic `enum` types defined in the prelude, not compiler
  built-ins. The only compiler-special interaction is the `?` operator.
- The error type is a small structured `Error` enum in the prelude (matchable variants like
  `NotFound`, `PermissionDenied`, `Invalid(String)`), not bare strings.
- `match` is an expression: it produces a value (`let x = match e: ...`) as well as running as a
  statement. All arms unify to one type in value position.
- Errors split two ways. Unrecoverable bugs (index out of range, null deref) keep trapping as today.
  Recoverable, expected failures (missing file, parse error, closed socket) return a `Result`.

## Representation: a variant is a struct, its descriptor id is the tag

An enum value is a heap object laid out exactly like a struct: `[descriptor id][refcount][payload]`.
Each variant is registered as its own struct-like layout with its own descriptor id, and that
descriptor id doubles as the tag. `Ok(5)` allocates an `Ok$Int$String` object; `Err(e)` allocates an
`Err$Int$String` object. A variable of the enum type holds a pointer to whichever variant object.

Consequences:
- Reference counting needs no VM change. `release_cascade` already reads the descriptor id at offset
  0 and traces that layout's reference fields, so `Ok(string)` frees its string and `Err(code)` does
  not, automatically, through the existing struct path.
- `match` reads the descriptor id at offset 0 (a plain field load) and compares it against the
  variant descriptor ids the compiler knows for the scrutinee's enum type. No separate tag slot, no
  new `Descriptor` field, no tag-aware tracing.
- Monomorphization reuses the generic-type path: `Result[Int, String]` instantiates
  `Ok$Int$String` and `Err$Int$String` variant layouts, each via `alloc_descriptor_id`.

The enum type itself (`Result$Int$String`) is a compile-time record listing its variant descriptor
ids and names; it is never a descriptor of its own. Values are statically typed as the enum but point
to a variant object at runtime.

There is dormant scaffolding to connect, not invent: `IntermediateType::Enum`,
`IntermediateEnumVariant` (Tuple/Struct/Unit), `ProcessedType::Enum`, `try_to_processed` for enums,
and `parse_enum_body` (parses `A | B(Int) | C{x: Int}`) already exist, wired to `todo!()`s.

## Syntax

Declaration (indentation block, one variant per line; payloads are tuple-style or unit):

```
enum Option[T]:
    Some(T)
    None

enum Result[T, E]:
    Ok(T)
    Err(E)

enum Error:
    NotFound
    PermissionDenied
    Invalid(String)
```

Enums may carry methods in the body like structs (hoisted to `Enum.method`), so `is_ok`,
`unwrap_or`, etc. are ordinary methods.

Construction: a variant name applied to its payload, `Ok(5)`, `None`, `Invalid("bad path")`. A
constructor may leave some type params unbound (`Ok(5)` fixes `T` but not `E`), completed by a
call-site hint or a `let x: Result[Int, Error] = ...` annotation.

Pattern match (Python-style `match`/`case`), as a statement or an expression:

```
match parse(line):
    case Ok(v):
        print(v)
    case Err(e):
        print("bad input")

let n = match find(key):
    case Some(v): v
    case None: 0
```

Exhaustiveness is checked: every variant of the scrutinee's enum must be covered (a wildcard arm may
come later).

The `?` operator (the one sugar): `let x = f()?` where `f` returns `Result[T, E]` and the enclosing
function returns `Result[_, E]` (or the `Option` analog). It desugars to: evaluate `f()` into a temp,
read its tag, and on `Err(e)` `return Err(e)` (on `None`, `return None`), otherwise bind `x` to the
payload.

## Fallible-builtin convention

Recoverable builtins do not trap. The low-level ABI is a flag plus a value: the builtin returns its
value and a success flag (a dedicated register or status), and a thin prelude wrapper packages that
into a `Result`. So the low-level flag stays hidden and the language surface is always `Result`:

```
def read_file(path: String) -> Result[String, Error]:
    # __read_file (builtin) yields (flag, contents); the wrapper builds Ok/Err
```

Unrecoverable builtin errors keep using the existing trap path.

## Codebase map (touch points)

All paths are `solid-snake-compiler/src/` unless noted. Line numbers are approximate anchors from the
map made at planning time; confirm by symbol name, since edits will shift them.

- Pipeline driver: `analyze_ast_with_opts` (`intermediate_pass1.rs:~1998`). Order: `prelude_ast()`
  prepend → `hoist_methods` (`~1803`) → `collect_struct_decls` (`~2042`) → `layout.seed_dynamic_ids`
  (`layout.rs:~98`) → `collect_protocol_decls` → `collect_function_decls` (`~2099`) →
  `check_conformances` → `create_scopes_map_ast` (main lowering, `~2020` calls; body handlers
  throughout) → drain `pending_instances` worklist (`~2024`) → `resolve_types` (`~2035`).
- Lenient vs typed IR: everything lowers as `IrStmt<IntermediateType>` then converts to
  `IrStmt<ProcessedType>` via `try_to_typed_ir_stmt` (`~508`). Codegen consumes only the typed form.
- Lexer: `logos_token.rs` (add `#[token("enum")]`, `#[token("match")]`, `#[token("case")]`),
  `token.rs` (`Token` variants + `err_display`). Note a capitalized `Token::Enum` already lexes the
  word `"Enum"` as a type token; add distinct lowercase declaration/keyword tokens.
- Parser: `parse_statement` (`parser/statement.rs:~41`), `parse_typedef_stmt` (`~353`),
  `parse_type_body` (`~405`), `parse_type_params` (`~681`), `parse_conformance_list` (`~452`),
  `parse_fn_def`, `parse_params` (`~712`). Enum-body variant parser already exists:
  `typing.rs:~236 parse_enum_body` (parses `A | B(Int) | C{x: Int}`), and the unimplemented dispatch
  `typing.rs:~224 Token::Enum => todo!()`.
- AST: `ASTNode::StructDef` (`ast.rs:~556`), `StructField` (`~599`), `TypeParam` (`~625`), `ExprKind`
  (`~383`), `IntermediateEnumVariant` Tuple/Struct/Unit (`~879`), `ProcessedEnumVariant` (`~989`),
  `IntermediateType::Enum { variants }` (`~940`), `ProcessedType::Enum` (`~1019`),
  `IntermediateType::try_to_processed` enum arm (`~1096`).
- Layout: `StructLayout` (`layout.rs:~15`), `StructFieldLayout` (`~33`), `LayoutRegistry` (`~66`),
  `OBJECT_HEADER_SIZE=16` (`intermediate_pass1.rs:~24`), `alloc_descriptor_id` (`~103`),
  `seed_dynamic_ids` (`layout.rs:~98`), `descriptors(finalizer_for)` (`~149`), `is_reference` (`~50`).
- Construction/access lowering: struct-call detection + `StructNew` emit in `flatten_expr_to_var`
  `ExprKind::Call` arm (`~3058`), generic-type call arm (`~3116`), `FieldAccess`→`FieldGet`
  (`~3332`), field assign→`FieldSet` (`~4150`). IR ops `StructNew/FieldGet/FieldSet` (`~395`).
- Monomorphization: `substitute_type` (`type_system.rs:~230`), `unify_type_params` (`~268`),
  `mangle_instance` (`~210`), `GenericTypeTemplate` (`intermediate_pass1.rs:~1293`),
  `instantiate_generic_type` (`~2257`), `PendingInstance` (`~1303`), `instantiated`/`pending_instances`
  registries (`~1261`).
- Control flow IR: `Jump`/`JumpIf`/`JumpIfNot`/`Label` (`~368`), `LabelAllocator` (`~32`),
  constructors `IrInstruction::jump/jump_if/jump_if_not/label` (`~108`). `if/elif/else` lowering:
  `create_scopes_map_ast` `ASTNode::IfStmt` arm (`~4363`) + `lower_conditional_branch` (`~4762`).
  `while` (`~4535`), `for`→iterator desugar (`~4471`).
- Inference: `infer_expr_type` (`~3859`), `infer_call_type` (`~3914`), `infer_type_bindings` (`~4008`),
  `resolve_expr_type` (`~3851`).
- Methods/overloads: `hoist_methods` (`~1803`), `hoist_one_method` (`~1829`), overload table
  `overloads` (`~1259`), `OverloadEntry` (`~1274`), method-call dispatch (`~2644`), `method_fn_name`
  (`type_system.rs:~193`).
- Codegen: `StructNew` (`bytecode_gen.rs:~917`), `FieldGet` (`~1065`), `FieldSet` (`~1086`),
  `ProcessedType::Enum => todo!()` (`~58`), `is_rc`, `emit_retain`/`emit_release`.
- Runtime (`solid-snake-vm/src`): `Descriptor` (`executor/interpreted/implimentation.rs:~324`),
  `release_cascade` (`executor/interpreted/opcode_impl/memory.rs:~166`), `DESCRIPTOR_OFFSET=0`,
  `REFCOUNT_OFFSET=8`. No VM change is expected for enums (variant-as-struct reuses the struct path).

## Phase 1: `enum` declaration and layout — DONE

Goal: `enum Name[params]:` with tuple/unit variants parses, and each variant registers as a
struct-like layout with its own descriptor id. No construction or match yet. Non-generic first.

Landed: lowercase `enum` (plus `match`/`case`) keywords; `ASTNode::EnumDef` + `EnumVariant`;
`parse_enum_def`/`parse_enum_body`; `collect_enum_decls` registering each variant as a
`StructLayout` keyed `Enum.Variant` (positional fields `_0`, `_1`) with a dense descriptor id, plus an
`EnumLayout` (`layout.rs`) and a bare-variant-name index; generic enums stored as `EnumTemplate`.
Reference payloads get traced descriptors for free via the struct path. Test
`enum_declaration_registers_variant_layouts`. Enum-body methods are parsed but not yet hoisted (Phase
4).

1. Lexer: add lowercase `enum` keyword token (a declaration keyword distinct from the existing
   capitalized type `Token::Enum`) in `logos_token.rs` and `token.rs` (`err_display`).
2. AST: add `ASTNode::EnumDef { name: String, type_params: Vec<TypeParam>, variants: Vec<EnumVariant>,
   conformances: Vec<String>, methods: Vec<ASTNodeContainer> }`. Add `EnumVariant { name: String,
   payload: Vec<TypeRef>, span }` (tuple payload; unit = empty). Mirror `StructDef` (`ast.rs:~556`).
3. Parser: `parse_enum_def` in `parser/statement.rs` mirroring `parse_typedef_stmt` (`~353`): name,
   `parse_type_params`, optional `parse_conformance_list`, then a variant block. One variant per
   indented line: `Name` (unit) or `Name(T, U)` (tuple). Reuse the payload-type parsing from
   `typing.rs parse_enum_body` (`~236`) or `parse_type`. An `def` line in the body is a method
   (reuse `parse_fn_def`). Dispatch from `parse_statement` on the new keyword.
4. Registration (`collect_enum_decls`, new, called next to `collect_struct_decls` in
   `analyze_ast_with_opts`): for a non-generic enum, for each variant allocate a struct-like layout
   named `Name.Variant` (or `Name::Variant`) with fields = payload positions at offsets
   `OBJECT_HEADER_SIZE + i*8`, and a descriptor id (dense id like structs, before
   `seed_dynamic_ids`). Record an `EnumLayout { name, type_params, variants: Vec<(name, variant_layout
   id, payload types)> }` in a new `enum_table` on `LayoutRegistry`, and make `struct_layout(name)`
   also resolve variant layouts so field access and `StructNew` reuse the struct path.
5. Type: an enum type name resolves to `IntermediateType::Custom{ name }` (the enum). Populate
   `IntermediateType::Enum { variants }` for the enum where the type system needs the variant set
   (exhaustiveness, inference). Wire the `try_to_processed` enum arm (already present) and remove the
   `bytecode_gen.rs:~58 ProcessedType::Enum => todo!()` (an enum-typed value is represented by a
   variant struct pointer at runtime, so the enum type itself never needs a size at codegen; make the
   arm return the pointer/handle representation like `Custom`).
6. Tests: an `enum` declaration parses (AST snapshot / no error); a program declaring an enum but not
   using it compiles clean. No runtime behavior yet.

## Phase 2: variant construction — DONE

Goal: `Ok(5)`, `None`, `Invalid("x")` build variant objects.

Landed: non-generic tuple variants (`Circle(1.5)`) and unit variants (`Red`) lower to `StructNew` of
the variant, typed as the enum; generic variants (`Ok(5)`, `None`) instantiate the concrete enum
(`instantiate_generic_enum`) and build it, completing type parameters the payload does not fix from a
`let x: Result[Int, Error] = ...` annotation (`enum_bindings_from_args_and_hint`). A general fix along
the way: `resolve_declared_type` collapses a generic annotation (`Box[Int]`, `Result[Int, E]`) to its
monomorphized `Custom` so annotations match their initializer and drive construction (this also fixed
generic *struct* annotations, which never worked). Reference payloads are reference counted through
the struct path. Tests `variant_construction_reference_counts`, `generic_variant_instantiates_enum`,
`generic_type_annotation_resolves_to_instance`. Values cannot be inspected until `match` (Phase 3).

1. In `flatten_expr_to_var` `ExprKind::Call`, add variant-constructor detection alongside struct
   detection (`~3058`): if the callee name is a known variant of some enum, resolve its variant
   layout, arity/type-check the payload against the variant's field types, and emit `IRStmt::StructNew
   { dest, descriptor: variant_layout.id, size, offsets, args }`. A unit variant (`None`) is a
   zero-payload `StructNew`. Set the target's type to the enum `Custom{ EnumName }` (not the variant).
2. Type-param completion: a variant constructor may bind only some params (`Ok(5)` binds `T`, not
   `E`). Use `unify_type_params` (`type_system.rs:~268`) over the payload to bind what it can, then
   complete the rest from the call-site type hint (the `Option<&IntermediateType>` already threaded
   into `flatten_expr_to_var`) or a `let x: Result[Int, Error] = ...` annotation. If params remain
   unbound and there is no hint, error with a clear "cannot infer type arguments for `Ok`; annotate
   the binding" message. On full binding, instantiate the enum (Phase 1's generic path) so the
   concrete variant layouts exist, then emit against the concrete variant descriptor id.
3. Generic enums: add an enum analog of `instantiate_generic_type` (`~2257`) that, given
   `Result[Int, Error]`, `substitute_type`s each variant's payload, registers concrete variant
   layouts + descriptor ids via `alloc_descriptor_id`, hoists the enum's methods per instance, and
   queues any nested `PendingInstance`s. Register an `EnumTemplate` beside `GenericTypeTemplate`.
4. `infer_expr_type`/`infer_call_type` (`~3859`): a variant constructor call infers the enum type
   (using the same hint completion) so `let`/argument inference works without lowering.
5. Tests: construct each variant; a reference payload (`Ok("hi")`) is reference counted (build in a
   loop, heap stays flat); both fold modes.

## Phase 3: `match` (expression and statement) — DONE

Goal: `match e: case Ok(v): ...; case Err(e): ...` dispatches on the variant and binds the payload,
both as a statement and as a value.

Landed: `match`/`case` parse to `ExprKind::Match` (a statement match is an expression statement).
`lower_match` reads the scrutinee's descriptor id (the tag) at offset 0, compares it to each variant's
descriptor id, jumps to the matching arm, binds payload slots via `FieldGet`, and runs the arm. An
inline-expression arm (`case Ok(v): v`) writes its value into the match target (value position); a
block arm runs for effect. Exhaustiveness is checked (every variant covered once; unknown variant,
wrong binding arity, and duplicate arms error clearly). Each binding is released at the arm's end,
balancing the FieldGet retain; an escaping binding is safe because the arm value gets its own reference
when assigned into the target. Tests: `statement_match_dispatches_and_binds`,
`expression_match_yields_a_value`, `match_binds_reference_payload_without_leaking`,
`match_in_loop_does_not_leak`. Deferred: block arms in value position (use an inline expression there),
a wildcard `case _`, and nested/literal patterns.

1. Lexer/AST/parser: add `match`/`case` keywords. `ASTNode::MatchStmt { scrutinee: Expr, arms:
   Vec<MatchArm> }` and an `ExprKind::Match { scrutinee, arms }` for value position. `MatchArm {
   pattern: Pattern, body: Block, span }`, `Pattern { variant: String, bindings: Vec<String> }`
   (tuple bindings; unit = empty). Parse `match EXPR:` then an indented block of `case Variant(a, b):`
   blocks.
2. Statement lowering (`create_scopes_map_ast`, mirror the `IfStmt` arm `~4363`): flatten the
   scrutinee to a var `s`; emit `FieldGet { dest: tag, base: s, offset: DESCRIPTOR_OFFSET(0) }` to
   read the variant descriptor id; for each arm, emit `tag == variant_k_descriptor_id` (an
   `IrExpr::Binary`), `JumpIf arm_k_label`; a final `Jump` to a trap/unreachable if not exhaustive
   (should not happen after the check); each arm label binds payloads via `FieldGet { base: s, offset:
   OBJECT_HEADER_SIZE + i*8 }` into the pattern's binding vars (retain reference bindings), lowers the
   body, then `Jump exit`; `exit` label after. Reuse `LabelAllocator` and `lower_conditional_branch`
   patterns.
3. Exhaustiveness: from the scrutinee's enum type, require every variant covered; error listing the
   missing variants otherwise. (Wildcard `case _:` is a later extension.)
4. Expression form: `ExprKind::Match` in `flatten_expr_to_var` lowers like the statement but each arm
   writes its value into a shared result temp `r`, and the match expression yields `r`. All arm value
   types must unify (compute the common type via `infer_expr_type` over each arm's value); this is the
   result temp's type. `let x = match ...` and `match` nested in a larger expression both fall out of
   flattening to `r`.
5. `infer_expr_type` `Match` arm: the match's type is the unified arm type.
6. RC of the scrutinee: the matched value is dropped once at the end of the match (all arms share the
   drop), consistent with existing scope-drop handling; ensure a payload binding that escapes (is
   returned/stored) is retained.
7. Tests: statement and expression match over `Option`/`Result`; payload binding; a reference payload
   matched and used; exhaustiveness error on a missing arm; both fold modes.

## Phase 4: prelude `Option`, `Result`, `Error` — DONE

Landed: `prelude.ss` defines `enum Option[T]` (Some/None), `enum Result[T, E]` (Ok/Err), and a
non-generic `enum Error` (NotFound/PermissionDenied/Invalid(String)), with methods `is_some`/`is_none`/
`unwrap_or` on Option and `is_ok`/`is_err`/`unwrap_or` on Result (each over `match self`). Generic-enum
methods are hoisted per instance (already built in `instantiate_generic_enum`). A function-id
collision fixed here: a function returning a generic enum with a method got the method's id, because
the id was assigned before the return type was resolved (which registers the method) — the return type
is now resolved first. Tests `prelude_option_result_methods`,
`enum_method_does_not_collide_with_returning_function`. Deferred: `unwrap`/`expect` (need a
trap-with-message), `map`/`and_then` (need generic method return-type inference), non-generic enum
methods (Error has none yet; `hoist_methods` has no `EnumDef` arm).

Original notes follow.

1. In `prelude.ss` (already supports generic types): declare `enum Option[T]: Some(T); None`,
   `enum Result[T, E]: Ok(T); Err(E)`, and `enum Error: NotFound; PermissionDenied; Invalid(String)`.
2. Methods (hoisted like struct/generic-type methods; ensure Phase 1 hoists enum methods and Phase 2's
   enum-instance path hoists per instance): `is_ok`/`is_err`/`is_some`/`is_none` (bool via match),
   `unwrap_or(self, default: T) -> T`, and `map`-style helpers as generics grow. Keep them
   single-return where the early-return bug workaround still matters (now fixed, so early returns are
   fine).
3. Tests: `unwrap_or` on both variants; `is_ok`; both fold modes.

## Phase 5: `?` operator — DONE

Goal: `let x = f()?` propagates errors.

Landed: a postfix `?` token, `ExprKind::Try`, and `lower_try`. `e?` reads the scrutinee's tag; on
Ok/Some it yields the payload (the `?` expression's value); on Err/None it rebuilds the error with the
*enclosing* function's descriptor and returns it early. Reference counting is explicit (not a `match`
desugar, whose post-arm drops a `return` would skip): the error path releases the scrutinee and the
extracted payload before returning, and the success path releases the scrutinee after taking the
payload. `?` requires a Result/Option and a compatible enclosing return type, both checked with clear
errors. `return_param_drops` was factored out so the early return also drops the function's reference
parameters. Tests `try_operator_propagates_result`, `try_operator_propagates_option`,
`try_operator_does_not_leak_on_error_path`.

## Arc complete

Enums, `match`, `Result`/`Option`/`Error`, and `?` are all in. Errors are values, handled ergonomically
or propagated with `?`, and a program recovers instead of trapping. This unblocks the fallible file
I/O and networking builtins (`plans/FILE_IO.md`, `plans/TCP_NETWORKING.md`); Phase 6 (the fallible
builtin convention) is the bridge to those.

1. Lexer/parser: postfix `?` on an expression → `ExprKind::Try { inner }`.
2. Lowering (`flatten_expr_to_var`): flatten `inner` to a temp `t`; require the enclosing function's
   return type is `Result[_, E]` (for a `Result` `t`) or `Option[_]` (for an `Option` `t`), else a
   clear error. Emit the tag read + compare: on the error/none variant, construct the propagated value
   (`Err(payload)` / `None`) and `Return` it; on success, the `Try` expression yields the payload
   binding. Reuse Phase 3's match lowering with two arms (success binds and continues, failure
   returns).
3. The enclosing function's return type is available during lowering (function context); thread it in
   if not already.
4. Tests: a function chaining `?` over `Result` returns early on `Err`, yields on `Ok`; the `Option`
   analog; a `?` in a non-`Result` function is a clear compile error; both fold modes.

## Phase 6: fallible-builtin convention — DONE

Goal: a builtin can fail without trapping, surfaced as a `Result`.

Landed: a persistent `last_status` on the executor (0 = ok), set by a fallible builtin and read by the
`__status()` builtin, plus `__parse_int` as the first fallible builtin (checked decimal parse). A
prelude `parse_int(s) -> Result[Int, Error]` wraps them, so the status register stays hidden and the
surface is a `Result` that composes with `match` and `?`. The convention is documented in
`plans/BUILTINS.md` for the file and network builtins to follow. Test `fallible_parse_int_returns_result`.

Original notes follow.

1. Choose the low-level ABI: a fallible builtin writes its value to R0 and a success flag to R1 (or a
   dedicated status register). Document it in `plans/BUILTINS.md`. Unrecoverable builtins keep
   trapping.
2. Add the mechanism VM-side (a status register or a second return slot) and a compiler intrinsic
   name convention (e.g. `__fallible_*`).
3. Prelude wrapper pattern: `def read_file(path) -> Result[String, Error]:` calls the raw builtin,
   reads the flag, and returns `Ok(value)` or `Err(Error.NotFound)` (mapping flag/code to an `Error`
   variant). This keeps the flag hidden and the surface `Result`.
4. First real consumer is file I/O (see `plans/FILE_IO.md`).
5. Tests: a wrapped fallible builtin returns `Ok`/`Err` without trapping; both fold modes.

Each phase is verifiable on its own and lands with source-based tests run under both fold modes
(`run_src`, which asserts identical output folded and `--no-opt`).
