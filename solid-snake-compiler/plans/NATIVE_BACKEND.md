# Native Code Backend: Feasibility and Approach

Notes on whether and how to grow a native code backend, and where it should plug in. This is a
direction document, not a committed plan. Companion to LOWERING.md (the IR it would consume) and
CODEGEN.md (the existing VM bytecode backend it would sit beside).

## Recommendation in one line

If native ever matters, build it from the typed IR (`IrFunction` over `ProcessedType`) as a
sibling of the bytecode backend, not as a translator from VM bytecode. A bytecode-to-native JIT
is a reasonable later complement for already-deployed bytecode, not the primary route.

## Why the IR is the right seam

After the lowering rework the IR is close to typed three-address code: a flat body of
straight-line statements plus labels and jumps, variables addressed by id, strict types
(`ProcessedType`, no vague variant), and function structure via `IrFunction` units. That is a
good front-end for Cranelift or LLVM with little impedance.

The IR is also ABI-agnostic, which is the key property. The VM calling convention (R0 return,
R1.. args), the fixed register-machine model, and the in-memory spill table are all imposed in
`bytecode_gen`, not in the IR. `IrStmt::Call` and `IrStmt::Return` carry a callee, arguments,
and a destination, nothing VM-specific. So a native backend is a parallel consumer of
`IrFunction`, not something downstream of bytecode that has to undo decisions bytecode made.

The seam is clean. The front half (parse, analyze, type, lower to `IrFunction`) is shared. The
back half forks into the VM bytecode path or a native path:

```text
source -> ... -> IrFunction<ProcessedType>
                       |
              +--------+--------+
              |                 |
        bytecode_gen        native backend
        (VM register        (Cranelift/LLVM,
         machine, spill      own SSA + regalloc)
         table, R0/R1 ABI)
```

The existing register allocator and spilling in `bytecode_gen` are not reusable for native.
Cranelift and LLVM do their own register allocation over virtual values, so the native backend
feeds them the IR temps directly and discards `RegisterAllocator`. That is expected, not a loss.

## Why not from bytecode (for ahead-of-time)

The bytecode is unusually friendly to translation because the opcodes are typed (`AddI64`, not a
generic `Add`), so type information survives. But by bytecode time the program has already
committed to the register-machine model, the memory-resident spill table, the fixed calling
convention, and resolved jump offsets. A native translator then either emulates that register
model and hopes the optimizer promotes it back to SSA values, or reverse-engineers structure the
IR already had. That pays to recover information held for free one layer up.

The one real niche for a bytecode-to-native path is a runtime JIT, for bytecode that is already
deployed or dynamically loaded, where the compiler is not in the loop. Worth considering later
as a complement for hot paths. Not the way to get native in the first place.

## The actual hard part (true for either route)

Scalar lowering is not the cost. The arithmetic and control-flow subset that already compiles
would be a moderate, mostly mechanical IR-to-Cranelift pass once a CFG is derived from the flat
body.

The long pole is the runtime: the memory model (reference counting plus cycle collection),
allocation, the length-prefixed string layout, descriptors, and builtins. Today the VM provides
these as opcodes (`Allocate`, `Memcpy`, the inline string-concat sequence emitted in
`bytecode_gen`). Native code needs them as a linked runtime library, where those become runtime
calls rather than instruction sequences.

This is the same memory-model work already on the roadmap (see `../../solid-snake-vm/plans/memory/`).
It argues for building the runtime as a shared library that both the VM and a native backend call
into, rather than encoding the semantics twice. That also keeps memory management invisible to
the end programmer as a single implementation that cannot drift between two backends.

## What to keep true so this stays open

- Keep `IrFunction` and the IR ABI-agnostic. When step 4 lowers calls and returns, resolve names
  to `FuncId` and keep the VM register convention out of the IR. The ABI belongs in the backend.
- Derive a CFG on demand from the flat body (split at labels and jumps, record successor edges),
  which both register allocation and a native backend want. Do not store the IR as blocks.
- Treat the runtime and memory model as the shared substrate both backends call, built once.

## If and when we do it

- Start with Cranelift, for fast compile times and a simpler model, which also doubles as a JIT.
- Consider LLVM only if maximum ahead-of-time optimization later becomes a goal.
- Keep the VM bytecode path as the scripting default regardless. Native is an additional backend,
  not a replacement.

## Open questions

- Whether the shared runtime is a Rust crate linked into both the VM and native output, or a C
  ABI library. Rust crate is simpler while both live in this workspace.
- How descriptors (VM-legible metadata plus language-defined meaning) are represented for native
  output, since the VM currently interprets them at runtime.
- Whether a native backend targets whole programs only, or also per-function JIT compilation
  driven by the VM (which would reuse the bytecode-to-native niche above for dispatch).
