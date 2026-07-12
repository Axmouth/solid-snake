# Known critical bugs

Two correctness bugs in the compiler's reference counting, both surfaced while writing a string
library for the web-server target. They are the reason the in-language string library (`str_to_int`,
`starts_with`, `split`, and so `read_int`'s migration) is not yet in the prelude: realistic string
functions hit these. Both are RC bugs tied to control flow, and both should be fixed before the
standard library grows further. Each has an `#[ignore]`d reproduction test in
`bytecode_gen.rs` (`bug_early_return_ref_params`, `bug_complex_fn_leaks_iterators`) that will pass
once fixed.

## Bug 1: an early `return` with two or more reference parameters corrupts a parameter

A function that returns early from inside a conditional, and has two or more reference-typed
parameters, corrupts a parameter used on another return path. It is a use-after-free (a trap), not a
leak.

```
fn m(s: String, p: String) -> Int:
    if len(s) > 100:      # branch not taken
        return 1
    return len(s) + len(p)   # traps: NullPointerException

print(m("hi", "yo"))
```

Characterized:
- One reference parameter works. Two or more is required to trigger it.
- A function with no early return works (a single trailing `return` is fine).
- The early-return branch need not be taken; a constant-false condition still triggers it.

Likely cause: register allocation or liveness treats a parameter as dead after the early-return
branch and reuses its register, so a later use reads a freed or clobbered value. Related to the
deferred CFG-based drop-insertion work in `LOWERING.md`. Workaround until fixed: write such functions
single-return, assigning a result variable and returning it once.

## Bug 2 (FIXED): a complex function body leaked reference-counted objects in unrelated code

Root cause found and fixed: the spill-table decision used the whole program's variable count, not each
function's own. Once the program had more than the register threshold (~117) of variables in total,
every function looked large enough to spill, so every call allocated a spill table. Spill tables are
allocated per call and not freed on return, so this leaked on every call, showing up as unrelated
iterators never being freed. `var_count` is now computed per function (`function_var_count`), so a
function that does not need to spill allocates no table. The regression test is
`complex_fn_does_not_leak_iterators_elsewhere`.

Residual (rare, still open): a function that genuinely has more than ~117 distinct variables does
allocate a spill table, and that table is still not freed on return, so it leaks per call. Fixing it
means freeing the spill table in the function epilogue (or allocating it lazily on the first real
spill). Rare in practice, tracked here.

Original description follows.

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
