# Codegen Plan: Lowering, Register Allocation, Spilling, Constant Folding

Mined from folded design notes. This is the back-end half of the compiler: typed IR to
bytecode, register allocation with spilling, control-flow lowering, and constant folding.
It is the target for the function-milestone codegen slices (see FUNCTIONS.md) and beyond.

Companion: parser side is PARSER.md, IR/runtime substrate is
`../../solid-snake-vm/plans/memory/`, optimization is
`../../solid-snake-vm/plans/REWRITE_ENGINE.md`.

## Guiding order

Correctness and debuggability first, cleverness later. Get a full
source to AST to IR to typed IR to bytecode to VM-result path working before optimizing.

## Outdated corrections (notes were written earlier)

- The parser is hand-written and iterative now, not Pest. Pest references in old notes are
  dead. Precedence is a precedence table plus shunting-yard, not a flat grammar rule.
- The VM register file is `[u64; 128]` raw plus a `[u64; 128]` pointer bank, not `[u64; 64]`.
- Function calls go through the function registry and `CallFn(func_id)`, not raw addresses.
- Dispatch history, stated carefully:
  - An earlier setup that executed a preprocessed instruction enum by matching every
    instruction (about 500 variants) measured roughly 10x slower than the preprocessed-closure
    approach. It was preprocessed, not raw per-step byte decoding. A function-pointer dispatch
    table sat between the two, faster than the enum on recursion, slightly slower than closures
    on iteration. The 10x cause was not investigated with generated assembly or profiling, so
    treat it as a measured result, not an explained one. Candidate factors are dispatch code
    generation, branch prediction, instruction cache, and inhibited inlining from a very large
    match. Do not assert a fixed LLVM jump-table threshold without checking the assembly. The
    10x was also measured on Windows with an older Rust and LLVM, before the move to Linux and
    several toolchain bumps, so it may not reproduce as-is. Any investigation should first
    re-run it on the current setup.
  - Apparent tension to keep in mind: the current `DecodedInstruction::exec` also matches per
    instruction over the decoded enum, but its arms call small per-instruction handler
    functions, and it benches only about 20 percent off boxed closures, workload dependent (see
    `docs/BENCHMARKS.md`). So a per-instruction match is not inherently 10x. The old 10x setup
    must have differed in shape. A plausible but unconfirmed candidate is handler bodies inlined
    into one giant match. Confirming needs `cargo-show-asm` and `perf`.
  - The grounded point regardless of cause: preprocessing moves decoding and dispatch shape out
    of the hot path. Each closure is a fully decoded, specialized instruction, so the loop is
    essentially `pc += 1; closure(vm)`, with dispatch paid once during preprocessing instead of
    on every executed instruction.

## IR shape

The IR stays close to bytecode so each IR instruction lowers to a bounded number of bytecode
instructions. Avoid rich expression trees in IR, since they explode into unbounded lowering.

Expressions are flattened into temp assignments. For `x = 1 + 2`:

```text
:1 = 1
:2 = 2
:0(x) = :1 + :2
drop :1
drop :2
```

Temporaries have unique ids plus a type, not source names. A temp is dropped right after its
last generated use. For a binary op, drop an operand only if it is actually a temp, never a
source variable.

## Scopes and drops

Variables declared in a scope are dropped at scope exit unless marked moved. At the end of
lowering a scope: iterate scope-declared variables, skip moved ones, emit a drop for the rest.
Nested blocks, if and else branches, while bodies, and function bodies each get their own
scope. Caveat: branch lowering that uses `split_off` to collect instructions must not pull
earlier top-level IR into a branch body.

## Type inference and typed IR

Two levels, both already present in `ast.rs`:
- `IntermediateType` during inference, with vague states (`Indeterminate`, `Number`). `Number`
  defaults to `Int` at resolution unless constrained to `Float`.
- `ProcessedType` after resolution, with no vague states. Typed IR uses `ProcessedType` only.
  An `Indeterminate` reaching typed IR is a user type error or an internal compiler error
  depending on context.

Use a type map `var_id -> type` as the source of truth, not variable metadata copies, so a
later assignment can refine a type without rewriting all earlier IR references. A resolution
pass then syncs IR variables from the map. This handles cases like `let x` then `x = 1 + 2`
then a comparison, where `x` starts unknown and resolves to Int.

## Control-flow lowering

If / elif / else: emit all condition checks first, each jumping to its branch body when true,
then a jump to else or end if none matched, then the branch bodies, each jumping to end, then
the end label. The else body needs no trailing jump if end follows it.

```text
cond_if
jump if_0 if cond_if
cond_elif
jump elif_0 if cond_elif
jump else_0
if_0: ... ; jump end_0
elif_0: ... ; jump end_0
else_0: ...
end_0:
```

While:

```text
loop_0:
  cond
  jump end_0 if not cond
  body
  jump loop_0
end_0:
```

`break` jumps to the loop end label, `continue` to the loop start label. Nested loops need a
loop-context stack, not single break/continue fields:

```rust
struct LoopContext { break_label: Label, continue_label: Label }
loop_stack: Vec<LoopContext>
```

Push on entering a loop, pop on exit. `break` and `continue` use the top entry.

## Labels and resolution

Emit labelled bytecode first, then resolve labels to concrete targets in a later pass. This
survives forward jumps, varying instruction sizes, and reordering by optimization. If a peephole
or fusion pass runs before encoding, it must update labels. Cleanest pipeline: emit labelled,
optimize labelled, resolve labels, encode.

## Register model and classes

The VM exposes register indexes. Define explicit classes so special registers are never
allocated for normal variables:

```text
r0          return / result
r1..r3      reserved args and scratch ABI
scratch     a small fixed band of compiler-owned temporaries
spill_table a reserved register holding the spill-table base pointer
allocatable first usable .. max, for ordinary variables
```

Indicative constants from the notes:

```rust
const RESERVED_REGS: u8 = 4;
const SCRATCH_REGS: u8 = 6;
const SPILL_TABLE_REG: u8 = RESERVED_REGS + SCRATCH_REGS;
const FIRST_USABLE_REG: u8 = SPILL_TABLE_REG + 1;
```

The pointer register bank (from the GC design) is a parallel concern: pointer-typed variables
live in pointer registers, raw in raw registers. The same class discipline applies per bank.

## Scratch pool

Scratch registers handle lowering glue: loading offsets, computing spill addresses, allocation
sizes, temporary restore targets, bytecode-expansion glue. Manage them separately from variable
registers:

```rust
take_scratch() ; free_scratch(reg) ; take_n_scratch(n)
```

Return scratch after the instructions that use it, except when a scratch register is
deliberately handed back as the active register for a restored variable. Lifetime care here is
the main footgun.

## Spilling

There is no fixed memory address, so hold the spill-table base pointer in `SPILL_TABLE_REG`. At
function or program entry, allocate a spill table and store its pointer there:

```text
LoadImmediateU64 scratch_size, var_count * 8
Allocate SPILL_TABLE_REG, scratch_size
```

Spill and restore by indirect store/load with an offset register. The load/store width follows
the variable's `ProcessedType`:

```text
spill:   LoadImmediateU64 off, var_id * 8 ; StoreIndirectWithOffsetU64(value, SPILL_TABLE_REG, off)
restore: LoadImmediateU64 off, var_id * 8 ; LoadIndirectWithOffsetU64(dest, SPILL_TABLE_REG, off)
```

Caveat to lock down early: pick one invariant for spill offsets, byte offset or slot offset,
not both. Old snippets mixed `offset` and `offset * 8`.

Table size: use the variable counter, so `var_count * 8` bytes. Even 10k variables is about
80 KiB. Compact dense slots later as an optimization.

## Allocator API

Expose one ergonomic entry so lowering does not hand-manage spilling:

```rust
get_var_register(var_id, typ) -> (reg, instructions)
```

It returns the existing register if resident, else frees or selects a register, emits restore
code if the variable was spilled, emits spill code for a victim if no register is free, and
returns scratch after use.

Victim selection, first version: spill any active variable that is not the requested one and is
not needed by the current instruction, prefer the one whose next use is farthest, never spill
reserved, scratch, or spill-table registers. Later: use last-use data, prefer temps and dead
values, avoid loop-hot variables, weight by usage count and loop depth.

Dirty-writeback model: start with Model A, where restoring a variable makes it resident and a
later spill writes it again. Model B (track dirty, write back only mutated values before
eviction) is more correct but more complex. Model A is enough first.

## Builtins vs interfaces

Early stage hardcodes operations: integer and float arithmetic, comparisons, logical, jumps,
memory ops. Later, operator syntax desugars to a builtin fast path for primitive types and to
interface or function dispatch for user types. Keep hardcoded bytecode paths for primitives.

## Constant folding

Fold at the typed IR level with a small compile-time evaluator, never by running bytecode:

```rust
fn eval_const(expr: &TypedIRExpr, env: &ConstEnv) -> Option<ConstValue>
```

Handles literals, unary and binary ops over constants, and variables provably constant. Use a
`const_env: HashMap<VarId, ConstValue>`. Record constant assignment RHS, drop on reassignment or
mutation, intersect compatible constants at control-flow merges, and do not fold non-pure or
non-compile-time-evaluable calls. This overlaps constant propagation. Caveats: float folding
must match runtime semantics (NaN, signed zero, overflow), integer overflow must match VM
behavior, decide whether `1 / 0` is a compile-time error, and never fold operations depending on
runtime state, time, randomness, or IO.

Related later passes: constant and copy propagation, dead-code elimination, algebraic
simplification, branch folding.

## Functions and calling convention

Convention: `r0` return, `r1` and `r2` first args or a pointer plus size pair, `r3` reserved
scratch ABI, spill-table register protected, scratch compiler-owned. Large argument sets that
exceed argument registers: allocate an argument frame in memory, store args into it, pass a
pointer plus count, and have the callee unpack locals. Closures, later: a generated function
plus a generated environment object holding captures, with the environment pointer passed
alongside args.

## Testing

Template-based IR tests with placeholders that bind on first use and must match on reuse, so
tests ignore exact generated ids but enforce consistency. Categories: arithmetic flattening,
temp drops, if and nested if, while, break, continue, nested-loop break and continue, typed IR
output, undefined-variable and type-mismatch diagnostics, and register allocation forced to a
tiny register count to exercise spilling.

## Near-term path

1. Finish expression lowering (literals, vars, binary, unary).
2. Finish assignment lowering (allocate target, lower RHS into it, spill if needed).
3. Return lowering (value into r0, emit Return).
4. Labels and jumps, then a label-resolution pass.
5. One integration test: a few lets and an add, result visible via return or debug print.
6. Constant folding at typed IR.
7. A simple fixed-window peephole pass (see REWRITE_ENGINE.md).

Do not build file format, LSP, or package manager before the first compiled program runs.
