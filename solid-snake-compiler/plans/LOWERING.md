# Lowering Rework: Desired Design and Abstractions

This defines a better shape for the AST-to-bytecode middle, before function codegen is built
on top of it. The goal is to rework the layers, or stand up a cleaner pipeline alongside the
current one, so functions, optimization, and good diagnostics have a sound base. Companion to
CODEGEN.md (register allocation and final emission) and
`../../solid-snake-vm/plans/REWRITE_ENGINE.md` (optimization passes).

## Current layers, as they are

In `intermediate_pass1.rs` (about 2250 lines) plus `bytecode_gen.rs`:

- `analyze_ast` runs `create_scopes_map_ast` then `resolve_types`.
- `create_scopes_map_ast` is a mega-pass. It builds the scope tree (`ScopeTree`, `Scope`),
  variable and use maps (`VariableInfo`, `VariableMetadata`, `UseMap`), seeds types
  (`VarTypeMap`), and emits untyped IR (`IRInstruction` of `IRStmt` and `IRExpr`) into
  `ctx.ir_output`, all in one walk. `flatten_expr_to_var` flattens expressions into temps.
- `resolve_types` converts untyped IR to typed IR (`IRStmt` to `TypedIRStmt`, `IRExpr` to
  `TypedIRExpr`), turning `IntermediateType` into `ProcessedType`.
- `perform_dead_code_elimination` runs over typed IR.
- `bytecode_gen` lowers typed IR to labelled `UnprocessedInstruction`, allocating registers and
  spilling, then label resolution produces final bytecode.
- `AnalysisContext` (about 200 lines) is a god-context that every pass threads through.

## Problems

1. Duplicated IR. `IRStmt` and `TypedIRStmt`, `IRExpr` and `TypedIRExpr`, `IRVar` and
   `TypedIRVar`, and the two metadata structs are mirrors. The difference is the type
   representation and one vague variant. `resolve_types` rewrites every variant by hand. This
   doubles the surface and the maintenance cost, and every new IR node has to be added twice
   plus in the converter.
2. Responsibility conflation. `create_scopes_map_ast` does scope building, symbol and use
   mapping, type seeding, and IR emission together. The name describes one of four jobs. This
   is the heart of the monolith called out in the architecture audit.
3. No function units and no basic blocks. IR is a flat `Vec<IRInstruction>` for main, with
   control flow as `Label` and `Jump`. Functions have no home, so function codegen would need
   an emit-after-Halt hack. Flat labelled IR also makes liveness, register allocation, dead
   code elimination, and rewriting harder than block form would.
4. God-context. `AnalysisContext` holds every map, the IR output, errors, and counters, so
   passes are implicitly coupled through it rather than through explicit inputs and outputs.

## Desired abstractions

### Functions as IR units, with a flat body

Keep one canonical IR level that is flat, a linear instruction list close to bytecode, which is
the shape the current IR already has (straight-line statements plus label and jump
instructions). Model each function, including top-level main, as a unit whose body is that flat
list:

```text
IrFunction { id, name, params, ret, body: Vec<IrInstruction>, scope_tree, type_map }
```

Each `IrFunction` lowers and emits on its own, main included, so function codegen needs no
special placement and no emit-after-Halt hack.

Basic blocks are a derived view, not storage. When a pass wants a control-flow graph (liveness,
register allocation, some optimizations), compute it from the flat body by splitting at labels
and jumps and recording successor edges, then discard it. The flat list stays the source of
truth. This keeps the level the user wants, matches the existing shape, and avoids committing to
block storage before an analysis needs it. The rewrite engine works over the flat list directly,
treating labels, jumps, and calls as barriers (see REWRITE_ENGINE.md).

### Collapse the dual IR

Keep the useful invariant that resolved IR cannot contain vague types, without duplicating
every node. Two options:

- Preferred: generic IR over the type representation. One set of variants:
  `IrExpr<Ty>`, `IrStmt<Ty>`, `IrVar<Ty>`. Inference produces `IrExpr<IntermediateType>`,
  resolution maps it to `IrExpr<ProcessedType>`. One enum definition, two instantiations, one
  generic transform, and `IrExpr<ProcessedType>` still cannot hold a vague type, so codegen is
  statically protected. The cost is type-parameter noise.
- Alternative: a single untyped IR plus a `VarTypeMap` (var id to type) as the source of truth,
  resolved in place. No mirror enums and no converter, which the existing notes already lean
  toward, but it loses the static "resolved IR has no vague types" guarantee.

Either removes roughly half the IR surface and most of `resolve_types`.

Decision: prefer generic `Ir<Ty>`, because the priority is keeping the by-construction
guarantee that codegen never sees a vague or mistyped node, not just reducing duplication.

### Type checking versus the hard-typed IR

The by-construction guarantee and descriptive errors do not conflict, as long as errors are
reported at the lenient level, not the strict one. Use the two representations for two jobs:

- The check and inference pass works over the lenient form (`Ir<IntermediateType>`, which can
  hold vague and conflicting types and carries spans). This is where all type diagnostics are
  produced, for example "this `+` has Int on the left and Float on the right, they must match,
  convert with `as`". Rich messages are possible here precisely because the bad state is
  representable.
- The hard-typed IR (`Ir<ProcessedType>`) is built only for programs that pass checking.
  `ProcessedType` has no vague variant, so a vague or mistyped node cannot be represented, and
  codegen cannot encounter a type error.

So do not try to make the strict IR produce good errors. Produce them in the check pass before
the strict IR exists, and let the strict IR be the reward for passing checks. This keeps what
the typed IR already bought (whole classes of bug avoided by construction) without the runtime
assertions the single-IR-plus-map option would need.

### Split the mega-pass into named passes

Each with explicit inputs and outputs rather than shared mutation:

1. Resolve scopes and symbols. Produces the scope tree, symbol table, and use map. No IR.
2. Infer types. Produces the type map.
3. Lower AST to IR, using resolved scopes and the type map.
4. Resolve types over the IR (or fold this into lowering).
5. Optimize. Dead code elimination and constant folding (see REWRITE_ENGINE.md and CODEGEN.md).
6. Allocate registers and emit bytecode (CODEGEN.md).

The scope tree stays compile-time only. Runtime cleanup and allocation use liveness and last
use, not lexical scope.

### Shrink the context

Per-pass inputs and outputs. Each `IrFunction` carries its own scope tree and type map, so
passes take a function and return a transformed function rather than mutating one god-context.

### Pipelining and extra layers

Do not expect a streaming pipeline from tokens to bytecode. Variables prevent it: name
resolution needs forward references (calling a function defined later, a type refined by a later
assignment), so passes are whole-unit phases. The workable granularity is the function: one
global pass collects declarations so forward references resolve, then each function is lowered,
typed, and emitted on its own, which is also parallelizable later.

The canonical IR stays the one flat level. A non-flat representation (CFG or SSA) is an extra
derived layer built from the flat IR when an analysis needs it and lowered back to flat, not a
replacement.

## Where function codegen plugs in

With `IrFunction` units, a function definition lowers to its own `IrFunction`, a call lowers to
a call statement referencing a `FuncId`, and a return lowers to a return instruction in the flat
body. Codegen
emits each `IrFunction` independently and records a `FunctionMeta` entry (the VM registry and
`CallFn` are already in place). No emit-after-Halt hack, and no second IR enum to thread the
call and return through.

## Migration options

The current pipeline runs arithmetic, if, and while end to end today, so do not throw that away
blindly. Two routes:

- Incremental rework in place. Risk-ordered: collapse the dual IR first (mechanical, high
  payoff), then introduce `IrFunction` with flat bodies, then split the mega-pass, then make
  register allocation a pass that derives a CFG from the flat body where it needs one. Functions are added once `IrFunction` and blocks
  exist.
- Parallel new lowering module. Build the new shape beside the old one, keep the old path
  working, and switch over when the new one reaches parity on the existing tests. Cleaner end
  state, more upfront duplication.

Recommendation: incremental, starting with the dual-IR collapse, because it shrinks the surface
that every later change has to touch. Re-run the existing parser and analysis tests at each step
and add lowering tests as the shape stabilizes (template-based IR tests, see CODEGEN.md).

## Open questions

- Decided: generic `Ir<Ty>`, to keep the no-vague-types invariant by construction. The cost is
  type-parameter noise, accepted. Errors are reported at the `Ir<IntermediateType>` level.
- How much of the existing scope, variable, and use machinery to carry over versus rebuild.
- Whether main is literally an `IrFunction` with an implicit signature, or a distinct top-level
  with the same block and terminator shape.
- Decided: the canonical IR stays one flat level, and a CFG is derived on demand, not stored.
  Open sub-question is whether to cache a derived CFG per function or recompute per pass.
