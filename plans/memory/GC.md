# VM Memory Management and Optional GC Design Notes

> Source: folded from a design conversation (pointer-register bank + optional tracing GC focus).
> Reconciled view + decisions live in [OVERVIEW.md](OVERVIEW.md).

## Context

The VM currently uses:

* A register-based design.
* Separate raw/value registers and pointer registers.
* Heap allocations represented as memory sections.
* Pointers represented as section indices / handles, not raw host pointers.
* Function calls via VM call frames.
* No language-level stack assumption required.
* Manual allocation/deallocation already exists.
* The intended source language may later add optional ownership/move semantics, but that is a language/compiler-level concern, not something the VM should depend on.

The goal is to support optional GC for cases where manual ownership becomes awkward, especially cyclic/self-referential structures and user-defined data structures, while keeping non-GC/math-heavy code fast.

---

# Problems to Solve

## 1. Avoid GC overhead on normal arithmetic

Originally, if all registers could hold either integers or pointers, then every instruction that overwrites a register would need to update metadata like `is_ref`.

Example:

```text
R3 contains a pointer
AddU64 R3, R1, R2
```

The VM would need to know that `R3` is no longer a root.

That adds overhead to almost every instruction.

## Conclusion

Use a separate pointer register bank.

```rust
raw: [u64; MAX_REGISTERS],
ptr: [u64; MAX_REGISTERS],
```

Arithmetic instructions only write raw registers. Pointer instructions only write pointer registers.

This means:

* Math has no GC bookkeeping.
* GC scans only pointer registers.
* Mistakes can be caught by instruction typing / verifier rules.
* Pointer liveness is explicit and local to pointer-aware instructions.

---

## 2. Decide what a “pointer” means

The VM does not use raw host pointers. It uses heap section indices.

This is good for GC.

A VM pointer can be:

```text
section_idx
```

or preferably:

```text
handle = section_idx + 1
```

with:

```text
0 = null
```

This avoids needing `Option<u64>` everywhere.

Optional improvement:

```text
handle = TAG | (section_idx + 1)
```

Using a high-bit tag makes conservative scanning safer because random data is less likely to look like a valid pointer.

---

## 3. Decide how the GC discovers references inside heap sections

This is the central design problem.

There are several viable approaches.

---

# Approach A: Type/Layout Table

Each section has a type/layout id.

```rust
enum SectionKind {
    Raw,
    Typed { type_id: u32 },
}
```

A global type table says which word offsets contain pointers.

Example:

```text
type_id = ConsCell
word 0 = pointer
word 1 = pointer
```

GC scans only known pointer slots.

## Pros

* Precise.
* Fast scanning.
* Common in real VMs/runtimes.
* Ref-aware memcpy can use the layout.
* Easy to reason about once layouts exist.

## Cons

* Requires known layouts.
* Less flexible for arbitrary byte blobs.
* More compiler/type-system involvement.
* Harder if the language wants “pointers anywhere” inside memory sections.

## Best fit

Good for typed objects, structs, arrays, language-generated data, future ownership optimizations.

---

# Approach B: Fully Conservative Section Scan

Assume any aligned 8-byte word in a section might be a pointer.

During GC:

* scan every 8-byte word;
* if it decodes to a valid handle, treat it as a reference.

## Pros

* Very simple.
* No per-store metadata.
* No type table needed.
* Flexible: references can live anywhere.

## Cons

* False positives can keep objects alive accidentally.
* Scans entire sections.
* Needs tagged handles to be robust.
* Not precise.

## Best fit

Useful as an early prototype or debug/stress mode.

---

# Approach C: Per-Section Pointer Index Set

Each section tracks which word indices contain pointers.

Example:

```rust
ptr_words: HashSet<usize>
```

or a bitmap:

```rust
ptr_bitmap: BitSet
```

When `StoreRef` writes a pointer at offset 40, the section records:

```text
word_index = 40 / 8
```

## Pros

* Flexible.
* Precise if maintained correctly.
* No fixed type layout needed.

## Cons

* Every ref store must update the set.
* Overwrites must remove old pointer metadata when needed.
* Ref-aware memcpy/memset become tricky.
* Raw writes can invalidate metadata.
* Easy to get subtly wrong.

## Best fit

Maybe useful if raw writes are forbidden on pointer-capable sections and every ref write goes through controlled instructions.

---

# Approach D: Card Marking + Lazy Precise Bitmap

Each pointer-capable section has coarse cards.

Example:

```text
1 card = 512 bytes = 64 words
```

Metadata:

```rust
enum SectionKind {
    Raw,
    DynamicRefs,
}

struct VmMemorySection {
    kind: SectionKind,
    bytes: Vec<u8>,

    ptr_cards: BitSet,          // coarse: maybe contains refs
    ptr_bitmap: Option<BitSet>, // precise: word-level refs, rebuilt lazily
    needs_rescan: bool,
}
```

When `StoreRef` writes a pointer:

* write the handle;
* mark the corresponding card dirty/maybe-pointer;
* set `needs_rescan = true`.

At GC time:

* for dirty cards, scan aligned words;
* decode valid handles;
* rebuild/update the precise bitmap;
* use the bitmap to traverse references.

## Pros

* Flexible: pointers can be anywhere aligned.
* Low runtime overhead.
* Avoids updating exact maps on every overwrite.
* Ref-aware memcpy can simply dirty affected cards.
* GC does the precise rebuild later.
* Similar in spirit to real VM card tables / remembered sets.

## Cons

* More metadata than full conservative scan.
* GC is more complex.
* Requires careful handling of raw writes/memcpy/memset.
* Still benefits from tagged handles.

## Best fit

Probably the best flexible model for this VM if avoiding fixed layouts is important.

---

# Recommended Direction

Use a hybrid model:

```rust
enum SectionKind {
    Raw,
    DynamicRefs,
    Typed { type_id: u32 },
}
```

## Raw

For plain bytes / POD.

* No GC scanning.
* Raw memcpy/memset/load/store allowed.
* Cannot contain GC references.

## DynamicRefs

For flexible GC-managed memory.

* Pointers may exist at any 8-byte aligned word.
* `StoreRef` / `MemcpyRef` mark cards dirty.
* GC lazily rebuilds pointer bitmaps from dirty cards.
* Raw writes should either be forbidden or conservatively dirty affected cards.

## Typed

For compiler-known layouts.

* Uses type table / pointer bitmap.
* Fastest and most precise.
* Good for future language-owned structs, arrays, closures, frames, etc.

This lets the VM support both:

* “just works” dynamic GC memory;
* optimized typed GC memory later.

---

# Alignment Policy

Use 8-byte alignment as a VM rule.

## Rules

* GC references occupy 8 bytes.
* `*Ref` load/store offsets must be divisible by 8.
* Pointer-capable sections should have sizes rounded/padded to 8.
* Card and bitmap calculations operate on words, not bytes.

## Why

* GC can scan by word.
* Handles fit in `u64`.
* Ref-aware memcpy is simpler.
* Atomic operations become easier later.
* Most VMs/runtimes assume word-aligned objects or values.

---

# Pointer Registers and Function Calls

Pointer registers should be handled similarly to raw registers.

Current call convention copies raw argument registers and raw return registers.

Pointer side should mirror this.

On call:

```rust
new_frame.registers.ptr[1..4].copy_from_slice(&old_frame.registers.ptr[1..4]);
```

On return:

```rust
new_frame.registers.ptr[0] = old_frame.registers.ptr[0];
```

GC roots are:

```text
all pointer registers in live frames
```

Specifically:

```rust
frame_stack[..=stack_top]
```

Do not scan spare allocated frame capacity.

---

# GC Algorithm

Start with:

```text
precise/non-moving/stop-the-world mark-sweep
```

## Why non-moving?

Because VM pointers are section handles. Moving/compacting is possible later, but not needed initially.

Non-moving GC avoids:

* pointer updates;
* forwarding pointers;
* relocation tables;
* object pinning problems.

## Mark phase

1. Start from roots:

   * pointer registers of live call frames;
   * optional pinned roots/globals/FFI roots.

2. Decode handles:

   * `0` means null;
   * non-zero maps to section index.

3. For each reachable section:

   * mark section;
   * if `Raw`, scan nothing;
   * if `Typed`, scan using layout table;
   * if `DynamicRefs`, scan using pointer bitmap / cards.

4. Push discovered child section handles onto worklist.

## Sweep phase

For each allocated section:

* if not marked, free it;
* if marked, clear mark for next cycle.

---

# Write Barrier

For the first non-moving mark-sweep GC, the write barrier can be no-op.

But keep the conceptual hook:

```rust
fn write_barrier(dst_section: usize, offset: usize) {
    // no-op for simple mark-sweep
}
```

For `DynamicRefs`, `StoreRef` should still mark cards:

```rust
section.mark_card(offset, 8);
section.needs_rescan = true;
```

Later, write barriers become useful for:

* generational GC;
* incremental GC;
* remembered sets;
* cross-arena references.

---

# Raw vs Ref Instructions

Ref instructions should use pointer registers consistently.

Examples:

* `LoadRef` destination should be `PtrRegisterType`.
* `StoreRef` source should be `PtrRegisterType`.
* Base section handle should be `PtrRegisterType`.
* Offset can be raw integer register or immediate.

Prefer this shape:

```text
LoadRef  Pdst, [Pbase + Ioffset]
StoreRef [Pbase + Ioffset], Psrc
```

Raw instructions should not accidentally move pointers.

---

# Verifier Rules

A loader-time or compiler-time verifier should enforce:

## Register rules

* Arithmetic/logical ops cannot write pointer registers.
* Ref load/store destination/source must be pointer registers.
* Memory base for section access must be pointer register.

## Alignment rules

* Ref load/store offsets must be 8-byte aligned where statically known.
* Dynamic offset ref ops may need runtime check unless compiler proves alignment.

## Section-kind rules

* Raw writes to `Raw` sections are allowed.
* Ref writes to `Raw` sections are forbidden.
* Raw writes to `DynamicRefs` are either:

  * forbidden; or
  * allowed but must dirty affected cards.
* Raw writes to `Typed` sections should generally be forbidden unless explicitly layout-safe.
* `MemcpyRaw` on pointer-capable sections is unsafe unless it dirties/rebuilds metadata.
* `MemcpyRef` / `MemcpyTyped` should be used for pointer-capable sections.

---

# Memory Section Changes

Current:

```rust
pub struct VmMemorySection {
    bytes: Vec<u8>,
}
```

Potential next version:

```rust
pub enum SectionKind {
    Raw,
    DynamicRefs,
    Typed { type_id: u32 },
}

pub struct VmMemorySection {
    kind: SectionKind,
    bytes: Vec<u8>,

    // For GC:
    marked: bool,

    // For DynamicRefs:
    ptr_cards: BitSet,
    ptr_bitmap: Option<BitSet>,
    needs_rescan: bool,
}
```

Alternatively, keep marks in `VmHeap` as a parallel vector:

```rust
mark_bits: Vec<bool>
```

That avoids bloating each section and can be cache-friendlier.

---

# Heap Changes

Current:

```rust
pub struct VmHeap {
    memory_sections: Vec<VmMemorySection>,
    freed_sections: Vec<usize>,
}
```

Possible:

```rust
pub struct VmHeap {
    memory_sections: Vec<VmMemorySection>,
    freed_sections: Vec<usize>,
    mark_bits: Vec<bool>,
    allocated_bytes: usize,
    gc_threshold: usize,
}
```

Allocation API:

```rust
fn alloc_raw(&mut self, n: usize) -> Result<usize, VmExecutionError>;

fn alloc_dynamic_refs(&mut self, n: usize) -> Result<usize, VmExecutionError>;

fn alloc_typed(
    &mut self,
    type_id: u32,
    n: usize,
) -> Result<usize, VmExecutionError>;
```

Existing `alloc(n)` can initially mean `alloc_raw(n)`.

---

# Freeing and Double-Free

Current fix:

```rust
fn free(&mut self, idx: usize) -> Result<(), VmExecutionError> {
    let section = self
        .memory_sections
        .get_mut(idx)
        .ok_or(VmExecutionError::NullPointerException)?;

    if section.is_empty() {
        return Err(VmExecutionError::NullPointerException);
    }

    *section = VmMemorySection::new_with_bytes(Vec::new());
    self.freed_sections.push(idx);

    Ok(())
}
```

This prevents duplicate free-list entries.

Possible improvement:

```rust
VmExecutionError::DoubleFree
```

rather than `NullPointerException`.

---

# Safepoints

GC should not run at arbitrary instruction boundaries unless the VM is designed for that.

Good safepoints:

* allocation;
* function call;
* return;
* explicit `GcStart`;
* maybe loop backedge later.

Allocation safepoint is the most important.

Pseudo:

```rust
fn alloc_dynamic_refs(&mut self, n: usize) -> Result<usize, VmExecutionError> {
    if self.gc_enabled && self.allocated_bytes > self.gc_threshold {
        self.collect();
    }

    ...
}
```

Depending on borrow structure, collection may need to live at executor level, not heap level, because roots live in call frames/registers.

---

# Ref-Aware Memcpy / Memset

## Raw memcpy

Only safe for `Raw`.

## Ref memcpy

For `DynamicRefs`:

* copy bytes;
* dirty destination cards;
* set `needs_rescan`.

For `Typed`:

* if layout has no pointers, raw copy is safe;
* otherwise copy and apply pointer metadata/barrier rules.

## Memset zero

For pointer-capable sections:

* zeroing refs is safe;
* metadata can either be cleared precisely or marked dirty and rebuilt during GC.

## Memset non-zero

For pointer-capable sections:

* should probably be forbidden unless explicitly intended.
* arbitrary bytes can create fake handles if conservative/tagged scanning is used.

---

# Null and Handle Encoding

Recommended:

```rust
const NULL_HANDLE: u64 = 0;

fn encode_handle(idx: usize) -> u64 {
    (idx as u64) + 1
}

fn decode_handle(handle: u64) -> Option<usize> {
    if handle == 0 {
        None
    } else {
        Some((handle - 1) as usize)
    }
}
```

Optional tagged handle:

```rust
const HANDLE_TAG: u64 = 0xA5 << 56;
const HANDLE_PAYLOAD_MASK: u64 = 0x00FF_FFFF_FFFF_FFFF;

fn encode_handle(idx: usize) -> u64 {
    HANDLE_TAG | ((idx as u64) + 1)
}

fn decode_handle(handle: u64) -> Option<usize> {
    if (handle & !HANDLE_PAYLOAD_MASK) != HANDLE_TAG {
        return None;
    }

    let raw = handle & HANDLE_PAYLOAD_MASK;
    if raw == 0 {
        None
    } else {
        Some((raw - 1) as usize)
    }
}
```

Tagged handles are especially useful for conservative/dynamic scanning.

---

# Caveats

## 1. Raw writes into pointer-capable memory

This is the main unsoundness risk.

If raw writes can overwrite pointer slots without updating metadata, GC can:

* retain garbage forever;
* or miss live references and free reachable sections.

Solution:

* forbid raw writes on pointer-capable sections; or
* make raw writes dirty cards conservatively.

## 2. Section index reuse

If section indices are reused, stale handles can point to new objects.

This is already possible with manual memory management.

GC does not make it worse, but conservative scanning can make stale values meaningful.

Possible future fix:

* generational handles;
* handle table with generation counters;
* tagged handle payload contains `(index, generation)`.

Example:

```text
handle = tag | generation | index
```

This catches use-after-free more reliably.

## 3. Conservative false positives

If using conservative scanning, random data can look like a valid pointer.

Tagged handles reduce this.

Precise layout/bitmap scanning avoids it.

## 4. Alignment

Allowing refs at arbitrary byte offsets makes everything harder.

Strongly prefer:

* refs are exactly 8 bytes;
* refs live only at 8-byte-aligned offsets.

## 5. Moving GC

A moving/compacting GC is not needed initially.

If added later, the current handle-based design helps, but section index reuse and handle indirection need more structure.

Possible future:

* stable handles into a handle table;
* section storage can move internally;
* handles remain stable.

## 6. Cross-thread references

Best rule for now:

```text
No cross-thread GC refs.
```

Thread communication should happen through explicit shared pools / atomic exchange instructions.

If shared GC refs are ever added, they need:

* shared heap;
* synchronization;
* cross-thread barriers;
* clear ownership/transfer rules.

## 7. FFI

If host code can hold VM references, add pinned roots.

```text
PinRoot(handle)
UnpinRoot(handle)
```

GC must scan pinned roots.

---

# Suggested Implementation Order

## Step 1: Clean pointer instruction typing

* Ensure all ref load destinations are `PtrRegisterType`.
* Ensure all ref store sources are `PtrRegisterType`.
* Keep raw and pointer register banks separate.

## Step 2: Add null handle encoding

* Reserve `0 = null`.
* Store section handles as `idx + 1`.
* Wrap encoding/decoding in helper functions.

## Step 3: Add section kind

```rust
Raw
DynamicRefs
Typed { type_id }
```

Initially, only implement `Raw` and `DynamicRefs`.

## Step 4: Add alignment rules

* Enforce 8-byte offsets for ref ops.
* Pad pointer-capable allocations to 8 bytes.

## Step 5: Add dynamic-ref metadata

For `DynamicRefs` sections:

* card bitset;
* optional precise bitmap;
* dirty flag.

## Step 6: Add root scanning

Scan:

* live frame pointer registers;
* pinned roots if any.

Do not scan:

* raw registers;
* inactive frames;
* free-list capacity;
* language-level eviction tables unless explicitly exposed as roots.

## Step 7: Implement simple mark-sweep

* Mark from roots.
* For `DynamicRefs`, scan card/bitmap metadata.
* Sweep unreachable sections.

## Step 8: Add explicit GC instructions

Useful instructions:

* `GcStart`
* `GcEnable`
* `GcDisable`
* `GcSetThreshold`

## Step 9: Add verifier

Enforce:

* register class correctness;
* section kind correctness;
* ref alignment;
* raw/ref instruction separation.

## Step 10: Add typed layouts later

Once dynamic GC works, add `Typed { type_id }` for optimization.

Typed layouts can support:

* structs;
* arrays;
* closures;
* frame objects;
* ownership-optimized packed data.

---

# Likely Final Architecture

```text
VM registers:
    raw[]  -> integers/floats/bits
    ptr[]  -> GC/manual heap handles

Heap:
    Vec<VmMemorySection>
    free-list
    mark bits
    allocated byte counters

Section kinds:
    Raw
    DynamicRefs
    Typed(type_id)

Pointers:
    u64 handles
    0 = null
    handle = section_idx + 1
    optional high-bit tag

GC:
    optional
    stop-the-world
    non-moving
    mark-sweep
    roots from pointer regs
    scans DynamicRefs via cards/bitmaps
    scans Typed via type layouts
    ignores Raw

Safety:
    verifier prevents wrong instruction/section combinations
    ref offsets aligned to 8 bytes
    raw writes into ref-capable memory forbidden or dirty cards
```

---

# Main Conclusion

The pointer register bank solves the biggest performance problem: math no longer needs to care about GC.

The next major decision is how heap sections describe internal references.

The most flexible and still practical design is:

```text
DynamicRefs sections + 8-byte alignment + card marking + lazy pointer bitmap rebuild
```

Then later add:

```text
Typed sections + layout table
```

for optimized compiler-known objects.

This keeps the VM low-overhead, avoids baking language-level ownership assumptions into the VM, and gives a path from simple GC prototype to a more precise and optimized runtime.
