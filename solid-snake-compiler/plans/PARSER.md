# Parser Refactor Plan

**Status:** design spec for refactoring the compiler's parser. This is a **refactor, not a
restart** — most of the foundation already exists and the 153 passing parser tests are the
safety net. Companion to the VM plans under `../../solid-snake-vm/plans/`.

## Goals

1. **Modularity via composable combinators** — small reusable helpers (`delimited`, `sep_by`,
   `many`, `optional`, `alt`) that build up parsers like `parse_type`, `parse_block`, etc.
2. **Iterative expression parsing** — replace the per-precedence function chain with one
   Pratt/shunting-yard loop driven by a precedence table; recursion-free (overflow-safe) for
   the deepest-nesting part of real code.
3. **One error-handling convention** — `PResult<T>` + `?` everywhere; recovery at statement
   boundaries via `ctx`.
4. **Keep the good parts** — `TokenStream`, `Spanned<Token>`, lexer/offside handling, spans,
   ariadne diagnostics. Do not regress diagnostics quality.

## Guiding principle: non-self, non-instance functions

Combinators are **free functions** — **non-`self`, non-instance**, called directly — *not* methods
on structs and *not* structs carrying fields. They are not "pure" (they advance the cursor and
record errors), but they hold **no per-combinator state**: all state lives in the
`&mut TokenStream` and `&mut ParseContext` passed in. A combinator is data-in / result-out over
shared mutable stream+ctx, nothing more.

A parser is any function with this shape (the canonical signature):

```rust
pub type PResult<T> = Result<T, ParseError>;

// A parser is just a function. Keep `Parser` as a thin trait alias + blanket impl so
// functions are first-class AND a struct may opt in later if it ever wants named config.
pub trait Parser<'a, T> {
    fn run(&self, s: &mut TokenStream<'a>, ctx: &mut ParseContext) -> PResult<T>;
}
impl<'a, T, F> Parser<'a, T> for F
where
    F: Fn(&mut TokenStream<'a>, &mut ParseContext) -> PResult<T>,
{
    fn run(&self, s: &mut TokenStream<'a>, ctx: &mut ParseContext) -> PResult<T> { self(s, ctx) }
}
```

**Why free functions over structs** (decided):

- No boxing, no return-position `impl Trait` lifetime fights, no struct boilerplate.
- Recursion is trivial: pass `parse_expr` (a `fn`) directly as an argument — no `Box<dyn>`.
- The blanket impl makes functions first-class; structs remain possible but unnecessary.
- Note: the dynamic-dispatch cost that mattered in the VM hot loop is **irrelevant here** —
  the parser runs once at compile time. We optimize for readability, not per-call speed.

**The one ergonomic cost:** a sub-parser that needs fixed params is wrapped in a closure at the
call site, e.g. `sep_by(|s, ctx| delimited(LBracket, parse_expr, RBracket, s, ctx), Comma)`.
Closures pass as generic `impl Fn` — still no boxing. Minor, and localized.

Eager evaluation: combinators take `(stream, ctx)` and run immediately; composition is nested
function calls, not building a deferred grammar value.

## Current state — reuse vs. build

| Piece | Status | Action |
|---|---|---|
| `Token`, `Spanned<Token>` (`lexer/token.rs`) | ✅ exists | keep |
| `TokenStream` + `next/peek/expect/save/restore/at_end` (`parser/mod.rs`) | ✅ exists | keep |
| Offside rule (Indent/Dedent/Newline in lexer) | ✅ exists | keep |
| `ParseContext` (errors, `statement_id`) | ✅ exists | add `depth` (guard) + `last_open_paren: Option<Span>` |
| `Parser` trait | ⚠️ exists, **unused, ctx-less** | replace with the blanket-impl alias above |
| Precedence-climbing chain (`parse_logical_or → … → parse_mul_div`) | ✅ works | **replace** with table + iterative loop |
| `BinaryOp::precedence()` + precedence table | ❌ missing | **build** (the core new piece) |
| Combinator toolkit (`delimited`/`sep_by`/`many`/`optional`/`alt`) | ❌ missing | **build** (small) |
| Postfix expressions (call/index/member) | ❌ missing | **build** (grammar gap, see `TODO.md`) |
| `typing.rs` error style (`passret!`/`passcont!` + `Indeterminate` sentinel) | ⚠️ outlier | **migrate** to `PResult` + `?` |

## Combinator toolkit (stateless free functions)

```rust
// Run inner between two tokens (tracks open/close spans for diagnostics).
fn delimited<'a, T>(
    open: Token, inner: impl Fn(&mut TokenStream<'a>, &mut ParseContext) -> PResult<T>, close: Token,
    s: &mut TokenStream<'a>, ctx: &mut ParseContext,
) -> PResult<T>;

fn sep_by<'a, T>(item: impl Fn(...) -> PResult<T>, sep: Token, s, ctx) -> PResult<Vec<T>>;
fn many<'a, T>(item: impl Fn(...) -> PResult<T>, s, ctx) -> PResult<Vec<T>>;       // zero or more
fn optional<'a, T>(p: impl Fn(...) -> PResult<T>, s, ctx) -> PResult<Option<T>>;   // uses save/restore
fn alt<'a, T>(branches: &[&dyn Fn(...) -> PResult<T>], s, ctx) -> PResult<T>;      // first that matches
```

`parse_binary_chain` (already in `expression.rs`) is the existing proof this pattern works;
generalize it into this set. Structural rules (params, blocks, type args, enum bodies) are
expressed by composing these.

## Expression parsing: iterative (shunting-yard → AST)

Replace the function chain with one loop and a precedence table. Recursion-free, including parens.

```rust
impl BinaryOp {
    fn precedence(self) -> u8 {
        match self { Or=>1, And=>2, EqEq|NotEq=>3, Lt|Lte|Gt|Gte=>4, Plus|Minus=>5, Star|Slash|Percent=>6 }
    }
}

// two explicit stacks
operands: Vec<Expr>
ops:      Vec<OpFrame>   // binary op + span + precedence, or a `(` marker

loop {
    // 1. prefix unary(s): while peek is `-`/`not`, collect (with spans)
    // 2. primary: int/float/bool/string/ident, or `(` -> push paren marker, restart at step 1
    // 3. postfix loop: `(` call-args, `[` index, `.` member  (binds tightest)
    // 4. apply collected prefix unaries (reverse order) -> push to `operands`
    match peek_binary_op() {
        Some((op, prec)) => { while ops.top_is_binary_with_prec_ge(prec) { fold(); } ops.push(op); consume(); }
        None             => { while ops.has_binary() { fold(); } break; }   // `)` folds to its marker
    }
}
// fold(): pop op + 2 operands -> Expr::bin_op(...)
```

- Precedence/associativity live in the table — adding an operator is a table row, not a function.
- Parens: `(` pushes a marker; `)` folds until the marker — no recursion.
- Unary handled in the prefix step; postfix in step 3 (tighter than prefix).
- **Keep this as a dedicated hand-written loop, not a combinator** — precedence is the one thing
  combinator libraries handle awkwardly.

## Structural grammar: recursive + a documented nesting limit (do NOT rewrite iteratively)

Statements/blocks/types stay recursive — clean and good for spans/diagnostics. Converting them to
an explicit pushdown automaton is the "mega hard," low-value part and would hurt error messages.

Instead, ship a **documented, enforced nesting limit** — generous, but set well *before* the OS
stack limit — so deep input fails as a clean compile error instead of a process crash. This is a
deliberate, **spec'd language limit**, not just an implementation detail: it's part of the
parser's contract, so it's predictable and the same on every platform (the OS stack limit is not).

```rust
// in ParseContext
depth: usize,

/// Max syntactic nesting depth (blocks/types/grouping). Very large, but far below the
/// platform stack limit so we trap with a diagnostic instead of overflowing. Documented
/// as a language limit; tunable, but treat changes as a spec change.
pub const MAX_NESTING_DEPTH: usize = 1024;

// at every recursive-descent entry point (block, type, grouped construct):
ctx.depth += 1;
if ctx.depth > MAX_NESTING_DEPTH {
    return Err(ParseError::new(span, "nesting too deep (exceeds MAX_NESTING_DEPTH)"));
}
// ... parse ... ; ctx.depth -= 1; on every exit path
```

Notes:
- **Apply it at every recursive entry point**, not just one rule — the guarantee is only as
  strong as the least-guarded path. A small RAII guard helper (decrement on drop) avoids missing
  a `depth -= 1` on early returns.
- **Pick the constant well below the real ceiling.** The OS stack admits *tens of thousands* of
  frames depending on frame size; 1024 leaves a large safety margin while being far more than any
  human-written code needs. Generous but bounded.
- **Expressions are exempt** — they parse iteratively (heap stacks, see above), so they can't
  overflow the OS stack. If desired, cap the operand/op stack sizes too as a *resource* limit
  (graceful, not a crash) — ties to the "resource exhaustion" failure mode in the VM design notes.
- This converts a *crash* into a clean *diagnostic* for a handful of lines, which is the actual
  robustness goal. Convert a specific construct to a true explicit stack later only if fuzzing
  shows a real need.

> Note: making the parser iterative does **not** reliably improve speed (an explicit `Vec` work
> stack can be as slow as native call frames). The benefit is bounded stack usage / overflow
> safety — which expressions get via the loop above, and structural rules get via the guard.

## Error handling

- One convention: every rule returns `PResult<T>`; use `?`.
- **Migrate `typing.rs`** off `passret!`/`passcont!`/`IntermediateType::Indeterminate` onto
  `PResult` + `?`.
- Recovery happens at **statement boundaries**: `parse_program` catches a rule `Err`, records it
  via `ctx.record`, skips to the next statement (resync on Newline/Dedent), and continues — so one
  bad statement doesn't abort the file. Keep recovery out of individual sub-rules.
- Delete the old ctx-less `Parser` trait once the blanket-impl alias is in.

## Migration plan (keep tests green throughout)

1. Add `BinaryOp::precedence()` + the iterative `parse_expr`; swap it in behind the existing
   entry point. Run the 153 parser tests — must stay green.
2. Add the combinator toolkit; refactor `statement.rs` rules onto it (no behavior change).
3. Migrate `typing.rs` to `PResult` + combinators; delete the `passret!`/`passcont!` macros.
4. Add the depth guard + the `Parser` blanket-impl alias; delete the dead trait.
5. Fill the postfix gap (call/index/member) — unblocks `TODO.md` items (function calls, indexing).

## Open questions

- Associativity: any right-assoc operators (e.g. `**`, assignment-as-expression)? The fold
  condition differs (`>` vs `>=`) — decide per-operator in the table.
- Should `optional`/`alt` use `save`/`restore` (backtracking) or strict single-token lookahead?
  Prefer lookahead where possible; reserve backtracking for genuinely ambiguous prefixes.
- Does `parse_type` need full combinator treatment or just the error-style migration? (It's
  already a clean standalone function — migration may be enough.)
```
