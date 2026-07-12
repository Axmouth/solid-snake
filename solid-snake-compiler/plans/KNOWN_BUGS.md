# Known critical bugs

Two correctness bugs in the compiler's reference counting, both surfaced while writing a string
library for the web-server target, both now fixed. They were RC bugs tied to control flow. Each has a
regression test in `bytecode_gen.rs`.

## Bug 1 (FIXED): an early `return` with two or more reference parameters corrupts a parameter

A function that returned early from inside a conditional, and had two or more reference-typed
parameters, corrupted a parameter used on another return path. It was a use-after-free (a trap), not
a leak.

```
fn m(s: String, p: String) -> Int:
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

## Spilling (FIXED): real spill/reload with eviction

Fixing the leak surfaced that spilling did not work at all: a function with more live variables than
usable registers failed to compile with "Not enough scratch registers to restore spilled var".
Reading a spilled variable restored it into a scratch register and parked it there permanently until
the variable was freed, so a handful of simultaneously-live spilled variables exhausted the scratch
registers. No genuinely-spilling function could compile.

Fixed by replacing that with proper spill/reload in `RegisterAllocator`. Each variable has a
permanent home slot in the spill table, assigned on first eviction. `get_var_register` always returns
a usable register: if none is free it evicts an unpinned register-resident variable, writing its
value to its home slot, and reuses that register. A variable read after eviction is reloaded from its
slot. Operands handed out for the statement being lowered are pinned so eviction cannot reclaim them
mid-instruction; pins clear between statements (the IR is flattened, so each statement touches only a
few registers, far below the usable count). Scratch registers are now used only transiently for the
slot-offset immediate and returned immediately. The spill table is still freed on every return path
(above). One operand-order bug fixed along the way: the eviction store is
`StoreIndirectWithOffsetU64(section, value, offset)`, not value-first. Tests:
`spilling_function_computes_correctly` and `spilling_function_with_reference_local_does_not_leak`
(the latter confirms an evicted reference is still released at scope end).

Remaining limit: a single statement that needs more simultaneous live registers than exist reports
"expression needs more simultaneous registers than are available". Only a hand-written expression
with ~100+ operands at once would hit it (calls are capped at 3 args), so it is not reachable from
normal code.

Original Bug 2 description follows.

## Bug 2 (original): a complex function body leaks reference-counted objects in unrelated code

A function whose body nests conditionals around a loop-local declaration causes reference-counted
objects elsewhere in the program to leak, even when that function is never called. In the repro, a
`str_to_int`-style function in the prelude makes an unrelated `for` loop's iterators leak (the heap
grows without bound instead of staying flat).

```
# This function is never called, yet its presence makes the loop below leak its iterators.
fn parse(s: String) -> Int:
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
- A trivial body (`return 0`) does not trigger it; a simple single loop without nested conditionals
  or a loop-local declaration does not either. The combination does.
- The function need not be called, so this is compile-time cross-contamination: lowering the complex
  function mutates state that changes another function's reference-counting code. The suspects are the
  dead-code-elimination live-set, the variable-id counter, or register allocation not being isolated
  per function. The elided drops match "iterators not freed."

## Related, lower severity

- Error messages need a dedicated quality pass so they are maximally helpful (specific, well-spanned,
  actionable). Some internal-compiler-error messages are terse. Tracked separately.
- `and`/`or`, `>=`, `<=`, and `!=` were missing from codegen and have been wired up; they were found
  the same way. Worth auditing the operator matrix for any remaining gaps.
