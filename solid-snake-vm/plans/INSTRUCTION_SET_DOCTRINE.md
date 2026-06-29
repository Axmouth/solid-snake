# Instruction Set Doctrine

What earns a place in the instruction set, and what belongs in a higher layer instead. The opcode
set should be held to a fixed standard rather than growing by accretion every time the language
gains a capability. This doc is the standard. BUILTIN_FUNCS.md covers how the higher layers are
named and called, and the compiler's BUILTINS.md covers how the front end exposes them.

## Four layers, each with one admission rule

1. Opcode (core ISA). Admit only if the operation is irreducible: it cannot be synthesized from a
   sequence of other opcodes, and it is a machine-level compute, memory, or control primitive. If
   the compiler could emit it as a sequence of existing opcodes, it fails this test and belongs
   higher up.

2. Builtin (compiler intrinsic). A name the front end recognizes and lowers. It earns no opcode. It
   either inlines a fixed short opcode sequence or lowers to a call of a std function or a host
   function.

3. Std function (library, ideally language code). Anything reducible to ordinary computation that is
   too large to inline sensibly. Integer formatting and parsing live here: they are div and mod
   loops over bytes, which the ISA already expresses. These are normal functions, precompiled and
   linked for now, self-hosted once the language is expressive enough.

4. Host function (behind the reserved-id call path). Admit only if it touches the outside world:
   writing bytes, reading bytes, time, randomness, networking, files. The machine cannot perform
   these itself. These are reached through the ordinary call mechanism using reserved function ids,
   not through dedicated typed opcodes. See BUILTIN_FUNCS.md.

## The litmus test

Two questions decide placement:

- Can the compiler build it from existing opcodes? If yes, it is a builtin or a std function, never
  an opcode.
- Does it need the outside world? If yes, it is a host function reached through a reserved function
  id, never a typed opcode.

An opcode is justified only when both answers are no.

## Triage of the current set

Keep as opcodes (irreducible primitives, hot path):

- Arithmetic, comparison, bitwise, shift, and logical operations.
- Loads and stores in all forms, plus `Allocate`, `Deallocate`, `Memcpy`, `MemSet`.
- Control flow: `Jump`, `JumpIf`, `JumpIfFalse`, `CallFn`, `Return`, `Halt`.
- `IncRef` and `DecRef`. `DecRef` drives the descriptor-table release cascade, which is a runtime
  mechanism not expressible in language operations, and both are on the allocation hot path.

Move out of the ISA:

- The print family (`Print`, `PrintI64`, `PrintF64`, `PrintBool`, `PrintStr`, `PrintByte`). The raw
  byte write is a single host function. The typed variants are formatting, which is std-level.
  These collapse to one reserved-id call plus formatting in the print builtin's lowering. This
  removes several opcodes and their decoder arms and generated docs at once, and it generalizes:
  adding read, time, or random later never touches the ISA.
- The debug print family (`DebugPrintU64`, `DebugPrintI64`, `DebugPrintF64`, `DebugPrintRaw`). A
  diagnostics channel is a host function, not part of the ISA.

Reclassify, not a quick deletion:

- `CallFunction` is the text assembler's address-based call (`CallFunction(target_offset)`), still
  used by the bytecode text parser, the VM demos, and opcode tests. It is not dead code, and it is a
  different mechanism from the registry-based `CallFn(func_id)` the compiler emits. Folding the
  assembler onto `CallFn` plus the function registry is a worthwhile cleanup but a separate
  assembler migration, and it does not block the reserved-id work, which lives in the `callfn`
  handler.

Keep, with a caveat:

- `IncrementU64` and friends, and `DecrementU64` and friends, are add or subtract with an immediate,
  so they are semantically redundant. They are defensible as a peephole optimization (one
  instruction instead of load-immediate plus add), so keep them as an optimization rather than
  promoting them to builtins. Not worth churn in either direction.
- `StoreConstantArray` is the only constant-pool-to-heap primitive, so it stays, but it currently
  bakes in the string object header layout. That ABI knowledge should move into the builtin
  lowering (an `Allocate` plus header stores plus a raw constant-bytes copy), leaving the opcode to
  copy bytes only. Medium priority, tracked in the memory plans.

## What this doctrine does not fix

- The width-variant explosion (every arithmetic and comparison op in U8, U16, U32, U64, the signed
  variants, F32, and F64) is intrinsic to a typed register machine. The lever there is
  generic-over-width dispatch on the type tag, not the builtin layer. It is a separate axis of
  growth and a separate decision.
- `IncRef`, `DecRef`, and `Allocate` are tempting to hide as runtime concerns, but they are genuine
  primitives and stay as opcodes.

## Order of execution

1. Add reserved-id dispatch to the `callfn` handler (BUILTIN_FUNCS.md): the `FUNC_BUILTIN_FLAG`
   test, a native-builtin table on the executor, and the NULL sentinel.
2. Move the byte `write` behind a reserved id and migrate `print` onto it, formatting in the
   lowering, retiring the typed print opcodes.
3. Move the debug channel behind a reserved id.
4. Separately, fold the assembler's `CallFunction` onto `CallFn` and retire it.
