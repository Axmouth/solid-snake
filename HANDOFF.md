# Handoff Notes (living, update or delete later)

Last updated 2026-06-29. This is a working status note for picking up cold next session. Trim
or remove sections as they stop being true.

## Branch and state

- Branch: `parser-refactor`, not merged to `main`. Every step is committed, tree clean.
- Tests green: 161 compiler, 664 VM. Build clean.
- When merging to `main`, the verbose early commit bodies can be squashed (interactive rebase
  is not available in this environment, so squash at merge time if wanted). New commits are
  one-line by preference.

## Resume point (do this first next session)

Implement function codegen, but rework the lowering first, per
`solid-snake-compiler/plans/LOWERING.md`. Order:

1. DONE (`169ae1d`). Dual IR collapsed to generic `Ir<Ty>` with concrete aliases:
   `IrInstruction<Ty>`/`IrStmt<Ty>`/`IrExpr<Ty>`/`IrVar<Ty>` plus `VarMeta<Ty>`/`TempMeta<Ty>`,
   aliased as `IRStmt = Ir*<IntermediateType>` and `TypedIRStmt = Ir*<ProcessedType>` etc. The
   strict var is now the same two-variant enum (not a flat struct), so `bytecode_gen` accesses
   it via `.id()`/`.typ()`. `VagueValue` stays a lenient-only state the converter rejects;
   codegen has an ICE arm for it. The `Call`/`Return` converter arms are now implemented (no
   longer `todo!()`); `Call` carries `function_name: String` until step 4 resolves a `FuncId`.
   161 compiler tests still green. `resolve_types` was retargeted, not yet shrunk.
2. DONE (`5a30129`). `IrFunction<Ty>`/`IrParam<Ty>`/`TypedIrFunction` added, with `FuncId`
   (now constructible, `Copy`, `Display`) and `MAIN_FUNC_ID`. `AnalysisContext::main_function()`
   wraps the resolved top-level IR (body + `var_count`) as the `main` unit, and codegen now
   enters through `lower_function_to_bytecode_stage_one(&TypedIrFunction)` (main.rs routes
   through it). Behavior identical, 161 tests green. Also removed two stray `dbg!`s (the
   `can_fold_var` const-fold path and `main.rs` constants dump).
3. Split the mega-pass `create_scopes_map_ast` into named passes (scopes, types, lower). NOT
   done. Its payoff was enabling step 4, which landed without it via per-function IR buffers
   (`split_off` on `ctx.ir_output`). Still worth doing for clarity, but no longer blocking.
4. DONE (`93c4e9a`). Function codegen works end to end. Recursive `fib(10)` compiled from
   source runs on the VM and yields 55.
   - Lowering: `collect_function_decls` (forward-decl pass) fills `ctx.function_table`.
     `FunctionDef` lowers each body into its own buffer with params bound as locals; `Return`
     and `Call` lower into `IrStmt`. `resolve_types` resolves main plus each function buffer
     (`resolve_ir_buffer`), producing `ctx.functions()`.
   - Codegen: `bytecode_gen::lower_program(main, functions)` lays out main (offset 0, ends in
     `Halt`) then each function behind an entry label, moving R1.. args into local registers and
     ending in `Return`. It returns decoded instructions, merged constants, and a `FunctionMeta`
     table indexed by `FuncId`. The macro now exposes
     `UnprocessedInstruction::process_instructions_with_labels` so entry byte offsets can fill
     the table.
   - Calls: args in R1.. (max 3 for now, `RESERVED_REGS - 1`), `CallFn(func_id)`, result from
     R0. Each frame has its own register file, so caller registers survive a call. Tests:
     `bytecode_gen::codegen_tests` (add, recursive fib), `intermediate_pass1` lowering tests.
   - Caveats: `MoveU64` is used for arg/return/param moves, correct for scalars but not yet for
     pointer-bank (heap) values; spilling across calls is the pre-existing untested path; legacy
     `CallFunction` still exists alongside `CallFn`.

## Demo status: working on the CLI

`cargo run -p solid-snake-compiler -- test_data/fib_demo.ss` prints fib(1)..fib(15). The demo
uses a recursive `fib`, a `while` loop, and `print`. Pieces that landed for it:

- CLI (`a8a1408`, clap): `solid-snake-compiler [FILE]`, `-c <code>` inline, `-i` interactive
  session after running, `-v` dumps IR and decoded bytecode. The injected program runs on
  startup. The `-i` session runs each line standalone (no persistent scope yet, a real REPL is
  future work).
- `print` builtin (`04e5719`, `ccef7c2`, `4fcc08e`): variadic, space-separated, trailing
  newline. Expression statements in the parser (`ASTNode::ExprStmt`,
  `parse_expr_or_assignment`), a compiler intrinsic (`Builtin::Print` -> `IrStmt::CallBuiltin`),
  and per-argument codegen dispatch by type. VM opcodes: `PrintI64`, `PrintF64`, `PrintBool`,
  `PrintStr`, `PrintByte` (separators/newline). Int, Float, Bool, String all print. Design in
  `plans/BUILTINS.md`.
- Output sink (`4fcc08e`): `OutputSink` on the executor, an enum `Stdout` / `Buffer` /
  `Forward(Box<dyn FnMut(&[u8])>)`. The print opcodes write through `executor.write_output*`.
  Chosen over a channel because the WASM target is single-threaded; the `Forward` callback is the
  streaming hook for JS. The CLI uses `Stdout` (live), tests use `Buffer` and assert the text.

### String heap layout (unified, `36d5d83`)

Strings are `[byte length: u64][bytes]` on the heap, whatever their origin. The compiler no
longer adds its own length prefix to string constants; `StoreConstantArray`'s byte-length header
is the single prefix, matching what `emit_string_concat` already produces. `PrintStr` reads
length at offset 0 and bytes at offset 8. This also fixed concatenation of string literals,
which previously misread the old double prefix (test `prints_concatenated_string`). The stored
length is byte length; char-count semantics are a separate higher-level concern for later. When
heap objects get real descriptors, this header becomes part of that scheme.

## Web demo (WASM) — working (`1ae794d`)

`solid-snake-wasm` is a `wasm-bindgen` cdylib exposing `run(src) -> String`, calling the shared
`solid_snake_compiler::runner` (factored out in `87c44b2` so the CLI and wasm share one compile
path). The CRT-themed page is `solid-snake-wasm/web/index.html`; `build.sh` compiles for
`wasm32-unknown-unknown` and runs `wasm-bindgen --target web` into `web/pkg/` (gitignored).
Verified end to end in Node (fib 1..15 prints correctly), so the browser path works too.

Setup: `rustup target add wasm32-unknown-unknown` and
`cargo install wasm-bindgen-cli --version 0.2.126` (must match the crate version). See
`solid-snake-wasm/README.md`.

F4 frame slim done (`99940ea`): `INITIAL_FRAMES_CAPACITY` and `FRAME_ALLOCATION_CHUNK` dropped
from 2^16 to 1024, so the frame stack starts at ~2 MiB instead of ~128 MiB and grows on demand.
Deep recursion still works (tested depth 2000), and VM tests got ~6x faster as a side effect.
The deeper part of F4 (variable-width frames sized by nlocals instead of fixed 128x2 registers)
is still open if frame memory ever matters more.

Streaming + robustness (`e8f956f`): the page now runs the wasm in a Web Worker. Output streams
live via `runner::run_streaming` -> `OutputSink::Forward` -> a JS callback (`run(src, on_output)`
in the wasm crate, using js-sys). The main thread stays responsive, a Stop button terminates and
respawns the worker (for the exponential hang at high `fib` n), and a VM trap is caught and the
worker replaced. Compile/runtime errors render in a distinct color.

Codegen fix (`c8c501e`): the spill-table allocation is skipped when a frame cannot spill
(`var_count <= usable registers`). Previously every call allocated a spill table that was never
freed, so deep recursion (e.g. high `fib`) leaked heap until wasm memory ran out and trapped.

Convention: no `unwrap`/`expect`/`panic` in non-test code, because a panic traps and poisons the
wasm instance. The run path (`runner`, `solid-snake-wasm`, the CLI
VM run) was cleaned up; pre-existing unwraps remain in `bytecode_gen` register allocation and VM
opcode handlers, to clean up opportunistically.

## Consolidation pass (done)

- Duplicate diagnostics fixed (`173c57d`): undefined reads are reported once, only during
  lowering, not also during scope-mapping. Test `undefined_variable_reported_once`.
- Unary codegen implemented (`173c57d`): `-x` (via `0 - x`) and `not x` (`LogicalNot`) lower
  instead of hitting a `todo!()`. Test `unary_negation_and_not`.
- String concat codegen returns `Result` instead of `assert!`/`unwrap` (`d730b8a`).
- `CallFunction` is kept on purpose, not retired: it is the direct-address call primitive for
  hand-written asm and the VM benches/tests, alongside the compiler's registry-based `CallFn`.

Remaining opportunistic unwrap cleanup: the spill-path helpers (`emit_spill_store`/`load`,
`get_var_register` restore) which only run when a frame spills (>117 vars), and
`BCType::from_ir_type`'s `todo!()` arms for aggregate types, which become real when those types
land.

## Roadmap (next)

The next breadth arc is types, objects/structs, and an interface mechanism, which also gives the
memory model real work. `for`/range is deliberately deferred until range is a real type and
iteration goes through an interface, so it generalizes instead of being a one-off. Design and the
settled nominal-vs-structural model are in `solid-snake-compiler/plans/TYPES_AND_OBJECTS.md`.

Structs (nominal) work end to end (`d12c2a9`): `type Point:` with indented fields parses to an
ordered `StructDef`, `collect_struct_decls` registers a layout (descriptor id, per-field offsets),
construction is `Point(1, 2)` (a `Call` whose callee names a type), field access `p.x` and field
assignment `p.x = ...` lower to `IrStmt::StructNew`/`FieldGet`/`FieldSet`, and codegen allocates a
heap object (`[descriptor id][fields]`) and does offset load/store. Nominal type values resolve to
`ProcessedType::Custom` (a u64 heap handle). Not yet done: RC (objects leak for now, as strings
once did), structural types (the paren `(x: Int, y: Int)` syntax and `parse_type` switch from
braces), interfaces, and nested/heap field types beyond scalars.

Reference counting baseline works for structs (`14bcd31`, `5d0b7dc`). The object header is
`[descriptor id: u64][refcount: u64][fields]` (`OBJECT_HEADER_SIZE` 16, `REFCOUNT_OFFSET` 8,
matched by the VM). `IncRef`/`DecRef` opcodes adjust the count; `DecRef` frees the section at
zero. Construction seeds the count at 1; codegen emits retain at share points (alias assign,
struct arg pass, field read, field store) and release at `Drop`, via type-directed
`emit_retain`/`emit_release` glue (drop-glue / value-witness style, so call sites never repeat the
reference-vs-scalar decision). Verified reclaiming: a 50-iteration construct+drop loop keeps the
heap at a handful of sections (`rc_frees_dropped_structs`).

RC chose dedicated opcodes over compiler-emitted load/add/store: fewer interpreter dispatches,
matches Swift/ObjC ARC precedent, keeps the header layout in one place, and keeps inc/dec
elidable for the later escape-analysis optimization.

Descriptor table works (`005c4e8`). A `Descriptor { size, ref_field_offsets, finalizer }` table is
registered with the VM (`set_descriptors`, built from `StructLayout`, indexed by the descriptor id
in the object header). `DecRef`-to-zero now does worklist-based recursive release: it reads the
descriptor, releases the object's reference fields, then frees, cascading. Struct args stored into
fields are retained so they survive. Verified: nested `Outer(Inner(..))` in a loop frees both, heap
stays bounded (`rc_recursively_frees_nested_structs`). One fix along the way: DCE used to elide a
dead temp's `Drop`, which is now a `DecRef`, so it must keep reference-typed drops.

Field overwrite (`666f2a2`) and variable reassignment (`8916f69`) now release the old value:
reassigning a reference field or variable frees what it held. Reassignment lowers a reference
target as evaluate-into-temp, release old, move temp in (so the right side can still read the old
value); scalars keep the direct path.

RC gaps (all safe leaks, not unsafety): only structs are RC'd (strings/arrays use a headerless
heap layout and still leak); early `return` skips drops of still-live reference locals; reference
cycles leak (needs the cycle collector). Finalizers (`Delete` interface -> `descriptor.finalizer`)
are wired in the descriptor but `finalizer` is `None` until interfaces exist.

Early-return drops are deferred on purpose: doing them safely needs flow-sensitive drop placement
that drops live reference locals on the exit path without dropping the value being returned (that
would be a use-after-free, worse than the current leak), which is the CFG-based drop-insertion pass
in LOWERING.md. An ad-hoc version in the current mega-pass risks double-free and use-after-free.
The leak is niche (a function with reference locals and an early return; scalar early returns like
fib's do not leak).

Strings under RC (the remaining leaky type; arrays do not exist yet) have a concrete plan in
`plans/memory/DESCRIPTOR_TABLE.md`. Because strings have no reference fields, the simple inline
header form works: `[descriptor][refcount][byte length][bytes]`, with no buffer indirection. The
work is staged as (1) move the layout in `StoreConstantArray`, `PrintStr`, and
`emit_string_concat`, then (2) include `String` in the three `is_rc` checks. Not started: it is a
cross-cutting heap-layout change, and `emit_string_concat`'s current length convention (it adds
eight to the stored length and over-allocates, yet concatenation prints correctly) must be
understood before changing the layout, so it deserves a focused pass rather than a rushed one.

Escape-analysis elision (drop instead of RC for non-escaping single-owner objects) is the planned
optimization on top of all this.

Codegen gotcha worth remembering: `StoreIndirectWithOffsetU64` operand order is
`(section_ptr, value, offset)` and `LoadIndirectWithOffsetU64` is `(dest, section, offset)`. The
section operand is a `PtrRegisterType` (the in-progress pointer-register separation), but the
handlers still read it from the raw bank via `get_value`, so the bank is type-level only for now.

Other open follow-ups: unify string char-length vs byte-length semantics; real REPL state
persistence; the function-call ABI (widen the in-register arg region past 3, with a descriptive
error past the cap, rather than heap arg-spilling); deeper F4 (variable-width frames). See
`plans/NATIVE_BACKEND.md` for the native seam.

## What is done in this work stream

- VM: dispatch loop uses the autogenerated `DecodedInstruction::exec` match (`#[inline]`), boxed
  `dyn Fn` path kept behind `execute_processeded_bytecode_boxed` for A/B benching. Function
  registry (`FunctionMeta`, `set_functions`, `function_meta`, `function_entry`) and
  `CallFn(func_id)` opcode added. Criterion bench at `solid-snake-vm/benches/vm_exec.rs`.
- Deps: criterion 0.8, logos 0.16 (greedy-dot fix), strum 0.28, plus in-range updates.
- Doc hygiene: instruction docs regenerated, `main.rs` no longer rewrites them on run, redundant
  top-level `INSTRUCTIONS.md` deleted (canonical is `solid-snake-vm/INSTRUCTIONS.md`).
- Parser refactor (`solid-snake-compiler/plans/PARSER.md`): iterative precedence via shunting
  yard, non-self combinator toolkit (`parser/combinator.rs`), `MAX_NESTING_DEPTH` guard for
  blocks, dead `Parse` trait removed, fully iterative marker-based grouping (no recursion).
- Function front-end (parsing only): `fn`, `return`, `->` tokens, postfix call parsing, `fn`
  definition parsing, `return` parsing. AST nodes, pretty-printing, and tests in place.
- Plans authored or mined: architecture audit (`docs/ARCHITECTURE_AUDIT.md`), benchmark report
  (`docs/BENCHMARKS.md`), memory and runtime design (`solid-snake-vm/plans/memory/` plus
  `DESIGN_NOTES.md`), `PARSER.md`, `FUNCTIONS.md`, `CODEGEN.md`, `REWRITE_ENGINE.md`,
  `LOWERING.md`.

## Intentional stubs and deferrals (do not mistake for bugs)

- `bytecode_gen.rs`: `TypedIRStmt::Call`, `TypedIRStmt::Return`, and `TypedIRExpr::Unary` arms
  are `todo!()` (codegen slices for step 4). The lenient-to-strict converter in
  `intermediate_pass1.rs` does handle Call/Return now.
- `intermediate_pass1.rs`: `create_scopes_map_ast` has `ASTNode::FunctionDef` as a no-op and
  `ASTNode::Return` as scope-map only (no IR). `flatten_expr_to_var` returns an error for
  `ExprKind::Call`. These are the codegen slices not yet done.
- Legacy address-based `CallFunction` still exists alongside `CallFn`; retire once codegen uses
  the registry.
- `typing.rs` still uses the `passret!`/`passcont!` record-and-recover style (PARSER.md step 3
  deferred, it is entangled with test-pinned recovery).
- Audit F4 (fat fixed-width call frames, 128 MiB reservation) not done, deferred, not urgent.
- Adding any opcode means regenerating docs (`cargo run --bin docgen`), or the two doc-sync
  tests fail.

## Settled decisions (so future self does not relitigate)

- Lowering: one flat canonical IR, CFG or SSA only as derived extra layers. Generic `Ir<Ty>`
  for by-construction typing. Errors reported at the lenient `Ir<IntermediateType>` level.
  Function-granular phasing, not streaming (variables need forward references).
- Calls are FuncId-based via the registry and `CallFn`, not raw addresses.
- Descriptors and the bytecode file format wait until they have real consumers (heap objects,
  modules). The function registry was the wanted piece and is built.
- Memory management should be invisible to the end programmer, explicit controls strictly
  opt-in. RC plus cycle collection is the chosen direction (see `plans/memory/OVERVIEW.md`).

## Conventions

- Prose and comments: no semicolons, no em dashes, plain keyboard quotes, low noise. Comments
  explain why, never reference the chat or reviews, and only exist when they earn it.
- Commit messages: terse one-liners matching the repo's existing style.
- Diagnostics, syntax errors especially, must be specific and well-spanned. Prefer
  `ParseError::unexpected(tok, "what was expected")`.
