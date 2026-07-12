# Map iteration

Maps support `set`/`m[k]`/`has`/`len` but cannot be iterated: there is no way to walk the keys or
entries. This adds iteration so `for k in m` and getting the keys/values works, reusing the iterator
protocol.

## Where it stands

The native map (`solid-snake-vm/src/executor/interpreted/opcode_impl/memory.rs:60`) is
`[descriptor][refcount][size][cap][value_ref][entries]` (`MAP_SIZE_OFFSET=16`, `MAP_CAP_OFFSET=24`,
`MAP_VALUE_REF_OFFSET=32`, `MAP_ENTRIES_OFFSET=40`, `MAP_OBJ_SIZE=48`). `entries` is a raw section of
`cap` slots, each two u64s (key section index, value), with `MAP_EMPTY_KEY = u64::MAX` marking free.
`size` is the occupied count. Map builtins live in `builtins.rs` (`map_new`/`set`/`get`/`has`/`len`,
`fnv1a`, `map_probe`, `map_grow`) and dispatch via `builtin_for_call` by receiver type. Iteration
(`for`) desugars to `iter`/`has_next`/`next` over an iterator (`intermediate_pass1.rs:~4471`), with
prelude `ArrayIter[T]`/`ListIter[T]`.

## Design

A map iterator walks the raw entries table, skipping empty slots, yielding keys (and, for entries,
key/value). Two viable shapes:

1. **Native cursor builtins.** Add `__map_iter_start(m) -> cursor`, `__map_iter_valid(m, cursor)`,
   `__map_iter_key(m, cursor)`, `__map_iter_next(m, cursor) -> cursor`, where a cursor is a slot index
   into `entries`. A prelude `MapIter[K, V]` wraps them and conforms to `Iterator[K]` (needs generic
   protocols, `GENERIC_PROTOCOLS.md`, to yield `K` rather than `Int`). This keeps the raw table hidden
   behind the VM and matches how strings/arrays expose primitives.
2. **Expose entries table read builtins.** A `MapIter` written in the language over `cap`,
   `MAP_ENTRIES_OFFSET`, and a raw two-u64-slot read builtin. More language code, fewer new builtins,
   but leaks the layout into the prelude.

Prefer (1): a small, opaque native cursor keeps the layout in one place.

Because keys are strings today (`NON_STRING_MAP_KEYS.md` generalizes this), `__map_iter_key` returns
the key string section (reference counted, retained on yield).

## Steps

1. VM: add `__map_iter_start`/`__map_iter_valid`/`__map_iter_key`/`__map_iter_value`/`__map_iter_next`
   builtins over the entries table, skipping `MAP_EMPTY_KEY` slots. A cursor is a slot index; "valid"
   is "cursor < cap and points at (or has advanced to) an occupied slot". Regenerate opcode docs.
2. Compiler: register the builtins (`Builtin` variants, `from_name`/`name`/arg-count/return-type,
   codegen dispatch), following the map-builtin precedent.
3. Prelude: `type MapIter[K, V]` holding the map and a cursor, conforming to `Iterator[K]` (yielding
   keys). Depends on `GENERIC_PROTOCOLS.md` for `Iterator[K]`; until then, key type can be pinned to
   `String`.
4. `for` over a map: make `for k in m` construct a `MapIter` (like arrays/lists get `ArrayIter`), so
   the loop yields keys. Add `keys(m) -> List[K]` and `values(m) -> List[V]` prelude helpers built on
   the iterator, and optionally `entries(m)` yielding a `(K, V)` pair type once tuples/pairs exist.
5. RC: a yielded key is a borrowed reference into the map, so retain it on `next` (like `ArrayGet`),
   and the iterator holds a reference to the map (retained at `iter`, released when the iterator drops)
   so the map is not freed mid-iteration.
6. Tests: build a map, iterate keys, collect into a list, assert the set (order is unspecified;
   compare as a set or sort); iterate an empty map yields nothing; iterating while the only other
   reference is dropped does not free the backing early; both fold modes.

## Notes

- Iteration order is unspecified (open-addressing slot order); document it and have tests be
  order-insensitive.
- Mutating a map during iteration (growing it) invalidates cursors; document as undefined for now, as
  most languages do, rather than adding modification-detection.
