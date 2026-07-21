# Reference-count elision: moves, borrows, and the ownership oracle

The plan of record for removing reference-counting work the compiler can prove unnecessary. The
guiding model: take Rust's ownership and borrow analysis as an internal optimization oracle, never as
a gate. Where the analysis proves a value's lifetime is clean the reference counting is dropped, and
where it cannot the reference counting stays, which is always correct. The programmer never sees a
move, a borrow, or an ownership error, and no program is ever rejected. That is the difference from
Rust: Rust rejects what it cannot prove, this keeps the refcount. Cycles remain out of scope for RC
entirely and belong to the future cycle collector (plans/memory/GC.md).

Measurement and the profiling harness live in PROFILING.md. This doc is the design and the edge-case
ledger.

## Where it stands: move elision (BUILT)

`elidable_moves` in `bytecode_gen.rs` proves a reference-typed variable's last use hands its single
reference to a consumer (a call argument, a spawn argument, or an aliasing copy), and the lowering
then skips both the retain at that site and the variable's own drop. Conditions, conservative so it
can only under-elide: last real use (loop-aware, a loop-carried variable is live across the
back-edge), exactly one occurrence at the move site (passing a value twice in one call hands over two
references), and a single drop the move dominates (approximated as no control flow between move and
drop). The `Drop` instruction itself stays in the IR, only its DecRef emission is skipped, so register
lifetime bookkeeping is untouched.

Measured on the http hello path: incref 102 to 81 and decref 172 to 151 per request. Two independent
reviews confirmed soundness. The soundness review traced the refcount balance per consumer kind
against the pre-elision build (the residual `allocations + incref - decref` must match exactly) and
found no imbalance anywhere, including the callee-returns-its-param and direct-finalizer cases. The
invariant is caller-side pair cancellation: a matched retain and drop with the variable provably dead
between them cancel regardless of what the consumer does. The adversarial review ran about 29 attack
programs (conditional moves, reassignment, spawn, loops with continue, match payloads, generics, a
200-iteration stress with a printing finalizer as the oracle) differentially against the pre-elision
build and reproduced no double-free, use-after-free, or elision-introduced leak. It also confirmed
why the guards hold: single-drop plus no-control-flow-between put the move and its drop in one basic
block, so the move trivially dominates the drop.

Two review by-products are recorded elsewhere or below: a pre-existing `continue` drop-placement leak
(KNOWN_BUGS Bug 14, identical on the pre-elision build), and two plausible-only approximation gaps.
`control_flow_between` does not treat `Return` or `Call` as control flow. A `Return` between a move
and the drop makes that drop dead code, and a `Call` returns to the next instruction, so neither was
turnable into a fault, but the dominance-based refinement should make both explicit rather than
incidental.

## The next lever: borrow elision (PLANNED)

Today every reference argument is retained by the caller because the convention is callee-owns: the
callee's return-path drops release every reference parameter (except a returned one, whose ownership
moves out through the return value). Move elision only removes the last-use case.

The borrow insight, Rust's shared reference: a parameter the callee only reads needs no ownership
transfer at all. Give every function a per-parameter mode, Owned or Borrowed. A Borrowed parameter is
never dropped by the callee and never retained by the caller, who keeps its own drop and thereby
guarantees the value outlives the synchronous call. Counting the ops for a value passed to k calls:
the owned convention costs k retains, k callee drops, and one final drop. The borrowed convention
costs one final drop. Move elision only ever saved one retain and one drop of that total, so borrows
are the much larger category, and most parameters are read-only in practice (the http parse helpers
on the hot path are exactly this shape).

### Why this compiler can do it cheaply

- **Whole-program compilation.** The prelude is prepended and imports are AST inclusion, so every
  caller and callee compile together in one run from one summary map. The two-sided contract (both
  sides must agree on each parameter's mode) is structural rather than a linking problem.
- **Static call graph.** There are no first-class functions, every call resolves to a concrete
  function at compile time, and spawn names its target statically. Escape propagation is an ordinary
  fixpoint over a finite graph.
- **Monomorphized typed IR.** Generics are resolved before lowering, so summaries are computed on
  concrete functions and no polymorphic mode juggling exists.
- **One chokepoint.** `lower_program` already holds main plus every function and lowers each body. A
  summary pass runs there before lowering, then `lower_body` consults it on both sides: skip retains
  for arguments in Borrowed positions, skip param drops for the current function's Borrowed
  parameters.

### The analysis

A parameter escapes (and is therefore Owned) when any of these applies to it or to any alias of it
inside the callee:

- stored into a struct field, array or list element, map entry, enum payload, or global cell
- returned (ownership moves out to the caller through the return value)
- passed to another call in a position whose parameter is itself Owned (the transitive case, resolved
  by the fixpoint)
- passed to a builtin that stores or keeps it, per a curated builtin table (`push`, `set`, map set,
  global set, spawn keep their value argument, `buf_push`, `write_str`, `str_concat2`, comparisons
  and reads only read), with unknown treated as escaping
- captured by spawn (the task outlives the caller's frame)
- reassigned inside the callee (the end-of-scope drop releases the current value, so skipping the
  param drop would leak the reassigned value, and param reassignment is verified legal today)
- the function is a spawn target (the task runtime owns and releases its arguments, and the spawner's
  frame may be gone before the task runs, so no caller-side lifetime guarantee exists)

Everything else is Borrowed. Seed the direct escapes, propagate through the static call graph until
stable. Escape facts only grow, the graph is finite, so the fixpoint terminates, and recursion and
mutual recursion need no special case.

### Interaction with move elision

A Borrowed position no longer consumes, so arguments passed there leave the move-candidate set (a
move into a non-consuming position would leak: nobody would drop the value). Owned positions keep
today's move logic unchanged. For a last-use temporary the two come out equal (one RC op either way),
everywhere else the borrow wins, so the composition is strictly better and never double-elides.

## Edge cases and issues (the ledger)

- **Returned params stay Owned.** The callee already skips the drop for a returned parameter and
  ownership transfers to the caller. A Borrowed-and-returned parameter would hand the caller a
  reference it never owned: one count, two eventual drops.
- **Reassigned params stay Owned.** As above, the reassigned value needs the end-of-scope drop.
- **Spawn targets get all-Owned params.** Statically detectable since spawn sites name the function.
  This costs some hot-path wins (`http_conn_task` is a spawn target) and is the price of the frame
  lifetime argument. A later refinement can split a task entry wrapper from the borrowable body.
- **Finalizers are precedent, not a problem.** The runtime already invokes `Delete` without a retain
  and the finalizer does not drop `self`, which is exactly a borrowed-self convention. Keep the
  existing special case untouched.
- **Green-thread yields are safe.** A callee that parks mid-call suspends the caller's frame with it,
  so the caller's reference survives the yield and the lifetime guarantee holds. Spawn is the only
  way a callee outlives its caller and is excluded above.
- **Aliases inside the callee.** `let q = p` then `q` escapes means `p` escapes. First cut: any
  aliasing of a parameter marks it Owned, refine to alias-tracking later.
- **Finalizer timing shifts.** Elision moves the instant a count reaches zero (a borrowed argument
  now dies at the caller's scope end rather than inside the callee). Pin the semantics: a finalizer
  runs no later than the end of the owning scope, and no elision may extend a value's life past what
  the unoptimized program would observe at scope ends. Record this in the language docs when the
  surface stabilizes.
- **Callee-side skipping is per variable, all paths.** Param drops appear on every return path plus
  the fall-through. Borrowed mode skips all of them, the opposite polarity of the caller-side
  per-site retain rule. Cheap, since the mode is per parameter.
- **The two-sided contract is the sharpest risk.** Caller and callee must agree on every parameter's
  mode. One summary map drives both sides in one compilation, and `--rc-report` should print each
  function's modes so tests can pin them (the same oracle pattern the move elision used).
- **Separate compilation later.** Bytecode-level linking (IMPORT.md) must serialize summaries into
  the module format, or boundaries fall back to all-Owned. Whole-program holds today. The fuller
  melding is its own section below.
- **Multicore later.** A borrow is valid only within the frame-synchronous world. Cross-core sends
  are moves of `Owned<T>` (DESIGN_NOTES), and a send is an escape, so the models compose.
- **Closures later.** If first-class functions ever land, a capture is an escape. The static call
  graph assumption is load-bearing and must be revisited then.
- **Testing oracle.** The decisive equivalence test is residual matching: `allocations + incref -
  decref` on the optimized build must equal the unoptimized build for the same program (residuals are
  compared rather than required to be zero because top-level values are reclaimed by VM teardown
  rather than dropped). Plus the leak suite, byte-identical goldens in both fold modes, and pinned
  per-mode tests: a read-only param is Borrowed, a stored or returned or reassigned param is Owned, a
  spawn target is all-Owned.

## Dynamic loading and module boundaries (how elision melds with IMPORT.md)

Dynamically loaded bytecode modules (load-time linking, hot reload) break the whole-program
assumption, and the melding is three layers, from safest to most optimized:

1. **The hard border.** Module-boundary calls use the fixed callee-owns convention, always. Inside a
   module, full elision applies and is invisible from outside, so each side is correct regardless of
   what the other side does. This is the safest assumption made structural rather than assumed, and
   it makes hot reload safe by construction: a reloaded module can change its internals freely while
   its exports keep the fixed convention. No metadata is needed for correctness.
2. **Move elision needs nothing.** It is caller-local against the universal callee-owns convention,
   so it survives dynamic loading and reload untouched.
3. **Metadata as the opt-in optimization layer.** Cross-border borrows need to know the other side,
   so per-function parameter-mode summaries ship in the bytecode module format
   (BYTECODE_FILE_FORMAT.md) as a versioned ABI section. The safe realization: an exported function
   carries two entry points, the conventional one and a borrowed-convention fast path, and the
   load-time linker binds a caller to the fast path only when the summaries verify. A reload whose
   summaries changed re-binds affected callers to the conventional entry. A mismatch therefore costs
   performance, never correctness, which extends the oracle-not-gate rule to the linker.

## Order of execution

1. **Summaries plus report, no codegen change. DONE.** `analyze_param_modes` computes per-function
   parameter modes with the escape fixpoint (seeds from returns, stores, reassignment, aliasing,
   spawn capture, and an exhaustive per-builtin escape table with no wildcard, so a new builtin
   forces a decision rather than silently reading as read-only). `--rc-report` prints every
   function's modes, and eight tests pin the classification per category (read-only borrowed,
   returned owned, field-stored owned, reassigned owned, list-pushed owned beside buf-pushed
   borrowed, transitive escape and transitive borrow, recursion staying borrowed, spawn target
   owned). First measurement on the http hello server: 61 of 83 reference parameters are borrowable,
   including the whole parse path (`self` receivers, `Connection.write` data, `Request.header`
   name), while `unwrap_or`'s fallback correctly stays owned since it can be returned.
2. **Flip codegen on both sides. DONE.** One summary map computed in `lower_program` drives both
   sides, so the two-sided contract is agreed by construction: the caller skips the retain into a
   Borrowed position and keeps its own drop, the callee skips the drop of a Borrowed parameter, and
   Borrowed positions leave the move-candidate set (with the current function's own Borrowed
   parameters excluded from candidacy defensively, though the fixpoint already forces anything they
   alias, spawn, or hand to an Owned position to be Owned). Measured per http request: incref 102 to
   81 to 43 across no-elision, move-elision, and borrow-elision builds, decref 172 to 151 to 113,
   and the per-request residual `allocations + incref - decref` is identical between the move and
   borrow builds at 23.70, so the balance is preserved. All suites and goldens green in both fold
   modes. One pinned test changed as intended: a value passed to two read-only callees now finalizes
   at the owner's scope end rather than at the consuming call, the documented borrow timing.
3. **Refine.** Alias-aware escape inside callees, a task-entry wrapper so spawn targets can borrow,
   dominance-based move elision, return-value moves, and the orphan-temp direct free that attacks
   the per-request allocation count. Added by the report unification below: a variable local to a
   function with a return carries two drops (the return-path drop plus the unreachable fall-through
   drop), so the single-drop guard blocks every function-local move today, and moves fire only for
   temporaries and top-level bindings. The dominance refinement, or dead fall-through drop
   elimination, unlocks the function-local class.

## Step 2 review outcomes

Four parallel reviews cleared the flip. The soundness review proved residual equivalence per
consumer surface against the pre-flip build (including a borrowed value surviving a mid-call
green-thread suspension) and traced the one behavioral divergence: an explicit `r.delete()` call,
where the old build silently leaked and the new build frees correctly but runs the finalizer body
twice, recorded as the Bug 16 decision in KNOWN_BUGS. The adversarial review reproduced no
miscompile across escape laundering, payload extraction, spawn tricks, deep chains, and split
generic instantiations, and found pre-existing Bug 15 (a function referencing a top-level binding
segfaults). The efficiency review measured the analyses at about 3.5 percent of compile time with
an explicit do-not-optimize list, whose quadratic entries expire if inlining grows body sizes past
tens of thousands of instructions (INLINING.md). The simplification review's findings were applied:
the report now consumes the same `elidable_moves` and parameter modes codegen uses, so it counts
what is actually emitted and elided and cannot drift (the drift it caught was real, the old report
claimed 78 movable where codegen elided 35, and the truthful http numbers are 35 moves plus 46
borrowed call positions), plus the stranded doc comments, the deduplicated dependency edges, and
the shared `borrowed_param_ids` helper.
