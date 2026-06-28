

# ⚡ **Fused Instructions**

### 🔧 **Purpose**

Optimize sequences of instructions by **combining them into single closures** to reduce:

* Dispatch overhead
* Redundant register/memory traffic

---

### ✅ **How It Works**

#### 🔹 Representation

```rust
struct ExecutableInstruction {
    instruction: Instruction, // for symbolic/debugging/logging
    exec: Box<dyn FnMut(&mut VmState)>,
}
```

* `instruction` holds metadata (`Fused { id }` or equivalent)
* `exec` holds actual behavior, including fused logic

---

### 🔁 **Fusion Process**

1. **Detection Pass**:

   * Scan for patterns (e.g., `Load`, `Add`, `Store`)
   * Check for non-contiguous but interference-free sequences

2. **Transform Plan**:

   ```rust
   enum Transform {
       Replace { index, new_instr },
       Remove { index },
   }
   ```

3. **Application Pass**:

   * Apply all transformations in a single pass
   * Compact code if needed (remove `NoOp`s)

4. **Optional**: Maintain a debug ID (`id: u32`) in `instruction` for tracing

---

### 🔍 **Fusion Examples**

* `Load + Add + Store` → `exec = |vm| { ... }`
* `Cmp + BranchIf` → fused conditional jump
* Loop unrolling or tail-recursion fusion (future)

---

### 🧠 **Design Benefits**

* No need for new opcodes or enum variants (Would bloat the instruction set extremely due to huge number of variants)
* Fully safe in Rust, compared to native JIT
* Fusion logic isolated in preprocessing, VM stays minimal
* Allows performance tuning without altering base instruction set

---

---

## Relationship to the pattern rewrite engine

Fusion is one ruleset of a generic pattern-recognition-and-replacement engine, not a
standalone pass. That engine matches a pattern and replaces it, and is meant to be reused
across levels (IR, bytecode, and possibly AST). Fused instructions are the bytecode-level
ruleset built on it. Detection here (match a sequence, check interference-free) is the same
match-and-replace the engine provides, so fusion should be implemented on top of it rather
than as bespoke scanning. A dedicated plan for the engine will sit alongside this doc.
