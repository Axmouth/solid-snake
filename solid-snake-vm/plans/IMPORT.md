
---

# 📦 **Imports (and Reload Support)**

### 🔧 **Purpose**

Enable modules to reference and invoke symbols (functions, data) from other modules in a **dynamic**, **link-time-resolved**, and **hot-reloadable** way.

---

### ✅ **Core Concepts**

#### 🔹 `ImportEntry`

Describes a required symbol by name and kind:

```rust
struct ImportEntry {
    name: String, // or SymbolRef { module, name }
    kind: SymbolKind, // Function, Data, etc.
}
```

#### 🔹 `ExportEntry`

Describes a provided symbol:

```rust
struct ExportEntry {
    name: String,
    kind: SymbolKind,
    offset: usize, // instruction offset in the code section
}
```

#### 🔹 Import Usage in Bytecode

* Bytecode uses `CallImport(index)` or similar instruction.
* Compiler maps symbolic names to import table indices during compilation.

---

### 🔄 **Linking and Resolution**

1. During module loading:

   * Imports are matched against available exports from other modules.
   * Each resolved symbol is converted into a closure (or address).
2. `CallImport(idx)` is replaced with an executable closure that performs the call.

---

### ♻️ **Hot Reload Support**

**Goals**: update live references to symbols from reloaded modules.

#### 🔸 Requirements:

* Each module keeps a **jump table** for import calls.
* Resolved imports are stored per-module and used by `CallImport` closures.
* A **dependency graph** tracks which module depends on which.

#### 🔸 On Reload:

1. Recompile/reload the target module.
2. Update all jump table entries in dependent modules.
3. Optional: Invalidate or reprocess pre-fused instructions if affected.

---

### ✅ **Design Advantages**

* No string matching or dynamic lookups at runtime.
* Symbols resolved once at load time.
* Hot reloadable with controlled entry point updates.
* Simple and language-agnostic.

---
---

## Mined additions: cross-module calls, relocation, hot reload

Cross-module call instruction should be named to avoid collision with this VM's existing
meaning of "indirect" (a jump or call whose target comes from a register). So use `CallImport`
or `CallExtern`, not `CallIndirect`. Do not add a cross-module `JumpImport`. Cross-module goto
breaks module boundaries, stack frames, validation, and unloading, and calls already express the
useful abstraction. Cross-module calls yes, cross-module jumps no.

Three linking approaches:
- One-time relocation. At load time, append the module's code, adjust local jumps by the base,
  resolve imports, and patch `CallImport` into direct calls. Fastest at runtime, hardest to hot
  reload, needs reverse metadata to unload or replace.
- Import call table. `CallImport import_id` dispatches through a resolved per-module table.
  Slightly slower, but replacing an export updates a table entry instead of every call site, so
  hot reload is easy.
- Hybrid. Start with the table, optionally patch stable imports to direct calls later.

Hot-reload metadata to keep even if reload is not implemented yet: per module, the owned code
range, resolved imports, exported symbols, dependencies and dependents, and applied relocation
records. With a call table, reload updates target entries without rewriting code. With direct
patching, dependents may need repatching.

Near-term order: add module metadata sections, add `CallImport` only, build a loader registry
that resolves imports and exports and reports unresolved symbols, then keep enough metadata for
later unloading and reloading.
