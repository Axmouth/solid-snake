# Solid Snake — Initial Benchmark Report

**Date:** 2026-06-28 · **Machine:** AMD Ryzen 9 5950X (16C/32T) · **Build:** `release` ·
**Harness:** Criterion 0.8 (100 samples, warmed). Numbers are medians; treat as indicative,
not a leaderboard. Reproduce: `cargo bench -p solid-snake-compiler --bench parse` and
`cargo bench -p solid-snake-vm --bench vm_exec`.

This is a first pass to answer: **what "league" are we in for parsing speed, and is the
runtime viable as a scripting language?**

---

## 1. Parsing throughput (the headline)

Corpus: `solid-snake-compiler/examples/sample_input.solid` × 10,000 = **1.21 MB, 80,000
lines** of real syntax (`let`, `while`, arithmetic, string concat). Source → AST.

| Stage | Time (1.21 MB) | Throughput | Lines/s |
|---|---|---|---|
| preprocess (indentation/offside) | 15.35 ms | 75 MiB/s | ~5.2 M |
| lex (logos) | 20.82 ms | 55 MiB/s | ~3.8 M |
| parse (tokens → AST) | 21.24 ms | 54 MiB/s | ~3.8 M |
| **full pipeline (source → AST)** | **54.3 ms** | **21 MiB/s** | **~1.47 M** |

The three stages are additive (full ≈ preprocess + lex + parse), i.e. the pipeline walks the
text in three independent passes with no overlap.

### What this means for scripting
Typical scripts are small. At ~1.47 M lines/s end-to-end:

| Script size | Parse time (source → AST) |
|---|---|
| 100 lines | ~0.07 ms |
| 1,000 lines | ~0.68 ms |
| 10,000 lines | ~6.8 ms |

**Sub-millisecond parse for normal scripts** — parsing will not be a perceptible part of
script startup. For a scripting use case this is comfortably fast.

### What league is this?
Rough external reference points (approximate, machine- and grammar-dependent, **not measured
here** — for orientation only):

- Hand-written language front-ends / `tree-sitter` typically land in the **single-digit to
  low-tens of MiB/s** range end-to-end. Our 21 MiB/s full pipeline sits in that band.
- The **logos** lexer can exceed 100 MiB/s on simple token sets; our 55 MiB/s suggests
  headroom (likely the `Vec<Result<Spanned<Token>>>` materialization + per-token span/extras
  bookkeeping rather than the matcher itself).
- Data parsers like `serde_json` hit hundreds of MiB/s, but that's a different (flatter)
  problem than parsing a programming language into a spanned AST.

**Verdict:** solidly in the "fast enough, normal hand-written-parser league." Not yet
optimized to the top of it, with a clear path if we want more (below).

### Cheapest wins if we want parsing faster
1. **Don't materialize all tokens into a `Vec` first** — stream tokens into the parser, or at
   least avoid the intermediate `Vec<Result<...>>` + `map(Result::unwrap)` realloc.
2. **Fuse preprocess+lex** — the offside pass and the lexer each scan the whole text; a single
   pass would remove ~15 ms (≈ the preprocess cost) from the full pipeline.
3. The parser itself (54 MiB/s, now fully iterative) is already in good shape.

---

## 2. VM execution (interpreter)

From `solid-snake-vm/benches/vm_exec.rs` (same machine/build). The VM is a bytecode
interpreter; two dispatch strategies are benched head-to-head.

| Workload | direct-match dispatch | boxed `dyn Fn` dispatch |
|---|---|---|
| iterative fib(80) | 2.12 µs | 1.65 µs |
| recursive fib(20) | 869 µs | 1.08 ms |
| recursive fib(25) | 9.60 ms | 12.16 ms |

- **Per-instruction cost ≈ 3–4 ns** (iterative fib(80) runs ~480 bytecode ops): roughly
  **250–300 M instructions/sec**. Reasonable for a simple non-JIT bytecode loop.
- Dispatch is **workload-dependent** (boxed wins tight arithmetic loops ~22%; direct wins
  call-heavy code ~20%) — see `docs/ARCHITECTURE_AUDIT.md` F3. Both paths are kept.
- vs. native Rust: roughly **~13× (arithmetic loops)** to **~40×+ (call-heavy)** slower —
  the normal interpreter band (CPython is often 50–100×). Real multiples come from
  superinstructions/JIT, not micro-tuning (audit F3/F4).

### Scripting viability
For glue/scripting workloads (I/O-bound, modest compute), a ~3–4 ns/op interpreter at
~280 M ops/s is fine. For hot numeric loops it's an interpreter, with the expected tax;
`FUSED.md` (superinstructions) and a future compiled executor are the levers if needed.

---

## 3. Honest caveats

- **Synthetic corpus** (one snippet × 10k). Real programs have more variety (deeper
  expressions, more identifiers/strings); throughput will shift somewhat. Worth re-running on
  real sources once the language grows.
- Parsing numbers measure **source → AST only**. Type-checking, IR lowering, and bytecode
  generation are *not* included (and calls/functions aren't implemented yet — see below).
- VM numbers are micro-benchmarks (fib). A broader op-mix bench would be more representative.
- Single machine, single run-set; ±a few % run-to-run is normal.

---

## 4. Not yet measured / blocked

- **End-to-end execution of a parsed program** is not benchable yet: the front-end produces an
  AST, but **function calls / definitions are unimplemented** (the IR/bytecode `Call`/`Return`
  paths are `todo!()` stubs, `builtin_*` are empty, and there are no `fn` definitions). Once
  the functions milestone lands (see `solid-snake-compiler/plans/FUNCTIONS.md`), we can bench a
  realistic source-to-result pipeline and a proper op-mix.
