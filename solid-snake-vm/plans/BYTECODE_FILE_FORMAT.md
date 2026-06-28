
# 📄 **Bytecode File Format**

### 📦 **Structure**

```rust
struct BytecodeModule {
    code: Vec<u8>, // raw bytecode
    instruction_map: Vec<ExecutableInstruction>, // built at load
    imports: Vec<ImportEntry>,
    exports: Vec<ExportEntry>,
    metadata: Option<ModuleMetadata>,
}
```

---

### 🔍 **Key Components**

#### 🔸 Code Section

* Raw instructions, encoded as bytes.
* Parsed into `ExecutableInstruction`s during loading.

#### 🔸 Import/Export Tables

* Self-describing symbol interfaces.
* Enables linking and introspection.

#### 🔸 Instruction Map

* Generated during preprocessing.
* Includes decoded, pre-executed closures.

#### 🔸 Metadata

Optional:

* Source map (for debugger)
* Bytecode version
* Build info

---

### 🔄 **Linking and Relocation**

* Imports resolved at load time.
* No runtime relocation unless hot-reloading.
* Optional relocation table for address-based patching if needed.

---

### ✅ **Design Principles**

* Modular and self-contained
* No runtime parsing required
* Format extensible (e.g., for debug info)
* Supports cold and hot loading

---

---

## Mined additions: sections, header, ordering

Concrete section set to grow into (not all needed for v1):

```text
HEADER CODE RODATA DATA IMPORTS EXPORTS TYPES FUNCTIONS DEBUG SYMBOLS RELOCATIONS
```

Header fields: magic, bytecode version, target VM version, flags. Exports may target a
function id, an instruction index, or a byte offset. Imports carry a local numeric id plus an
optional module name and a symbol name, so the compiler turns symbolic imports into small ids
the loader resolves.

Loading and optimization ordering, so metadata survives rewrites: resolve and validate module
structure first, run local optimization and fusion second, finalize instruction indices and
exports last. A possible pipeline: parse, validate, decode, offsets to temporary indices,
resolve local labels, resolve imports and exports, optional fusion, compact and remove noops,
build one old-to-new remap, patch jumps and calls, generate executable closures, register
module.

Open question: are bytecode files portable and stable artifacts, or internal compiler outputs.
Stability costs design effort, so decide before investing.
