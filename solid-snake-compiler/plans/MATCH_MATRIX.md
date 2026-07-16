# `match` capability matrix

What pattern matching supports today versus what is planned. `match` is a large surface; this tracks
it so the gaps are explicit. Status: **done**, **partial**, **planned**. Companion to
`ERROR_HANDLING.md` (Phase 3 built the base).

## Positions

| Form | Status | Notes |
| --- | --- | --- |
| Statement `match e:` with block arms | done | Runs arms for effect. |
| `let x = match e:` (value) with inline-expression arms | done | `case Ok(v): v`. Arms unify to the result type. |
| `return match e:` | done | Value position inside a return. |
| Value arm that is a block yielding a value | planned | A block arm in value position does not produce a value yet; use an inline expression. |
| `match` nested in a larger expression (`print(match ...)`, `f(match ...)`, `a + match ...`) | planned | The multi-line match is only an atom in `let`/`return`/statement position today. |

## Scrutinee

| Kind | Status | Notes |
| --- | --- | --- |
| Non-generic enum | done | |
| Generic enum instance (`Option[Int]`) | done | The scrutinee must resolve to a concrete instance. |
| Generic-enum function parameter (`def f(o: Option[Int])`) | done | Signature generics are now monomorphized. |
| Returning a generic enum (`-> Option[Int]`, including `return None`) | done | |
| Literal switch on `Int` / `String` / `Bool` (match on a non-enum) | planned | Only enums today; a non-enum scrutinee errors. |

## Patterns

| Pattern | Status | Notes |
| --- | --- | --- |
| Tuple variant with positional bindings, `case Ok(v):` | done | One binding per payload slot. |
| Unit variant, `case None:` | done | |
| Wildcard, `case _:` | planned | `_` is currently read as a variant name and errors. |
| Ignore a slot, `case Ok(_):` | planned | Needs `_` as a non-binding. |
| Literal pattern, `case 5:` / `case "x":` | planned | Depends on literal-switch scrutinees. |
| Nested pattern, `case Some(Ok(v)):` | planned | Only one level of variant today. |
| Or-pattern, `case A | B:` | planned | |
| Guard, `case Ok(v) if v > 0:` | planned | |
| Binding the whole value, `case v @ ...:` | planned | |

## Checks and diagnostics

| Check | Status | Notes |
| --- | --- | --- |
| Exhaustiveness (all variants covered) | done | Missing variants are listed in the error. |
| Unknown variant in a pattern | done | |
| Wrong binding arity | done | `variant binds N value(s), the pattern has M`. |
| Duplicate arm for one variant | done | |
| Non-enum scrutinee | done | Clear error. |
| Redundant arm after a wildcard | n/a | No wildcard yet. |

## Semantics and reference counting

| Behavior | Status | Notes |
| --- | --- | --- |
| Payload bindings typed from the (substituted) variant fields | done | |
| Reference binding released at the arm's end | done | Balances the `FieldGet` retain. |
| Escaping binding (`case Ok(v): v`, or stored) stays valid | done | The arm value takes its own reference on assignment. |
| Match inside a loop does not leak | done | |
| Computed arm value types the match result | done | `case Some(v): v * 10` types the result for later use. |
| Scrutinee released once after the match (if a temporary) | done | A variable scrutinee is released by its owning scope. |

## Cross-cutting blockers (not match-specific, but they gate it)

- **Generic types in function signatures — FIXED.** `resolve_declared_type` now runs over function
  parameter and return types (in `collect_function_decls`, `lower_function_unit`, and `def_link_name`
  via a read-only `mangle_declared_type`), so `def f(o: Option[Int]) -> Result[Int, E]` monomorphizes
  its signature. Matching on a generic-enum parameter and returning a generic enum (including a bare
  `return None`, hinted by the resolved return type) both work. This unblocks the natural
  `Result`/`Option`-returning-function style for Phase 4/5.
- **Remaining minor gap:** a generic *unit* variant passed directly as an argument (`f(None)`) still
  cannot infer its type, since call arguments are not yet hinted by the parameter type. `f(Some(x))`
  works (inferred from the payload). Construct via an annotated local if needed.

## Implementation pointers

- Parser: `parse_match_expr` (`parser/statement.rs`), atom hook in `parser/expression.rs`.
- Lowering: `lower_match` (`intermediate_pass1.rs`) reads the descriptor id at offset 0 as the tag,
  compares to each variant's id, jumps to the arm, binds via `FieldGet`, drops bindings at arm end.
- The statement form goes through the `ExprStmt` arm of `create_scopes_map_ast`.
