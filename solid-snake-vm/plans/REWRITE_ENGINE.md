# Rewrite Engine: Generic Pattern Matching and Replacement

Mined from folded design notes. This is the generic pattern-recognition-and-replacement
engine for optimization. Fused instructions (FUSED.md) are one ruleset of it. The same engine
should run over decoded bytecode and over IR, and possibly AST later. Peephole optimization,
fusion, and many classic passes are expressed as rules on it.

## Why generic

Define a trait so the matcher does not care which level it runs on:

```rust
trait MatchableInstr {
    fn op_kind(&self) -> OpKind;
    fn reads(&self) -> Vec<Resource>;
    fn writes(&self) -> Vec<Resource>;
    fn operands(&self) -> Vec<OperandView>;
}
```

`Resource` covers registers and memory effects. With this, one matcher engine applies to
high-level IR, low-level IR, and decoded bytecode. Caveat: the more generic it gets, the harder
it is to keep ergonomic and fast, so keep the core small and explicit first.

## Patterns: fluent first, macro later

Build a real fluent API before any macro, since it is easier to debug and type-check:

```rust
OptPattern::new("fold_load_add")
    .matcher(&[
        Load(Bind("y"), Any),
        Load(Bind("z"), Any),
        AddX(Bind("x"), Bind("z"), Bind("y")),
    ])
    .replace(&[ /* fixed template, or a closure that builds from bindings */ ])
    .priority(10);
```

Bindings are symbolic, not literal registers. `Bind("y")` matches some operand and later uses
of `Bind("y")` must match the same one. Replacement reuses bindings or builds from them via a
closure. Support specific operands too, since some registers are reserved or ABI-fixed:

```text
Bind("x")        symbolic pattern variable
SpecificReg(R0)  exact VM register
OneOf([a, b])    alternative, with consistent binding
Any              wildcard operand
```

## Interference is the default, not the noise

Do not force a `NoInterference` marker between every pair. Make non-interference the default
assumption between matched anchors, with the engine using reads and writes to detect hazards,
and an explicit escape hatch when a rule wants to allow interference. Names considered:
`NoInterference` (most general), `NoWrite` / `NoClobber` (precise when only mutation matters).

## Commutativity

The matcher should know commutative operations, so these match the same logical pattern:

```text
AddX(x, z, y)
AddX(x, y, z)
```

Model it via operation metadata (`OpProperties::is_commutative`) or via the operation group
itself, with an escape hatch for non-commutative or special cases.

## Operation groups

With hundreds of typed instructions, define families so rules are not written per variant:

```text
AddX  = AddU8 | AddU16 | ... | AddF64
LoadX = LoadU8 | LoadU16 | ...
```

Hand-code these first, then generate them from the same instruction definitions that produce
the bytecode parsers, encoders, and handlers.

## Gaps and ellipsis

Most matches are over adjacent logical instructions. Later, allow zero or more non-interfering
instructions between anchors:

```text
Load y, ...
Load z, ...
<non-interfering instructions>
Add x, y, z
```

This needs use and def sets plus memory-effect info, and becomes a small dataflow problem. Rule:
if uncertain, do not match. Stage it: fixed window first, then bindings, then simple use/def,
then bounded ellipsis, then memory-aware rules.

## Two-phase application

Never mutate the instruction stream while scanning it. Detect and plan, then apply.

```rust
enum Transform {
    Replace { at: NodeId, with: Vec<Instr> },
    Remove { at: NodeId },
}
```

`Insert` is possible later (instrumentation, lowering pseudo-ops, guards) but Replace and Remove
are enough first. Apply all transforms in one dedicated pass, which avoids index shifts during
detection and makes conflict handling and jump remapping easier.

## Storage for rewriting

Start with `Vec<Instr>` and splice. If mid-sequence rewriting becomes heavy, move to an indexed
arena linked list, which keeps stable ids and cheap logical insert and remove without shifting:

```rust
struct Node<T> { value: T, prev: Option<usize>, next: Option<usize>, removed: bool }
struct InstrList<T> { nodes: Vec<Node<T>>, head: Option<usize>, tail: Option<usize> }
```

This beats `std::collections::LinkedList` because it stays indexable and arena-like. Caveat:
logical adjacency is the `next` pointer chain, not slice ranges, so the matcher walks `next`.
The replace API becomes `replace_match(match_nodes, replacement)` over logical node ids, not
`replace_range`.

## Barriers

Some instructions stop patterns from crossing them. Flush the window or act as hard bounds at:
jumps, labels and jump targets, calls, returns, unknown memory writes, volatile ops, FFI calls,
traps, instructions that mutate VM-global state, and error-register effects.

## Label and jump safety

Optimization moves instructions, so control flow must stay correct. Keep symbolic labels during
rewriting and resolve them after all rewrites. Do not remove or fuse an instruction that is a
control-flow target, except as the first instruction of a replacement. Accumulate transforms,
build one old-to-new remap table (`Vec<Option<usize>>`, `None` for removed), and patch jumps and
calls once. The earlier label pseudo-instruction idea supports this.

## Error register and memory aliasing

Because errors use a dedicated register, do not fuse across instructions that set or observe the
error register unless the replacement preserves that behavior exactly. For memory: allow
register-only rewrites first, then simple contiguous load-op-store, and defer non-contiguous
memory rewrites until there is memory-effect analysis. If unsure about aliasing, do not rewrite.

## Peephole buffer as a simple start

Before the full arena and dataflow engine, a small sliding window over decoded instructions is
much easier: keep a buffer of recent instructions, try patterns against it, flush at barriers,
emit results. Add the arena and ellipsis later if rewriting gets heavy.

## Relationship to fusion

Fusion (FUSED.md) is the bytecode-level ruleset on this engine. A fused instruction is a new
executable closure plus metadata (a fusion id and the absorbed original indices for debugging),
not a new opcode and not an enum variant carrying a closure. The detection there (match a
sequence, check interference-free) is exactly this engine's match-and-replace, so build fusion
on the engine rather than as bespoke scanning.

## Debuggability

Every rule application should be testable and loggable (rule name, before, after). Keep metadata
to map rewritten instructions back to originals: original index, source span, rule id, and for
fusion the absorbed original indices. Allow disabling optimization for debug builds.

## Staged plan

1. Fixed-window peephole over decoded bytecode, literal patterns.
2. Symbolic bindings and consistent rebinding.
3. Read/write metadata via `MatchableInstr`, default non-interference.
4. Operation groups and commutativity.
5. Two-phase Replace and Remove, with one-shot label remap.
6. Arena linked-list storage if `Vec` splicing is a bottleneck.
7. Bounded ellipsis and memory-aware rules.
8. Generalize the same engine to IR, then maybe AST.
