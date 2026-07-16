# Non-string map keys

Maps key on strings only: the native map hashes key bytes with FNV-1a and compares by the key string's
content, and the map descriptor always traces the key as a reference. This generalizes keys to other
types (Int first, then user types) via `Hash` and `Eq` protocols, so `Map[Int, V]` and
`Map[Point, V]` work.

## Where it stands

Native map (`solid-snake-vm/.../memory.rs:60`): entries are `(key section index, value)` pairs; the
key is always a heap string section, hashed by `fnv1a(bytes)` (`builtins.rs:167`) and compared by
content in `map_probe`. `release_cascade` traces the key as a reference (always) and the value when
`value_ref` is set. The compiler side keys map operations by receiver type in `builtin_for_call` and
carries `IntermediateType::Map { key, value }`.

## Design

Two axes must generalize: hashing (bytes to a u64) and equality (slot match). Model them as protocols
the key type must satisfy:

```
protocol Hash:
    def hash(self) -> Int

protocol Eq:
    def eq(self, other: Self) -> Bool
```

- **Int keys (first step, no user protocols needed):** an `Int` key is stored inline in the entry's
  key slot (not a heap section), hashed by a fixed integer hash, compared by value. This needs the map
  to know whether keys are inline scalars or heap references, so it can (a) hash correctly, (b) compare
  correctly, and (c) not trace an inline key as a reference in `release_cascade`. Add a `key_ref` flag
  to the map object beside `value_ref` (a new `MAP_KEY_REF_OFFSET`), and branch hashing/compare/tracing
  on it.
- **User-type keys (later):** the key type conforms to `Hash` + `Eq`; the map calls the type's
  `hash`/`eq` (dispatched like any method) to place and match. Requires generic protocols
  (`GENERIC_PROTOCOLS.md`) and a way for the native map to call back into a language method (or lower
  map ops that need user hashing into language-level code rather than a pure builtin).

Start with Int keys (self-contained, high value: counters, id maps), then user keys once generic
protocols land.

## Steps (Int keys first)

1. VM: add `MAP_KEY_REF_OFFSET` and a `key_ref` flag on the map object (1 for heap-string keys, 0 for
   inline Int keys). `map_new` sets it from the key type. Update `fnv1a`-based hashing to hash the
   inline Int directly when `key_ref` is 0 (a scalar hash such as a mix/multiply), and content-hash the
   string when 1. Update `map_probe` compare to value-compare inline keys. Update `release_cascade`
   (`memory.rs:~206`) to trace the key only when `key_ref` is 1. Regenerate opcode docs.
2. Descriptor: the universal map descriptor currently assumes a reference key; make key tracing depend
   on the object's `key_ref` flag (read it in `release_cascade`, like `value_ref`).
3. Compiler: `map()` construction and `set`/`get`/`has` dispatch already thread the key type; pass the
   key-is-reference decision into `map_new`. `m[k]` for an Int key passes the Int directly as the key
   slot value.
4. Tests: `Map[Int, String]` set/get/has/len/update; collisions (keys that hash to the same slot);
   growth; RC of values with Int keys (no key leak, values freed); `Map[Int, Int]` (no references at
   all); both fold modes.

## Steps (user-type keys, later)

1. Land `GENERIC_PROTOCOLS.md` so `Hash`/`Eq` can be required of the key type.
2. Decide the callback path: either the VM invokes the key type's `hash`/`eq` (like the `Delete`
   finalizer is invoked from `DecRef`), or map operations on user keys lower to a language-level map
   implementation that calls `hash`/`eq` directly. The finalizer precedent (`descriptor.finalizer`
   re-entrantly called) shows the VM-callback path is feasible.
3. Provide default `Hash`/`Eq` for the built-in scalar and string types so common keys work without
   the user writing them.
4. Tests: a user `type Point(Hash, Eq)` as a key; equal-but-distinct instances collide correctly;
   both fold modes.

## Notes

- Keep the sentinel discipline: `MAP_EMPTY_KEY = u64::MAX` must never collide with a real inline Int
  key. Reserve it (an Int key of `u64::MAX` is the one forbidden value, or shift the sentinel to an
  out-of-band marker per slot).
- Hashing quality matters little at this scale; a simple, well-mixed integer hash is fine.
