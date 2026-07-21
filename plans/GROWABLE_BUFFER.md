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

Expose the raw byte load and store primitives and the buffer as language-level String, Bytes, and
StringBuilder written in Solid Snake, with the compiler treating a string as an ordinary reference
type whose `+` and literals desugar to library calls rather than being special-cased. This is the
"less compiler-handled, more programmable" direction. It is larger because it touches the
compiler's string special-casing and the StoreConstantArray opcode that bakes in the string header
layout (the doctrine-cleanup item folds in here). Criteria for 1b are drafted when 1a lands, since
1a settles the buffer shape 1b builds on.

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
