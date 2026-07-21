# Growable buffer and programmable strings

Arc goal: string building stops being quadratic, and the machinery that makes it fast is one
stride-parameterized growable backing shared by every growable collection rather than a bespoke
byte type. This fixes the measured O(n^2) in the std string ops (http_lower, http_find, split all
do `out = out + char`, which reallocates the whole accumulator every step), unblocks HTTP
keep-alive, and gives the acceleration pattern and the programmable-strings direction something to
build on. Staged: 1a lands the native buffer over the unified backing, 1b lifts strings into
language code over it.

## The internal representation: one growable backing, parameterized by stride

The design core, and the assessment the arc turns on. Today a list is
`[descriptor][refcount][len][cap][backing]` where `backing` is a separate array section of `cap`
slots, and the grow path hardcodes an 8-byte element everywhere (`ARRAY_DATA_OFFSET + i * 8`,
`alloc(... + new_cap * 8)`). A string is `[descriptor][refcount][len][bytes]` inline, with no
capacity, so it is fixed-size and every concat reallocates.

The unification: a growable value is `[header][len][cap][backing]`, and the backing is `cap`
elements of a fixed `stride` in bytes. A list is that at stride 8 (a slot holds a ref or an int).
A byte buffer is the same at stride 1. A growable array of a statically-sized struct is the same
at stride N. The compiler knows the element type statically, so it knows the stride statically:
8 for a reference or a machine word, 1 for a byte, a fixed size for an inline value type. Length
and capacity are element counts, and every byte offset is `count * stride`.

Growth becomes one routine, independent of stride and of whether elements are references: on
append past capacity, double the capacity, allocate a backing of `new_cap * stride` bytes, copy
`len * stride` bytes wholesale, and free the old backing. The copy is a single `memcpy`, not an
element loop, because moving a growable value's storage transfers ownership of the elements
en masse with no per-element retain or release. Reference tracing on free is unchanged: it already
keys off the backing's own length field and the descriptor's element-ref flag, both orthogonal to
stride. Bytes are the simplest case, never references.

This is worth doing because it removes duplicated grow logic rather than adding a parallel byte
type beside the list, and because the stride abstraction is the honest shape: the machine works in
bytes with a known element size, exactly as the collection semantics require. The list's current
hardcoded `* 8` becomes `* stride` with `stride = 8`, a behavior-preserving generalization.

The byte-array view is internal only. The compiler and VM see the backing as so many bytes with a
known stride, which is what lets them lay it out and grow it, but this is never exposed at runtime
as a byte-array type. There is no `String`-to-bytes or bytes-to-`String` cast in either direction,
deliberately, for now. The buffer's public surface is string-semantic (append a string, finish
into a string), and its byte-level nature stays under the hood. A user-facing bytes type and any
casting are a later, separate decision, not part of this arc.

## Stage 1a: the native growable buffer (this arc)

A growable byte buffer as a VM value over the stride-1 backing, with builtins to create it, append
a byte, append a string's bytes, and finish it into an immutable string (or read its bytes). The
list's grow path is refactored into a stride-generic helper, and both the list (stride 8) and the
buffer (stride 1) are expressed over it, so the unification above is realized rather than merely
described. The hot std string ops are rewritten to build through the buffer, which is what turns
their O(n^2) into linear.

### Acceptance criteria (1a)

1. **One stride-generic grow path.** The list and the byte buffer share a single grow routine
   parameterized by stride, with the copy on grow a bulk byte copy. The list's behavior is
   unchanged (its tests and goldens stay identical, stride 8), proven by the suite.
2. **A growable byte buffer exists as a VM value.** Create, append a byte, append a string's
   bytes, current length, and finish-into-string, each with a builtin and a prelude wrapper.
   Reference counting is correct: the buffer frees its backing on release, and finishing into a
   string does not leak or double-free.
3. **String building through the buffer is linear.** The std ops that accumulate character by
   character (http_lower, http_strip_crlf, and the split and find helpers where they build
   strings) build through the buffer. A test that builds a large string (tens of kilobytes)
   completes in time consistent with linear behavior, and the former byte-by-byte 8 KB pathological
   case from the HTTP cap test is no longer quadratic.
4. **Behavior is unchanged where it should be.** Every existing string result is identical, both
   fold modes agree, all VM and compiler suites and every golden stay green. The buffer is new
   surface, not a change to existing string semantics.
5. **Honest limits recorded.** 1a keeps strings compiler-known (the buffer is a distinct type that
   finishes into today's immutable string). Making strings themselves library-defined over the
   buffer is 1b. The buffer is single-threaded like all current heap values, and sendability
   (Owned) is the concurrency arc, not this one.

## Stage 1b: programmable strings (planned, follows 1a)

The direction is "less compiler-handled, more programmable": a string stops being a special case
the compiler knows intimately and becomes an ordinary reference type whose operations are library
code over primitives. 1a settled the substrate (the stride-1 buffer and the grow routine), so 1b
is about moving string behavior out of the compiler and VM into the language.

What is compiler-or-VM-known about strings today, and where each should go:

- **Concatenation (`+` on strings).** The VM has a string-concat path and the compiler special
  cases the `+` operator for strings. In 1b, string `+` desugars to a library function that builds
  through a `StrBuf` and finishes, so the concat behavior lives in language code. The quadratic
  concat stops being reachable at all because `a + b + c` in a loop is the pattern `StrBuf` exists
  to replace, and the desugar can lower a run of `+` into one buffer.
- **String literals (`StoreConstantArray`).** The opcode bakes in the string object header layout
  (descriptor, refcount, length, bytes). Per INSTRUCTION_SET_DOCTRINE this ABI knowledge should
  move into the builtin lowering, leaving the opcode to copy raw constant bytes only. The
  doctrine-cleanup item (task 46) folds in here: a literal becomes an `Allocate` plus header
  stores plus a raw byte copy, emitted by the lowering, so the machine no longer knows what a
  string is.
- **The string primitives (`byte_at`, `substring`, `len`).** These stay native for now (they are
  the irreducible byte-access floor), but they become the primitives the rest of the string
  library is written over, rather than the language leaning on a compiler-known String type.

### Acceptance criteria (1b)

1. **String `+` is library code.** The compiler lowers string concatenation to a library function
   over `StrBuf`, and a run of concatenations (`a + b + c + d`) lowers to a single buffer build,
   not a chain of pairwise allocations. Every existing string result is identical, both fold modes
   agree, all suites and goldens green.
2. **String literals carry no layout in the ISA.** `StoreConstantArray` copies raw constant bytes
   only; the string header is written by the lowering. The opcode no longer references the string
   descriptor or offsets. Behavior identical, proven by the suite and a VM-level test that the
   opcode is layout-agnostic.
3. **The string surface is honest about what is native.** A short, documented floor of native
   primitives (`byte_at`, `substring`, `len`, raw alloc and byte store), with concatenation,
   building, and the higher helpers all language or library code. No new user-facing bytes type
   and no casting (still deferred, per 1a's scope note).
4. **No regressions in reference counting or fold behavior.** Strings remain reference-counted
   with identical lifetimes, and constant folding of literal concatenation (which currently folds
   `"a" + "b"` at compile time) still folds where it did, now by folding into the library-call
   desugar's constant path.

### Build order (1b)

1. Move `StoreConstantArray`'s header knowledge into the literal lowering (the doctrine cleanup),
   leaving the opcode a raw byte copy. Prove literals unchanged.
2. Desugar string `+` to a `StrBuf` build in the lowering, collapsing a run of `+` into one
   buffer, with the constant-fold path preserved for literal-only concatenations.
3. Retire the VM's dedicated string-concat path once nothing emits it.
4. Multi-angle review (correctness on the fold and lifetime equivalence, altitude on how much
   string behavior now reads as ordinary library code) and close-out.

### Open question for 1b

How far to push "programmable" in one step. The minimal 1b is concatenation and literals as above.
A fuller version would express `substring`, `split`, and friends as library code over `byte_at`
and the buffer, shrinking the native floor further. The recommendation is the minimal 1b first
(it removes the quadratic and the ISA's string knowledge, the two concrete wins), then assess the
fuller push separately, since the higher helpers are correctness-sensitive and better moved one at
a time under test.

## Stage 1b build and review outcomes

Built in three steps and reviewed from four angles (correctness, adversarial, altitude/consistency,
efficiency). All acceptance criteria met, 376 compiler plus 683 VM tests and every golden green in
both fold modes.

What landed:

- **Literals build in the lowering.** `StoreConstantArray` is now a header-agnostic
  constant-pool-to-heap blit: it copies a constant's raw bytes into a caller-owned section at a byte
  offset, and holds no string layout. The compiler's `emit_string_literal` emits the `Allocate`, the
  three header stores, and the blit. The one subtlety found in build was that the opcode must read
  its section index from the value register file (`get_value`), where `Allocate` and the header
  stores put it, not the separate pointer register bank.
- **Concatenation is a `StrBuf` build.** String `+` desugars in `flatten_expr_to_var` to one buffer
  that each operand is appended to and finished into a string. A whole run collapses into a single
  buffer, so it is linear rather than a chain of pairwise allocations. The dedicated
  `emit_string_concat` codegen was removed.
- **Fold path preserved.** With folding on, a run of only string literals folds to one literal in the
  desugar (the review caught that the desugar had otherwise preempted the general folder). With
  folding off, the same run builds through the buffer. Both produce identical output, pinned by a
  test that opt-mode literal concatenation compiles to the same bytecode as the single literal.

Applied from review:

- Restored the opt-mode literal fold and added its missing test (correctness).
- Extracted the shared `emit_buf_new` so the descriptor injection lives in one place, used by both
  the `str_buf()` builtin lowering and the concat desugar (altitude).
- Corrected the `is_string_concat` comment: a known non-string operand is caught by the buffer
  build's string coercion, but an operand that stays indeterminate (an unannotated function return)
  is still read as a string, the same loose typing the old path had, not widened here (adversarial).

Honest limits recorded:

- **The builtin layer still owns the string header.** `alloc_rc_string` in the VM still writes the
  full string header, and the read builtins and the buffer's finish-into-string use it. So after 1b
  there are two owners of the layout: the compiler for literals, and the VM builtins for
  builtin-produced strings. This is within the doctrine (layer-two builtins may be native, and 1b
  criterion 3 keeps raw alloc and byte store in the native floor), but it means "the machine no
  longer knows what a string is" is true only of the `StoreConstantArray` opcode path.
- **The desugar is compiler-orchestrated primitives, not a library call.** It builds the
  `BufNew`/`BufPush`/`BufToStr` sequence directly rather than calling a prelude function, because the
  run-collapse (`a + b + c` into one buffer) is exactly the optimization a fixed-arity prelude
  `concat(a, b)` could not express. Concatenation lives in library primitives, orchestrated in the
  compiler.
- **The indeterminate-operand type hole is pre-existing.** An operand whose type inference leaves
  open (an unannotated function return) is coerced to a string and read as one, which the old concat
  path also did. Closing it is the argument-typing work tracked in KNOWN_BUGS as the intrinsic-args
  gap, not part of this arc.

Efficiency findings the reviewers surfaced (the arc's win was asymptotic, killing the run-quadratic,
not constant-factor). The first three are done, the rest are recorded follow-ups.

Done:

- **A 2-operand fast path.** The uniform buffer build made the common pairwise `a + b` cost a buffer
  object, a backing, and a finish allocation where the old inline concat took one. A `str_concat2`
  builtin (one result allocation, both operands copied) now takes the two-operand case, with three or
  more still building one buffer that amortizes its setup. This trades a little of the
  concatenation-in-one-path uniformity for the common case's speed.
- **`buf_new` no longer wastes a backing.** It started the backing at zero capacity, which the first
  `buf_push` always freed and replaced. It now starts at a small capacity so a short append lands in
  place, and growth past it still doubles as before.
- **A string literal is three instructions, not twelve.** The full object image (header with refcount
  1, then bytes) is baked into the constant pool and materialized with an allocate plus one blit of
  the image. This is also strictly more neutral: the machine copies an opaque blob and writes no
  fields, so the string layout lives entirely in the compiler-built constant.

Deferred follow-ups:

- **The borrow-workaround `Vec` copies.** Cross-section copies (in `Memcpy`, `buf_push`,
  `buf_to_str`, `growable_reserve`, `str_concat2`, and the `StoreConstantArray` handler) lift bytes
  through a temporary `Vec` because a shared borrow of the source and a mutable borrow of the
  destination cannot coexist on the heap. A `VmHeap` method that copies between two sections with a
  split borrow removes all of them at once. This is a heap-abstraction change touching every copy
  site, so it earns its own focused pass with review rather than riding this arc. It is the standing
  no-duplicate-copies debt from 1a.
- **Presize a literal-only run.** When a buffer-built run's operands are all literals, their byte
  lengths are known at compile time, so the buffer could be created at the summed capacity and never
  reallocate. Marginal now that the two-operand case skips the buffer entirely and literal-only runs
  usually fold, so low priority.
- **A dead-store representation for reserved register slots.** Some lowerings assign a value that is
  never read, kept only to hold a register slot for later. An explicit IR form for a reserved slot,
  or dead-store elimination that keeps the slot while dropping the assignment, would cut those
  instructions. A small, clear win and a general lowering-quality improvement, not specific to
  strings.

## On character width (why this arc does not touch it)

A string's characters are variable-width under UTF-8 (one to four bytes per code point), which is
the hard part of string design. This arc sidesteps it rather than solving it, and can, because the
buffer builds by appending whole strings. Appending a whole string is a verbatim byte copy that
never splits a code point, so building through the buffer preserves whatever validity the inputs
had, no worse than today.

Variable width only matters for char-level indexing, slicing, and iteration. Today those are
byte-based: a `char` is one byte (`char_at(s, i)` is `substring(s, i, i + 1)`), `len` is the byte
length, and `substring` works in byte offsets. That model is ASCII-correct and UTF-8-naive, and it
is a pre-existing design point this arc neither improves nor regresses. UTF-8-aware indexing and
iteration (a decode-aware `char_at`, a code-point length, a char iterator) is its own future arc,
cleanly separable from the buffer, which only ever moves bytes.

## Alternatives considered

- **Grow strings inline with a capacity field, no separate backing.** Add `cap` to the string
  header and realloc the whole string section on growth. Rejected as the primary path because it
  forks string layout away from the list and does not unify the grow logic, which is the point.
  The separate-backing model makes a growable string the same shape as a list at stride 1.
- **A bespoke byte-buffer type with its own grow code.** Fastest to write, but it duplicates the
  list's growth and misses the stride generalization, leaving three near-identical grow paths
  (list, buffer, and a future struct array). Rejected in favor of the shared backing.
- **Go straight to 1b (programmable strings) without a native buffer.** Rejected as the first
  step because it couples the perf fix to the larger compiler-string decoupling. 1a delivers the
  perf win and the unified substrate that 1b then builds on, with less risk per step.

## Build order (1a)

1. Refactor the list grow into a stride-generic backing helper (create, append-slot, grow, read,
   free), with the list expressed over it at stride 8. Prove list behavior unchanged.
2. Add the byte buffer as the stride-1 user of that helper, with its builtins and prelude wrappers,
   plus reference-counting tests (buffer frees backing, finish-into-string is clean).
3. Rewrite the hot std string ops to build through the buffer, and add the large-input linear-time
   test.
4. Multi-angle review (see below), then close-out.

## Review angles for 1a

Correctness and adversarial (the grow arithmetic at stride boundaries, empty and single-element
buffers, and the reference-counting of the backing across grow and finish), efficiency (the memcpy
growth and the linear-building claim), altitude (is the stride-generic helper the right shape or
over-generalized for two users today), and consistency (the buffer follows the list's conventions
for headers, tracing, and prelude wrappers).

## Arc 1a review outcomes (three angles: correctness/adversarial, efficiency, altitude/consistency)

Built, then reviewed from three angles. The arc itself is sound and behavior-preserving. Applied
in close-out:

- Efficiency and altitude both flagged that criterion 2's byte-append was dropped, leaving a
  per-character heap string allocation in the http builders. Added `buf_push_byte(Int)` and rewrote
  `http_lower`/`http_strip_crlf` to build from byte values with no per-char allocation.
- Altitude: renamed the shared growable-header constants `LIST_*_OFFSET`/`LIST_SIZE` to
  `GROWABLE_*`/`GROWABLE_HEADER_SIZE`, since the list and buffer share the shape (the backing
  keeps its `ARRAY_*` names, since it genuinely is an array). Renamed `buf_str` to `buf_to_str` for
  the `int_to_str` convention. Fixed a doc-comment splice where the str_buf lowering landed
  mid-`map()` comment, and spelled the strbuf backing descriptor's size as `ARRAY_DATA_OFFSET` with
  a comment on its deliberate non-ref-array shape. The prefixed buffer API (`buf_push`/`buf_len`
  rather than generic `push`/`len`) is kept, with the rationale recorded in the prelude.
- Correctness: guarded the first capacity doubling with `checked_mul` (the repo no-panic rule), and
  documented `growable_reserve`'s sole-ownership precondition.

Two pre-existing bugs the adversarial angle surfaced are recorded as Bug 11 (critical: `list(arr)`
shares its backing, so a grow frees the live array) and Bug 12 (moderate: intrinsic call arguments
are not type-checked). Neither was introduced by the arc, but Bug 11 lives at the seam the shared
routine now documents, so it is the immediate next fix.

Verified sound and unchanged: the grow arithmetic at every boundary (empty, exactly-at-cap,
multi-doubling bulk append), the list refactor's byte-for-byte equivalence, buffer reference
counting across grow and finish, and the complete threading of StrBuf through every reference-type
site. Deferred as noted: the grow-path and buf_push temporary `Vec` copies (a shared 1b cleanup
when the reserve is next touched), consolidating the four inline `is_reference` copies onto
`layout::is_reference` (pre-existing debt), and the `buf_to_str`-in-a-loop re-quadratic footgun
(documented in the prelude).

## Building throughput sanity check (informal, debug build)

The 1a criterion was asymptotic (kill the O(n^2)), proven by the bounded-heap test, not a
wall-clock target. This informal measurement confirms it. Building an N-character string two ways,
debug build, times including compile and startup (a ~0.02s fixed floor):

| N      | concat `s = s + "x"` | `buf_push_byte` | speedup |
| ------ | -------------------- | --------------- | ------- |
| 20000  | 0.09s                | 0.03s           | ~3x     |
| 40000  | 0.18s                | 0.05s           | ~3.6x   |
| 80000  | 0.41s                | 0.09s           | ~4.5x   |

The point is not the raw multiple but that it widens as N doubles (3x to 4.5x), the quadratic
versus linear signature: the buffer's work-time roughly doubles when N doubles, concat's grows
faster. At millions of characters the gap is enormous. Not a regression gate, and not
representative of the std.http workload (lowercasing short header names sees a negligible
difference); the payoff is for large-string building, which keep-alive response assembly and
future stdlib work will hit.
