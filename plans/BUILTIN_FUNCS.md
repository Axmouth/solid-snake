# Builtin and Host Functions: Calling Convention

How builtin and host functions are named, dispatched, and called. INSTRUCTION_SET_DOCTRINE.md
decides what belongs at this layer rather than in the ISA. This doc decides how the layer is wired.
The deep native-extension ABI (cross-language FFI, memory ownership, async op tables) is in
NATIVE_EXTENTIONS.md, and the concurrency model is in CONCURRENCY.md. This doc is the in-VM call
path that those build on.

## One call path, partitioned by id

Host functions do not get a dedicated opcode. They ride the existing `CallFn` and the function id
selects the kind of call. The dispatcher reads the id and either enters a bytecode frame or invokes
a native handler:

```text
CallFn(id):
  if id is a builtin id: invoke native_table[index_of(id)]
  else:                  set up a bytecode CallFrame and jump to the function entry
```

This keeps one call path and one calling convention for user functions, library functions, and host
functions. It also means adding a host capability never adds an opcode.

The dispatch inside `callfn` reads its handler from a per-executor registry rather than a hardcoded
match, so the VM core does not bake in which builtins exist and a host can add or override one. That
mechanism is BUILTIN_REGISTRY.md. This doc fixes the id partition and calling convention it sits on.

## Partitioning the id space

Builtin ids are reserved by a fixed boundary, not adjusted per compilation. A per-compilation base
would shift builtin ids between programs or VM versions, which defeats treating them as a stable
ABI. The boundary must be a single constant both the compiler and the VM agree on.

Decided: partition by the high bit. An id with the top bit set (`FUNC_BUILTIN_FLAG = 1 << 63`) is a
builtin, and the low bits (`id & !FUNC_BUILTIN_FLAG`) index the native table. An id with the top bit
clear is a user or library function. This gives 2^63 ids on each side, so neither user functions nor
builtins have a practical ceiling, and the test is a mask with no offset arithmetic on the common
path.

A decimal base constant (for example, builtins at and above a fixed `BUILTIN_BASE`) was the
alternative, but it imposes a real cap on both sides, so the bit partition wins precisely because it
removes that limit. The dispatch happens inside the existing `callfn` handler (the registry-based
call the compiler emits), which already looks up an entry and nparams by id. The address-based
`CallFunction` opcode is the text assembler's call and is unrelated to this path.

User functions keep their natural low ids, so `MAIN_FUNC_ID` stays 0 and existing user-function
numbering is unchanged. Builtins occupy the reserved high range. Reserve one explicit id as a NULL
or invalid-function sentinel (for uninitialized call targets and, later, dynamic-dispatch misses)
rather than folding that off-by-one into the base arithmetic, so the boundary stays legible.

## Stable, banded id registry

Builtin ids are an ABI: a compiled program bakes them in, so they must be stable across VM versions,
like syscall numbers. Define them in one registry (an enum the compiler and VM both read) rather
than scattering literals.

Carve the reserved range into bands by category so it stays greppable as the set grows large (io,
fs, net, time, random, and so on). Banding keeps ids stable when a category gains members and
mirrors how syscall tables age well.

## Two kinds of builtin coexist

- Native builtins live in the reserved range and call into the VM (Rust). They are the raw floor:
  byte `write`, byte `read`, time, random, and the resource-handle operations for files and
  sockets. The floor stays small.
- Library builtins are ordinary functions in the low range, precompiled and linked, that bottom out
  in native ones. Integer formatting is a library function that formats then calls native `write`.

So `print(x)` is a builtin name in the front end that lowers to formatting (a library function or
inlined sequence) followed by a native `write`. The large, detailed surface grows mostly as library
code over a thin native floor. This is the layering from INSTRUCTION_SET_DOCTRINE.md, made concrete:
opcode, builtin, std function, host function.

## Calling convention for native builtins

Native builtins reuse the register ABI: arguments in R1 and up, result in R0, matching `CallFn` for
user functions. A native builtin does not push a bytecode `CallFrame`. It reads its arguments from
the caller frame's registers and the heap and writes its result into R0, exactly as an opcode
handler does, because it is one, dispatched through a table instead of the decoder. The handler
signature mirrors the opcode handlers (executor in, `Result` out), so the no-panic and
error-propagation rules apply unchanged.

Variadic surface forms such as `print(a, b, c)` are expanded at compile time into a fixed sequence
of fixed-arity builtin calls, so no builtin is variadic at runtime and the convention stays simple.

Input and output bytes flow through the executor's `OutputSink` and the planned `InputSource`, the
same sinks the byte `write` and `read` builtins sit behind. Those abstractions keep the VM
decoupled from where bytes go and come from (real stdio, a capture buffer for tests, a host
callback for the browser).

## Deferred: the async contract

Naming is orthogonal to the call contract. The id scheme accommodates any async model, since each
variant (submit, poll, the callback form) is simply another reserved id. The real design work is
the contract, and it gets its own treatment in NATIVE_EXTENTIONS.md and CONCURRENCY.md. The three
candidate models:

- Synchronous: the builtin blocks until done. Fine for the CLI, unworkable in the browser for
  anything that waits.
- Submit and poll: a submit builtin returns a handle in R0, and a poll builtin reports pending or
  ready. Simple, but it busy-polls unless paired with a yield.
- Suspend and resume: the call yields the whole VM (saving the frame stack and instruction pointer)
  and the embedder resumes it when the operation is ready. This is the clean model and the only one
  that fits the browser and scales, but it requires making the executor re-entrant.

Pick the contract there, not here. This doc only fixes that whichever contract wins, its operations
are reserved ids reached through the same `CallFn` dispatch.

## Order of execution

1. Add reserved-id dispatch to the `callfn` handler, the NULL sentinel, the `FUNC_BUILTIN_FLAG`
   mask, and the shared id registry, plus a native-builtin table on the executor.
2. Move the byte `write` behind a reserved id and migrate `print` onto it.
3. Add the byte `read` and `read_line` behind reserved ids, with `InputSource` on the executor.

The address-based `CallFunction` is kept as a distinct lower-level call primitive (see
INSTRUCTION_SET_DOCTRINE.md), not folded onto `CallFn`.
