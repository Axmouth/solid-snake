# Known critical bugs

Correctness bugs in the compiler's reference counting and lowering. Fixed entries each have a
regression test in `bytecode_gen.rs`. Open entries are marked.

## Bug 9 (FIXED): bare identifier statements were silently discarded, even undefined ones

A line consisting of identifiers (`derp derp derp`, or a single `nonexistent_variable`) compiles
without any diagnostic and generates nothing, in user code and in the prelude alike. Two holes
compound: the statement parser accepts several expressions on one line without requiring a
statement boundary between them, and an expression statement referencing an undefined name is
never checked, so a typo of a function call (`cleanup` instead of `cleanup()`) or a stray pasted
line disappears silently instead of erroring. Found while hunting misattribution specimens for
the module design: a garbage line injected into a prelude function body changed nothing at all,
which is how the hunt noticed. Fixed with the two rules the bug wanted: expression
statements (and `let`, assignments, `return`) must end at a statement boundary, where a
statement whose trailing expression is block-shaped (a `match` with indented arms) counts its
consumed dedent as the boundary, and every expression statement now lowers through the ordinary
flatten path with its result discarded, so undefined names and type faults surface exactly as
they would in any other position. Regression tests `statements_require_their_own_line` and
`bare_expression_statements_are_checked_not_dropped`.

## Bug 11 (FIXED): `list(arr)` shared the source array as its backing, so a grow freed it

`list(arr)` installs the source array itself as the new list's backing (the `list()` lowering in
`intermediate_pass1.rs` passes `arr_var` as the `GROWABLE_BACKING_OFFSET` field, and `StructNew`
retains it, so the array has refcount 2: the `arr` local and the list). Pushing past capacity
reaches `growable_reserve`, which frees the old backing unconditionally on grow (sound only when
the backing is solely owned). So a still-live user array is freed out from under its own binding.
Runtime repro:

```
let arr = [1, 2, 3]
let xs = list(arr)
push(xs, 4)                 # grows, frees arr's storage
let s = "AAAAAAAA" + "BBBBBBBB"   # reuses the freed section
print(arr[0])              # prints 0x4141414141414141, reading foreign bytes
```

Without the intervening allocation it traps immediately (NullPointerException on `arr[0]`), and
`arr` going out of scope double-releases the reused section. Pre-existing: the old `list_push`
grow path had the same unconditional free; the growable-buffer arc did not introduce it but its
shared `growable_reserve` now documents the sole-ownership precondition this violates. The buffer
is immune (its backing is created inside `buf_new` and never escapes). Fix: `list(arr)` must copy
the array into a fresh, uniquely owned backing (retaining reference elements so both the array and
the list own their references), rather than sharing the array. Found by the arc 1a adversarial
review.

## Bug 12 (FIXED): intrinsic-builtin call arguments were not type-checked

An `@intrinsic.builtin` binding checked only arity, never parameter types, so an ill-typed call to
a prelude intrinsic compiled and reached the VM. `buf_push(b, 42)` (declared `buf_push(b: StrBuf,
s: String)`) compiled and trapped with NullPointerException, and worse, an `Int` that happens to
alias a live heap section index made the builtin read that section as a string and copy foreign
bytes, silent type confusion with no trap.

Fixed by recording each intrinsic's declared parameter types when the binding is resolved
(intrinsics are never generic, so the types are concrete) and flattening each call argument with
its declared parameter type as the hint, at both the value-returning and effect-only call sites.
The existing hint enforcement then reports a mismatch as a descriptive, well-spanned type error
before codegen. An adversarial review confirmed no bypass path, that the name key matches every
prelude intrinsic (including the `__`-prefixed ones), and that no valid call is rejected.

There is no implicit numeric coercion in this language, so an intrinsic float parameter given an
integer literal (`float_to_str(42)`) is now a type error rather than a garbage read, the same as
`let x: Float = 42` everywhere else. That is a correctness improvement, not an over-rejection.

Honest limit: an argument whose static type stays indeterminate has no declared mismatch to catch,
so it is still coerced and can reach the VM ill-typed. The only source is a call to a function
declared without a return-type annotation (its inferred return is indeterminate). This is the same
loose typing the dedicated paths had, narrowed here rather than fully closed. Found by the arc 1a
adversarial review, reconfirmed as the residual channel by the arc 1b and Bug 12 reviews.

## Bug 15 (OPEN, serious): a function referencing a top-level `let` variable segfaults

A top-level binding used inside a function compiles without diagnostics and then faults at runtime:

    let g: List[Int] = list()
    def add(x: Int) -> Int:
        push(g, x)
        return len(g)
    let n = add(5)

runs to `VM error: SegmentationFault`. Top-level `let` bindings live in main's frame, a function
body runs in its own frame, and nothing bridges the two, so the function reads a register that
holds unrelated data. Either module-level bindings should be real globals reachable from functions
(the global-cell machinery the prelude scheduler uses exists but is not wired to user bindings), or
capturing a top-level binding in a function should be a descriptive compile error until they are.
Silent wrong-frame access is the worst of the options. Found pre-existing by the borrow-elision
adversarial review (identical on builds with and without elision).

## Bug 16 (OPEN, decision): calling a `Delete` finalizer directly runs its body twice

`r.delete()` called explicitly runs the finalizer body at the call, and the runtime runs it again
when the reference count reaches zero. Before borrow elision the explicit call instead leaked the
object silently (the caller's argument retain was never balanced, so the count never reached zero
and the runtime finalize never happened), which was also wrong. Borrow elision balanced the books
(the finalizer's `self` classifies Borrowed, the caller keeps ownership) and the object is now
correctly freed, exposing the double-run. No memory unsafety either way, the second run executes on
a still-valid object before the free, but a resource finalizer running twice is a hazard (a double
close). Decision needed: forbid calling a finalizer directly (a descriptive compile error, the
lifecycle hook is the runtime's to invoke), or mark the object finalized at the explicit call so
the runtime skips its run, or pin the double-run as documented behavior. The compile-error option
is the cheapest reliable answer. Found by the borrow-elision soundness review, which traced both
builds' counts.

## Bug 14 (FIXED): `continue` and `break` skipped drops of references created in the loop body

A `continue` inside a `while` jumped to the next iteration without releasing reference-typed values
created earlier in that iteration's body, so each continued iteration leaked them (a finalizer-bearing
resource created before the `continue` never ran its finalizer on the continued path). `break` had
the same defect on the loop-exit path. The normal fall-through end of the body dropped them
correctly, so this was drop placement on the jump paths, the same family as the early-return drops.
Pre-existing, found by the reference-count elision adversarial review by differential comparison
against the pre-elision build (both leaked identically, so the elision was unrelated).

Fixed by `loop_exit_drops`: the loop lowering tracks the innermost loop's body scope alongside its
labels, and `break` and `continue` walk the scope chain from the statement's scope up to and
including that body scope, releasing every reference-typed variable declared before the statement,
then jump. Disjoint from the fall-through path, whose scope-end drops the jump never reaches, so no
double release. Pinned by finalizer-oracle tests for both statements, and the extra drop on the jump
path also disqualifies affected variables from move elision through the existing single-drop guard,
so the two features compose conservatively.

## Bug 13 (FIXED): a block match-arm in value position yielded the wrong value

Three distinct issues surfaced together while prototyping a lisp interpreter. Their status differs:

1. **The lowering defect (FIXED).** A `match` used as an expression (`return match e: ...` or `let
   x = match e: ...`) whose arm is a multi-statement block yields the arm's second-to-last value,
   silently ignoring the trailing expression. `case A: let z = 5; z + 100` yields `5`, not `105`.
   Single-expression arms are correct, so it is specific to block arms. Silent wrong answer, the
   dangerous kind. An attempted fix (split the block, lower the leading statements for effect, then
   flatten the trailing expression into the match target only in value position, distinguished by a
   `value_position` flag threaded into `lower_match`) fixed the simple cases and passed the whole
   suite, but introduced a register-allocation regression: when a **leading statement references a
   match payload binding** (`case C(r): let a = 3 * r * r; a`), the binding reads as garbage, so the
   result is wrong in a new way. The attempt was reverted. The real cause, found with the
   `--explain` aligned source-to-IR view: `create_scopes_map_ast` appends the block's scope-end
   drops at its end (marked with statement id `usize::MAX`), which freed the block's locals before
   the trailing expression read them. Fixed by splitting that trailing drop batch off and emitting
   it after the value expression is flattened into the match target. Regression tests
   `expression_match_block_arm_yields_trailing_value` and
   `expression_match_block_arm_reference_result_does_not_leak`.
2. **Expression statements could not start with a literal (FIXED).** A statement whose first token
   was a string, number, `true`/`false`, `(`, `[`, `-`, or `not` failed to parse (only an
   identifier or a keyword reached expression parsing). This is why a block arm value like `case
   Ok(n): "got " + str(n)` would not even parse. Fixed: those tokens now route to
   `parse_expr_or_assignment` in `parse_statement`.
3. **`if`/`else` is not an expression (a language decision, not a bug).** `let x = if c: 1 else: 2`
   is a compile error, and an `if` as a match-arm value fails. Whether `if` becomes an expression is
   tracked in `plans/SYNTAX_POLISH.md`. Python-flavored languages often keep `if` a statement.

Workaround for issue 1 until fixed: use `match` as a statement with an explicit `return` in each
arm rather than as an expression with multi-statement arms. The lisp interpreter is written this
way and is unaffected.

## Bug 10 (FIXED): type-mismatch diagnostics swapped expected and actual

`let oops: Int = "text"` reported "Expected 'String', but got 'Int'", backwards: the declaration
expects Int and got a String. Noticed while verifying diagnostic attribution. The swap was at
construction inside `try_apply_type_hint`, whose convention everywhere is `self` as the declared
or established type and the argument as the incoming one (success returns the incoming type);
its two error sites passed them reversed. Regression test
`type_mismatch_reports_declared_as_expected`.

## Bug 8 (FIXED): a comment opening a block body failed the parse

Any block whose first body line was a whole-line comment failed with "expected indent, found
newline". The preprocessor measures indentation from the first code line, so the comment's tokens
(comment, newline) sit before the block's `Indent`, and the token stream's single-comment skip
landed the indent expectation on the newline. Worse than the error itself: the prelude parser
dropped parse errors and returned partial nodes, so one comment misplaced in the prelude surfaced
as dozens of nonsense downstream errors (duplicate method definitions, core functions undefined),
which misdirected debugging for a whole session. Fix: `skip_comment_lines` on the token stream
steps over whole comment lines (one or many) before every indent expectation. Regression test
`comment_lines_may_open_a_block_body`. The remaining sharp edge (the prelude silently tolerating
its own parse errors) is closed too: `prelude_ast` now fails the compile with one internal error
naming the first prelude parse error by line, never partial inclusion.

## Bug 7 (FIXED): constant folding carried stale constants across control-flow merges

A constant-initialized variable reassigned inside an `if` and then consumed by a foldable
expression after the merge folded against the initializer, the untaken path's value.
`path = parts[1]` inside an if, followed by `"served " + path`, compiled to `"served ?"` under
folding and worked under `--no-opt`. Found live: the poll server answered every request with
`served ?`.

Root cause: folding runs during the linear walk over flattened IR with no branch awareness, and
nothing killed a variable's tracked constant when a branch assigned it a runtime value. Fix, at the
same altitude rather than a premature flow analysis: a non-constant assignment now clears its
destination's tracked constant, and every label (a control-flow merge point in the flat IR) clears
the whole map, since any constant carried across a merge may describe a path not taken.
Straight-line folding, the case that pays, is untouched. Regression tests
`conditionally_reassigned_constant_does_not_fold_stale` and
`if_else_assigned_constant_after_merge_is_sound`. The real fix for folding through branches is the
flow-sensitive pass the refined-types assessment describes.

## Bug 5 (FIXED): assignments in match arms inside loops were invisible to constant folding

A variable read by a loop condition and assigned inside a match arm within that loop never
registered as a loop write, so constant folding treated the condition as its initial constant and
compiled an infinite loop. `while not done:` with `done = true` inside a `case` arm hung forever
under folding and behaved correctly under `--no-opt`, which is what exposed it.

Root cause: the loop context (`repeated`) threads through `create_scopes_map_ast` as a parameter,
but match arms are lowered through expression flattening, which cannot receive it, and the arm
lowering hardcoded `None`. Fix: the context now mirrors the innermost loop id
(`current_repeat`, saved and restored around each scope walk), and arm lowering inherits it.
Regression test `loop_condition_written_in_match_arm_terminates`.

## Bug 6 (FIXED): reference-typed locals leaked on every `return`

Return paths released reference-typed *parameters* but never locals: the scope-end drops land
textually after the `return` and never run, and the return-path releasing only walked the function
scope, where just the parameters live. Any function holding a reference local at a `return` leaked
it once per call. Exposed by `File.read` returning `Ok(data)` while holding the chunk string, at
two leaks per `read_file` call.

Fix: `return_param_drops` walks the scope chain from the return's scope up to the function scope,
releasing initialized reference locals along the way. A local declared textually after the return
is skipped (`declared_at` in statement order): it is not initialized on this path, or in a loop was
already released when the scope last closed, and releasing it would corrupt the count. The returned
value stays skipped, since returning transfers ownership. Regression coverage rides
`repeated_file_reads_do_not_leak` plus the existing early-return tests.

Related, found in the same build: statement calls to functions that return nothing (`f.close()`,
`wait_ready(h)`) left an unresolved throwaway destination and failed to compile. The destination is
now pinned to Int, which nothing reads and which emits no release. Test
`void_function_call_as_statement`.

## Bug 3 (FIXED): reassigning a string (or collection) from itself corrupted it, and leaked

`s = s + "x"` produced a string of the right length whose old bytes were NUL, and the old string was
never released. Same for the operand on either side (`s = "x" + s`), and for any reassignment of a
string, array, list, or map variable the old value leaked. Constant folding masked it at top level
(the whole expression folded away), so it surfaced inside a `while` loop, found by converting the
oldest sample program in the repo.

Root cause: the assignment lowering's safe path (evaluate the right side into a temp, release the old
value, move the temp in) was gated on `IntermediateType::Custom`, so it only covered structs and
enums. Strings and collections fell through to the direct path, which lowers the right side straight
into the target's register: the concat's `Allocate` clobbered the register still holding its own
operand, and the copy then read the fresh zeroed section. The missing release was the same gate.

Fix: the gate now uses the shared `layout::is_reference` predicate (struct, enum, string, array,
list, map), so every reference-typed reassignment goes through the temp-then-release path. Regression
tests `string_reassign_reads_its_own_old_value`, `string_reassign_accumulates_in_loop`,
`rc_releases_reassigned_list`.

## Bug 1 (FIXED): an early `return` with two or more reference parameters corrupts a parameter

A function that returned early from inside a conditional, and had two or more reference-typed
parameters, corrupted a parameter used on another return path. It was a use-after-free (a trap), not
a leak.

```
def m(s: String, p: String) -> Int:
    if len(s) > 100:      # branch not taken
        return 1
    return len(s) + len(p)   # trapped: NullPointerException
```

Root cause: register allocation is a single linear pass over already-flattened IR, but the IR is
branchy. A `Drop` is emitted on every path a variable can die on, so the early-return branch drops
both reference params, and the linear allocator freed those registers into the fall-through branch,
where the params are still live. Fresh temporaries on that path then reused the registers and
clobbered the params. Fixed in `lower_body`: a register is freed only at a variable's final `Drop` in
linear order. Earlier drops still emit `DecRef` (each path must decrement the refcount) but keep the
register reserved. Regression tests `early_return_with_ref_params_keeps_params_live` and
`early_return_ref_params_do_not_leak`.

## Bug 2 (FIXED): a complex function body leaked reference-counted objects in unrelated code

Root cause found and fixed: the spill-table decision used the whole program's variable count, not each
function's own. Once the program had more than the register threshold (~117) of variables in total,
every function looked large enough to spill, so every call allocated a spill table. Spill tables are
allocated per call and not freed on return, so this leaked on every call, showing up as unrelated
iterators never being freed. `var_count` is now computed per function (`function_var_count`), so a
function that does not need to spill allocates no table. The regression test is
`complex_fn_does_not_leak_iterators_elsewhere`.

Residual leak (FIXED): a function that genuinely has more than ~117 distinct variables allocates a
spill table, and that table used to leak because it was never freed on return. The epilogue now emits
`Deallocate` for the spill-table register on every return path (the in-body returns and the
fall-through), gated on the same `frame_spills` predicate that decides whether to allocate one, so a
table is freed if and only if it was allocated. The return value is already in R0 before the free, so
reclaiming the table register does not touch it. Tests: `non_spilling_function_emits_no_spill_table_free`
and `frame_spills_boundary`.

## Spilling (FIXED): static partition (branch-safe)

Fixing the leak surfaced that spilling did not work at all: a function with more live variables than
usable registers failed to compile ("Not enough scratch registers to restore spilled var"), because
reading a spilled variable parked it in a scratch register permanently. A first rewrite added
reactive eviction (evict a victim to its slot when no register is free, reload on next use). That
compiled and ran straight-line code, but **corrupted values across branches**: the eviction is a pair
of a runtime store on one path and a compile-time "this variable now lives in its slot" state update
that leaks linearly into the sibling path. When the storing path is not taken, the sibling reloads a
slot that was never written. This is the same shape as Bug 1: allocator state that changes at a branch
is unsound because linear order is not execution order.

The sound fix is a **static partition**, decided up front by `RegisterAllocator::plan` and never
changed, so a variable's location cannot differ between paths:

- If a function has more distinct variables than register-resident capacity (usable registers minus a
  small working set), the least-accessed variables (a use-count victim policy) become
  memory-resident, each with a fixed spill-table slot. The rest stay register-resident with the
  existing dynamic allocation and last-drop reuse.
- A register-resident variable uses its register directly. A memory-resident variable is loaded into a
  working register before each use and stored back after each def, always to the same slot. Between
  statements every memory-resident variable rests in its slot, so all paths agree on where it lives.
- Working registers are the top few of the usable range, taken transiently within one statement
  (which is branch-free, the IR being flattened) and returned at the statement boundary. Element
  loops release per iteration so wide literals do not exhaust them.
- The spill table is freed on every return path (above), sized to the memory-resident count.

One operand-order bug fixed along the way: the slot store is
`StoreIndirectWithOffsetU64(section, value, offset)`, not value-first. Tests:
`spilling_function_computes_correctly`, `spilling_across_a_branch_is_correct`,
`spilling_function_with_reference_local_does_not_leak`, `planning_spills_only_past_capacity`.

Victim selection weights each access by loop depth (`loop_depths`, detecting back-edges in the flat
IR), so a variable used inside a loop counts far more than one used once on a straight line and
resists spilling, avoiding a load/store every iteration. Test `loop_weighting_keeps_a_loop_variable_in_registers`.

Remaining tradeoff: spilling functions give up dynamic register reuse among the memory-resident set,
and victim selection is still a static heuristic rather than true live-range analysis. Both only
affect functions with more than ~109 distinct variables. A single statement needing more simultaneous
working registers than exist reports "statement needs more working registers than are available".
Only a hand-written literal with many memory-resident operands at once could reach it.

Original Bug 2 description follows.

## Bug 2 (original): a complex function body leaks reference-counted objects in unrelated code

A function whose body nests conditionals around a loop-local declaration causes reference-counted
objects elsewhere in the program to leak, even when that function is never called. In the repro, a
`str_to_int`-style function in the prelude makes an unrelated `for` loop's iterators leak (the heap
grows without bound instead of staying flat).

```
# This function is never called, yet its presence makes the loop below leak its iterators.
def parse(s: String) -> Int:
    let result = 0
    let i = 0
    while i < len(s):
        let b = byte_at(s, i)     # a loop-local declaration
        if b > 47:
            if b < 58:            # nested conditionals
                result = result * 10 + b - 48
        i = i + 1
    return result

let n = 0
while n < 30:
    for i in range(3):
        n = n + 1
# heap has ~90 live sections here instead of a handful: the Range iterators were not freed
```

Characterized:
- A trivial body (`return 0`) does not trigger it. A simple single loop without nested conditionals
  or a loop-local declaration does not either. The combination does.
- The function need not be called, so this is compile-time cross-contamination: lowering the complex
  function mutates state that changes another function's reference-counting code. The suspects are the
  dead-code-elimination live-set, the variable-id counter, or register allocation not being isolated
  per function. The elided drops match "iterators not freed."

## Related, lower severity

- Error messages need a dedicated quality pass so they are maximally helpful (specific, well-spanned,
  actionable). Some internal-compiler-error messages are terse. Tracked separately.
- `and`/`or`, `>=`, `<=`, and `!=` were missing from codegen and have been wired up. They were found
  the same way. Worth auditing the operator matrix for any remaining gaps.
