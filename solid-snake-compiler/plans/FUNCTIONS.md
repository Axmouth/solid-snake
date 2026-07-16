# Functions & Calls — Implementation Plan

**Status:** plan. This is the "end-to-end calls" milestone. It is **bigger than it sounds**:
the language currently has *no function definitions and no working call path*, so "calls"
means implementing functions across the whole pipeline.

## Why it's a milestone, not a quick add (current state)

- **VM (works):** `CallFunction` (by bytecode address) + `Return` exist and are exercised by
  the fib benchmark — sliding-stack convention: args in `R1..Rn`, return in `R0`, `R3` scratch.
- **IR (scaffolding/stubbed):** `intermediate_pass1.rs` has `IRStmt::Call { function_name,
  args, dest }` / `TypedIRStmt::Call { function_id, args, dest }` and a `FuncId { id }`, but:
  - `TypedIRStmt::Call` and `Return` `Display` impls are `todo!()`,
  - there is no function table / `FuncId` resolution,
  - nothing in lowering ever *produces* a call from source.
- **bytecode_gen (stubbed):** partial `Call` arms; `builtin_*` are empty (`builtin_prin {}`).
- **Parser/AST (absent):** no call expression, no `def` definition. `ExprKind` has only
  literals/variable/unary/binary; `ASTNode` has no `FunctionDef`.
- **Lexer (absent):** no `def`, `->`, or `return` tokens (LParen/RParen/Comma/Dot/LBracket/
  Colon/`=` do exist).
- **Whole IR pass is untested** (2245 lines, audit F7) — the highest-risk area; add tests as
  we go.

## Calling convention (target)

Follow the VM's existing model (README): `CallFunction addr` slides the frame; caller places
args in `R1..Rn`, reads result from `R0`; `R0`=return, `R1..`=args, `R3` scratch. (The
descriptor/function-table design in `../../solid-snake-vm/plans/memory/RUNTIME_DESCRIPTORS.md`
is the eventual upgrade — `nlocals`-sized frames, `FuncId` table — but v1 can use the current
address-based `CallFunction` + label resolution that the bytecode preprocessor already does.)

## Slices (each ends green + tested)

1. **Lexer:** add `def`, `return`, `->` tokens (+ tests).
2. **Parser — postfix calls:** in the iterative expression parser, after an atom, loop on
   postfix `(` → call with `sep_by1(Comma, parse_expr)` args (later `[` index, `.` member).
   Postfix binds tighter than prefix unary (`-f(x)` = `-(f(x))`), so apply it to the operand
   *before* `apply_unaries`. Add `ExprKind::Call { callee, args }`.
3. **Parser — def definitions:** `def name(p: T, ...) -> Ret:` + indented block (reuse
   `parse_colon_block`). Add `ASTNode::FunctionDef { name, params, ret, body }`.
4. **AST/typing:** function signatures into a scope/registry; type-check call arity + arg
   types; a call expression's type is the callee's return type. (Wire the new `ExprKind`/
   `ASTNode` arms through every exhaustive match: typing, IR lowering, pretty-print.)
5. **IR lowering:** lower `FunctionDef` to an IR function (entry label, params → slots);
   lower a call expr to: evaluate args into temps, emit `Call { function_id/label, args, dest }`
   into a result temp. Replace the `todo!()` `Display` impls.
6. **bytecode_gen + calling convention:** per function, emit a label; for a call, move args
   into `R1..`, emit `CallFunction <resolved addr>`, read `R0` into the dest register; emit
   `Return` moving the result into `R0`. Lean on the existing label→address resolution.
7. **End-to-end test + bench:** compile a small program with a function and call, run it on the
   VM, assert the result; add a source→result benchmark (extends `docs/BENCHMARKS.md`, which
   currently can only measure source→AST).

## Risks / notes

- The IR monolith is the crux. Consider splitting it (audit F7) *as part of* this work, or at
  least adding unit tests around the new lowering before extending it.
- Indexing (`[]`) and member access (`.`) share the postfix machinery but need container/struct
  types in the type system; sequence them after calls.
- Keep `MAX_NESTING_DEPTH`-style guards in mind if call/lowering adds recursion.

## Overloading (implemented)

Function names may be overloaded by parameter types. The function table is keyed by a unique link
name (a non-overloaded name is its own link name; later overloads mangle in their parameter types),
and an overload table maps each source name to its concrete overloads. A call flattens its arguments
once, learns their concrete types, and resolves:

1. An exact concrete overload (parameter types equal the argument types) is preferred.
2. Otherwise a generic template of the same name is instantiated. So a concrete overload specializes
   a generic, for example `kind(x: Int)` winning over `kind[T](x: T)` for an `Int` argument.
3. Otherwise it is an error naming the argument types.

Resolution is exact match only: there are no implicit conversions, so there is no best-candidate
ranking and no ambiguity among concrete overloads. Monomorphization makes argument types concrete at
every call site, including inside generic instances, so resolution always sees concrete types.

Methods overload too, through the same table: a method is keyed by its mangled `Type.method` name,
and a call matches on the full argument types including `self` (the receiver type is prepended).
Protocol conformance finds the matching overload by the explicit parameter types and return type.

Scope and evolution: specialization is the simple concrete-then-generic rule, not yet a full
specificity lattice over overlapping generic bounds. This is deliberately lax so it can be refined
later by disambiguating cases that are errors today, which loosens rather than tightens.
