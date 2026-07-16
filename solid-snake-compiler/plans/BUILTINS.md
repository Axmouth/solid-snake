# Builtins and Intrinsics

How built-in operations like `print` are exposed to the language. Companion to CODEGEN.md and
LOWERING.md.

## The need

The language can define and call functions (`def`, `CallFn`, the function registry), but it has
no way to reach VM capabilities that are not expressible in the surface language: printing,
length, allocation, conversions. These are builtins. The first is `print`.

## Approach: compiler intrinsics, resolved like functions

A builtin is a name the compiler knows, with a fixed signature, that lowers to specific
bytecode rather than to a `CallFn` into a user `IrFunction`. Builtins are seeded into the
resolution tables before user functions, so call sites resolve and type-check through the same
path as ordinary calls, and a user function cannot shadow a builtin name (that is a redefinition
error, as with two user functions).

Representation:

- An `Intrinsic` enum (e.g. `Print`) with a signature (param types, return type).
- An intrinsic call lowers to a dedicated IR statement, `IrStmt::CallBuiltin { intrinsic, args }`
  (and a value form later if a builtin returns a value), not `IrStmt::Call`.
- Codegen matches the intrinsic and emits the opcode or short sequence, dispatching on argument
  type where needed (for example `print` of an Int versus a Float).

This keeps the by-construction guarantees: the strict IR still cannot hold a vague type, and the
intrinsic node names exactly which capability is used.

## `print`

Surface: `print(x)` as an expression statement. Two prerequisites beyond the intrinsic itself:

1. Expression statements. The parser currently allows only `let`, assignment, `if`, `while`,
   `def`, `return`, and control keywords as statements, so a bare call does not parse. Add an
   expression-statement form (parse an expression, and if it is not followed by `=`, it is a
   statement evaluated for effect). A user-function call used as a statement lowers to a normal
   `Call` with a discarded destination.
2. A VM print opcode. The existing `Print` opcode prints a UTF-8 string from heap memory, which
   needs an int-to-string conversion the language does not have yet. So add scalar print opcodes
   (`PrintI64` first, then `PrintU64`/`PrintF64`/`PrintBool`) that format a register value
   directly. `print` dispatches to the right one by argument type.

Output destination: the print opcodes write to stdout for now, which is fine for the CLI. For
the WASM demo, route them through an output sink owned by the executor (an output buffer that the
host reads) instead of stdout. That swap is isolated to the opcode handlers. See the web demo
notes in HANDOFF.md.

## Future builtins

`len`, string conversion (`str`), `assert`, and allocation-related helpers follow the same
pattern: a signature in the intrinsic table, a lowering to an IR builtin node, and a codegen arm
emitting the relevant opcode or sequence. Builtins that return values need the value form of the
builtin node and a destination, lowered like a call result.

## Evolution: host functions over a single call path

The dedicated print opcodes above were the first cut. The settled direction is to stop adding typed
I/O opcodes and instead reach outside-world capabilities through the ordinary call path using
reserved function ids, so the front end still sees them as builtins but they dispatch to native
handlers rather than to bespoke opcodes. The admission rules for opcode versus builtin versus std
function versus host function are in `solid-snake-vm/plans/INSTRUCTION_SET_DOCTRINE.md`, and the id
partitioning and calling convention are in `solid-snake-vm/plans/BUILTIN_FUNCS.md`. Under that
direction `print` lowers to formatting (a std function or inlined sequence) followed by a native
byte `write`, and the typed print opcodes are retired. The intrinsic-resolution and
expression-statement machinery in this doc stays as is.

## Why not runtime builtins (functions with prewritten bytecode)

An alternative is to register builtins as ordinary functions whose bodies are prewritten
bytecode or native VM handlers, called via `CallFn`. That is more uniform but heavier: it pays a
call frame and argument shuffling for what is often a single opcode, and it cannot specialize on
argument type at the call site. Compiler intrinsics are the better fit while builtins map closely
to single opcodes. The two can coexist later if some builtin is genuinely better as a callable
runtime routine.

## Fallible builtins (the recoverable-error convention)

A builtin that can fail in an expected, recoverable way (a missing file, a bad parse, a closed
socket) must not trap. The convention, established by `__parse_int` and used by the file and network
builtins to come:

- The executor holds a persistent `last_status: i64` (0 = ok, nonzero = an error code), separate from
  the per-instruction `error_code`. It survives across instructions until the next fallible builtin
  sets it.
- A fallible builtin sets `last_status` and returns a value in R0 (a default such as 0 on failure).
  It never returns `Err` from the handler for a recoverable failure.
- `__status()` (a builtin) reads `last_status` into R0.
- A prelude wrapper turns the two into a `Result`/`Option`, so the language surface is always
  errors-as-values and the status register stays hidden:

  ```
  def parse_int(s: String) -> Result[Int, Error]:
      let value = __parse_int(s)
      if __status() == 0:
          return Ok(value)
      return Err(Invalid(s))
  ```

Unrecoverable failures (index out of range, null dereference) keep trapping through
`VmExecutionError`; only expected failures use the status convention.
