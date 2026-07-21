# Pluggable builtin registry

Arc goal: the VM core stops hardcoding which builtins exist. Dispatch moves from a fixed match on
`BuiltinFn` to a table the executor holds, the core populates that table with a default set, and a
host or language layer can add or override builtins without editing core. This is the in-process
Rust realization of "a language adds its own builtins" and the foundation the cross-language C-ABI
in NATIVE_EXTENTIONS.md builds on. It executes the host-function layer of INSTRUCTION_SET_DOCTRINE
by making layer 4 a registry rather than a closed enum arm.

Read INSTRUCTION_SET_DOCTRINE.md (why the layer exists) and BUILTIN_FUNCS.md (the id partition and
calling convention) first. This doc only changes how a builtin id reaches its handler.

## Why now, and what this is not

The reserved-id dispatch, the `FUNC_BUILTIN_FLAG` partition, and the banded `BuiltinFn` id enum
already exist. The one remaining language-shape is that the VM core knows every builtin by name in
a match, so adding one means editing core. A registry removes that. This arc is deliberately the
in-process version: handlers are Rust function pointers registered at executor construction. The
cross-language C-ABI (foreign libraries, memory-ownership rules, the segment calling convention)
stays NATIVE_EXTENTIONS.md's future, and stateful host closures stay out until there is a caller
that needs them. Function pointers are `Copy`, which keeps dispatch a borrow-clean table read.

## Acceptance criteria

1. **Dispatch is a table lookup, not a hardcoded match.** The executor holds a builtin registry
   mapping a builtin index to a handler, and `dispatch_builtin` reads the handler from it. The
   giant `match BuiltinFn` in the dispatch path is gone.
2. **The default set registers with zero behavior change.** Every current builtin is registered by
   the core as the default set, keyed by its existing `BuiltinFn` index, so the id ABI is
   unchanged. All VM tests, all compiler tests, and every golden stay identical in both fold
   modes. An unregistered index still fails with `InvalidFunctionId`.
3. **A host can add a builtin without editing core.** A public method registers a handler at an
   index, and a test registers a fresh builtin, dispatches it, and observes its effect, proving the
   seam works from outside the core builtin set.
4. **Override is defined and tested.** Registering at an index that the default set already holds
   replaces it. A test overrides a default builtin and observes the new behavior, so the
   host-extends-or-replaces contract is explicit rather than accidental.
5. **The id ABI source of truth is preserved.** `BuiltinFn` stays the shared compiler-and-VM
   registry of default ids. Host-added builtins pick indices outside the default range or
   knowingly override one. This is documented at the registration site.
6. **Honest limits recorded.** Handlers are `fn` pointers, so stateless only. Cross-language and
   stateful-closure extensions are deferred to NATIVE_EXTENTIONS.md. The table read adds one
   indirect call versus the former direct match arm, which is negligible on the builtin path (I/O
   and collections, never the arithmetic hot path) and is the cost of the neutrality.

## Plan

1. Define `BuiltinHandler = fn(&mut VmInterpretedExecutor) -> Result<(), VmExecutionError>` and a
   `BuiltinRegistry` holding `Vec<Option<BuiltinHandler>>`, indexed by builtin index. Give it
   `with_defaults()` (registers every current handler by its `BuiltinFn` index), `get(index)`, and
   `register(index, handler)`.
2. Rewrite `dispatch_builtin` to copy the handler out of the registry and call it, keeping the
   `None -> InvalidFunctionId` arm for an index that names nothing.
3. Add a `builtins: BuiltinRegistry` field to the executor, initialized to `with_defaults()` in
   its constructor, and a public `register_builtin(index, handler)` method for hosts.
4. Tests: the host-adds and host-overrides cases from criteria 3 and 4, plus the full suite for the
   zero-behavior-change proof in criterion 2.
5. Update INSTRUCTION_SET_DOCTRINE and BUILTIN_FUNCS to point here for the dispatch mechanism, and
   flip the relevant INDEX status from PARTIAL toward this being done.

## Review angles to run at the end

Correctness (the zero-behavior-change and borrow-safety of the copy-then-call), simplification and
altitude (is the registry the right shape, or is it ceremony over a match), and an ABI-stability
angle (does anything here let a program's baked-in builtin ids drift).

## Review outcomes (three angles: correctness, simplification/altitude, ABI)

Built, then reviewed from three angles. All findings were small hardening, none structural: the
altitude reviewer affirmed the shape (a `Vec<Option<fn>>` on the executor, `with_defaults` as data
rather than enum duplication, `index()` and `builtin_handler` earning their places). Applied:

- Correctness: `get` and `register` reject a `u64` index that does not fit `usize` rather than
  truncating (a real divergence on wasm32, where a malformed builtin id could otherwise wild
  dispatch instead of trapping) or overflowing `index + 1`. Test
  `a_too_wide_index_traps_instead_of_truncating`.
- ABI: the move from an exhaustive `match` to a hand-listed slice dropped the compiler-enforced
  guarantee that every `BuiltinFn` has a handler. Restored as a runtime guardrail:
  `every_builtin_variant_resolves_to_a_handler` iterates all variants (via `EnumIter`), replacing
  the former six-of-forty-five spot check. `with_defaults` also `debug_assert`s no default index
  is installed twice.
- ABI: host id allocation gained a rule. `BUILTIN_HOST_BASE` marks the boundary. A host adds a new
  builtin at or above it so a future core builtin cannot collide, and registers below it only to
  knowingly override a core builtin. Documented at `register` and here.
- Altitude: `BuiltinRegistry` and its `register`/`get`/`with_defaults`, plus `builtin_handler`,
  are now `pub(crate)`. The one public host seam is `register_builtin` (with the `pub`
  `BuiltinHandler` type), so the registry's `Vec` representation no longer leaks into the public
  contract. The dead `Default` impl was removed.

Verified sound and not changed: borrow safety of the copy-then-call under re-entrant handlers, the
byte-for-byte zero-behavior-change of the default set (all forty-five arms diffed name by name),
and that no compiled artifact can reach a different handler (index equals discriminant end to end,
`BuiltinFn` stays the sole id authority).
