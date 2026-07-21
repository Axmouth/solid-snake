use super::builtins::{BuiltinHandler, BuiltinRegistry};
use super::handles::{FileSystem, HandleKind, HandleTable, Network, Resource, SavedContext};
use super::opcode_decoder::RegisterValue;
use crate::executor::ext::{VmExecutionError, VmExecutorExt};
use crate::opcodes::{DecodedInstruction, OpCode};

// TODO : thread related logic. Shared memory with atomic access. Ability to fork and run more instances on threads.

/// Frames pre-allocated up front. Each `CallFrame` is two register banks of `MAX_REGISTERS`
/// `u64`s (about 2 KiB), so this is the baseline frame-stack footprint. The stack grows on
/// demand in `FRAME_ALLOCATION_CHUNK` steps (see `function.rs`), so this stays small. Kept
/// modest deliberately: at 2^16 it reserved ~128 MiB up front, which is wasteful natively and
/// prohibitive in a browser tab.
pub const INITIAL_FRAMES_CAPACITY: usize = 1024;

/// How many global cells exist. Small and fixed: cells are a thin primitive for prelude-level
/// singletons, not a general global-variable story.
pub const GLOBAL_CELLS: usize = 64;

/// How many frames a fresh coroutine context starts with. Deliberately small (a task is cheap),
/// the on-demand growth in `callfn` extends deep tasks.
pub const CONTEXT_INITIAL_FRAMES: usize = 8;

pub trait VmMemorySectionExt {
    fn is_empty(&self) -> bool;
    fn len(&self) -> usize;

    fn dereference_bytes(&self) -> Result<&[u8], VmExecutionError>;
    fn bytes_n(&self, n: usize) -> Result<&[u8], VmExecutionError>;
    fn bytes_with_offset(&self, offset: usize) -> Result<&[u8], VmExecutionError>;
    fn bytes_n_with_offset(&self, n: usize, offset: usize) -> Result<&[u8], VmExecutionError>;

    fn dereference_bytes_mut(&mut self) -> Result<&mut [u8], VmExecutionError>;
    fn bytes_n_mut(&mut self, n: usize) -> Result<&mut [u8], VmExecutionError>;
    fn bytes_with_offset_mut(&mut self, offset: usize) -> Result<&mut [u8], VmExecutionError>;
    fn bytes_n_with_offset_mut(
        &mut self,
        n: usize,
        offset: usize,
    ) -> Result<&mut [u8], VmExecutionError>;

    // TODO: stats method
    // section, allocated bytes, freed slots, allocations, etc
}

#[derive(Debug, Clone)]
pub struct VmMemorySection {
    bytes: Vec<u8>,
}

impl VmMemorySection {
    fn new_with_bytes(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    fn check_bounds(&self, offset: usize, size: usize) -> Result<(), VmExecutionError> {
        match offset.checked_add(size) {
            Some(end) if end <= self.bytes.len() => Ok(()),
            _ => Err(VmExecutionError::SegmentationFault),
        }
    }
}

impl VmMemorySectionExt for VmMemorySection {
    fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn dereference_bytes(&self) -> Result<&[u8], VmExecutionError> {
        Ok(&self.bytes)
    }

    fn bytes_n(&self, n: usize) -> Result<&[u8], VmExecutionError> {
        self.bytes
            .get(..n)
            .ok_or(VmExecutionError::SegmentationFault)
    }

    fn bytes_with_offset(&self, offset: usize) -> Result<&[u8], VmExecutionError> {
        self.bytes
            .get(offset..)
            .ok_or(VmExecutionError::SegmentationFault)
    }

    fn bytes_n_with_offset(&self, n: usize, offset: usize) -> Result<&[u8], VmExecutionError> {
        self.check_bounds(offset, n)?;
        self.bytes
            .get(offset..offset + n)
            .ok_or(VmExecutionError::SegmentationFault)
    }

    fn dereference_bytes_mut(&mut self) -> Result<&mut [u8], VmExecutionError> {
        Ok(&mut self.bytes)
    }

    fn bytes_n_mut(&mut self, n: usize) -> Result<&mut [u8], VmExecutionError> {
        self.bytes
            .get_mut(..n)
            .ok_or(VmExecutionError::SegmentationFault)
    }

    fn bytes_with_offset_mut(&mut self, offset: usize) -> Result<&mut [u8], VmExecutionError> {
        self.bytes
            .get_mut(offset..)
            .ok_or(VmExecutionError::SegmentationFault)
    }

    fn bytes_n_with_offset_mut(
        &mut self,
        n: usize,
        offset: usize,
    ) -> Result<&mut [u8], VmExecutionError> {
        self.bytes
            .get_mut(offset..offset + n)
            .ok_or(VmExecutionError::SegmentationFault)
    }
}

pub trait VmHeapExt {
    // Allocates a memory section of n size and returns a "pointer" to it, the index of that sectiom
    fn alloc(&mut self, n: usize) -> Result<usize, VmExecutionError>;

    // Frees memory section inhabiting "point" (index)
    fn free(&mut self, idx: usize) -> Result<(), VmExecutionError>;

    // Returns a reference to the section
    fn section(&self, idx: usize) -> Result<&VmMemorySection, VmExecutionError>;
    fn section_mut(&mut self, idx: usize) -> Result<&mut VmMemorySection, VmExecutionError>;
}

#[derive(Debug, Clone)]
pub struct VmHeap {
    memory_sections: Vec<VmMemorySection>,
    freed_sections: Vec<usize>,
    /// Total allocations over the run, only under `vm-counters`. Unlike `section_count`, this counts
    /// every `alloc` including those that reuse a freed slot, so it measures allocation traffic (what
    /// reference-count elision would reduce), not live sections.
    #[cfg(feature = "vm-counters")]
    alloc_count: u64,
}

impl VmHeap {
    pub fn new() -> Self {
        Self {
            freed_sections: Vec::new(),
            memory_sections: Vec::new(),
            #[cfg(feature = "vm-counters")]
            alloc_count: 0,
        }
    }

    /// Number of allocated section slots, including freed-and-reusable ones. Stays flat when
    /// allocations are freed and reused, so it is a proxy for whether memory is being reclaimed.
    pub fn section_count(&self) -> usize {
        self.memory_sections.len()
    }

    /// Total allocations over the run (only meaningful under `vm-counters`).
    #[cfg(feature = "vm-counters")]
    pub fn alloc_count(&self) -> u64 {
        self.alloc_count
    }
}

impl VmHeapExt for VmHeap {
    fn alloc(&mut self, n: usize) -> Result<usize, VmExecutionError> {
        #[cfg(feature = "vm-counters")]
        {
            self.alloc_count += 1;
        }
        let memory_block: Vec<u8> = vec![0; n];
        let new_section = VmMemorySection::new_with_bytes(memory_block);
        if let Some(idx) = self.freed_sections.pop() {
            self.memory_sections[idx] = new_section;
            Ok(idx)
        } else {
            self.memory_sections.push(new_section);
            Ok(self.memory_sections.len() - 1)
        }
    }

    fn free(&mut self, idx: usize) -> Result<(), VmExecutionError> {
        // Erase section and add its "address" (index) to freed section for reuse
        *self
            .memory_sections
            .get_mut(idx)
            .ok_or(VmExecutionError::NullPointerException)? =
            VmMemorySection::new_with_bytes(Vec::new());
        self.freed_sections.push(idx);
        Ok(())
    }

    fn section(&self, idx: usize) -> Result<&VmMemorySection, VmExecutionError> {
        let section = self
            .memory_sections
            .get(idx)
            .ok_or(VmExecutionError::NullPointerException)?;
        if section.is_empty() {
            return Err(VmExecutionError::NullPointerException);
        }
        Ok(section)
    }

    fn section_mut(&mut self, idx: usize) -> Result<&mut VmMemorySection, VmExecutionError> {
        let section = self
            .memory_sections
            .get_mut(idx)
            .ok_or(VmExecutionError::NullPointerException)?;
        if section.is_empty() {
            return Err(VmExecutionError::NullPointerException);
        }
        Ok(section)
    }
}

pub trait RegisterFileExt<T: RegisterValue, R: Into<usize>> {
    fn get_value(&self, idx: R) -> Result<T, VmExecutionError>;
    fn set_value(&mut self, idx: R, value: T) -> Result<(), VmExecutionError>;
}

pub const MAX_REGISTERS: usize = 128;

#[derive(Debug, Clone, Copy)]
pub struct RegisterFile {
    pub raw: [u64; MAX_REGISTERS],
    pub ptr: [u64; MAX_REGISTERS],
}

impl RegisterFile {
    pub fn new() -> Self {
        Self {
            raw: [0u64; MAX_REGISTERS],
            ptr: [0u64; MAX_REGISTERS],
        }
    }

    pub fn get_ptr<R>(&self, idx: R) -> Result<u64, VmExecutionError> where R: Into<usize> {
        let idx: usize = idx.into();
        assert!(self.ptr.len() > idx);
        Ok(self.ptr[idx])
    }

    pub fn set_ptr<R>(&mut self, idx: R, value: u64) -> Result<(), VmExecutionError> where R: Into<usize> {
        let idx: usize = idx.into();
        assert!(self.ptr.len() > idx);
        self.ptr[idx] = value;
        Ok(())
    }
}

macro_rules! impl_register_value_ext {
    ($t:ty) => {
        impl RegisterValue for $t {
            fn to_u64(&self) -> u64 {
                *self as u64
            }

            fn from_u64(val: u64) -> Self {
                val as $t
            }
        }
    };
}

impl_register_value_ext!(u8);
impl_register_value_ext!(u16);
impl_register_value_ext!(u32);
impl_register_value_ext!(u64);
impl_register_value_ext!(i8);
impl_register_value_ext!(i16);
impl_register_value_ext!(i32);
impl_register_value_ext!(i64);

impl<T: RegisterValue, R: Into<usize>> RegisterFileExt<T, R> for RegisterFile {
    fn get_value(&self, idx: R) -> Result<T, VmExecutionError> {
        let idx: usize = idx.into();
        assert!(self.raw.len() > idx);
        Ok(RegisterValue::from_u64(self.raw[idx]))
    }

    fn set_value(&mut self, idx: R, value: T) -> Result<(), VmExecutionError> {
        let idx: usize = idx.into();
        assert!(self.raw.len() > idx);
        self.raw[idx] = value.to_u64();
        Ok(())
    }
}

impl RegisterValue for f32 {
    fn to_u64(&self) -> u64 {
        self.to_bits() as u64
    }

    fn from_u64(val: u64) -> Self {
        f32::from_bits(val as u32)
    }
}

impl RegisterValue for f64 {
    fn to_u64(&self) -> u64 {
        self.to_bits()
    }

    fn from_u64(val: u64) -> Self {
        f64::from_bits(val)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CallFrame {
    pub return_address: u64,

    pub registers: RegisterFile,
}

impl CallFrame {
    pub fn new_from(address: u64, registers: RegisterFile) -> Self {
        Self {
            return_address: address,
            registers,
        }
    }
    pub fn new() -> Self {
        Self {
            return_address: 0,
            registers: RegisterFile::new(),
        }
    }
}

/// Function-table entry: per-function metadata indexed by function id.
#[derive(Debug, Clone, Copy)]
pub struct FunctionMeta {
    /// Bytecode offset of the function's first instruction. Resolved to an instruction index
    /// during preprocessing.
    pub entry: u64,
    /// Argument register count. The caller's R1.. up to this count are copied into the frame.
    pub nparams: u16,
    /// Local slot count. Not yet applied to frame sizing (frames are currently fixed-width).
    pub nlocals: u16,
}

/// Per-type runtime metadata, indexed by the descriptor id stored in each object header. The
/// runtime uses it to release an object's reference fields when it is freed (and later to run
/// finalizers, trace for cycle collection, and back reflection).
#[derive(Debug, Clone)]
pub struct Descriptor {
    /// Total instance size in bytes. For an array this is the header only; element storage is inline
    /// and counted at runtime from the length.
    pub size: u32,
    /// Byte offsets of fields that hold reference-counted objects, the release/trace map. For a
    /// struct only.
    pub ref_field_offsets: Vec<u32>,
    /// Optional finalizer function id, run on free. None until the `Delete` interface exists.
    pub finalizer: Option<u64>,
    /// `Some(elements_are_references)` marks an array: its inline elements (length at
    /// `ARRAY_LENGTH_OFFSET`, elements from `ARRAY_DATA_OFFSET`) are the trace map instead of
    /// `ref_field_offsets`. `None` for a struct.
    pub array_elem_ref: Option<bool>,
    /// Marks the universal map descriptor: on free the runtime releases each entry's key (always a
    /// string) and, when the map's own value-reference flag is set, its value, then frees the entries
    /// storage. Whether values are references is read from the map object, so one descriptor serves
    /// every map.
    pub is_map: bool,
}

/// Where program output (the print opcodes) goes. One pluggable sink covers every consumer:
/// `Stdout` writes through live for the CLI, `Buffer` accumulates bytes for tests and the simple
/// collect-then-return path, and `Forward` streams each chunk to a host callback (for example a
/// JS function under WASM, for incremental display). A callback is preferred over a channel here
/// because the WASM target is single-threaded, where a channel would only be drained at the end.
pub enum OutputSink {
    Stdout,
    Buffer(Vec<u8>),
    Forward(Box<dyn FnMut(&[u8])>),
}

impl std::fmt::Debug for OutputSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OutputSink::Stdout => write!(f, "OutputSink::Stdout"),
            OutputSink::Buffer(buf) => write!(f, "OutputSink::Buffer({} bytes)", buf.len()),
            OutputSink::Forward(_) => write!(f, "OutputSink::Forward(..)"),
        }
    }
}

impl OutputSink {
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        match self {
            OutputSink::Stdout => {
                use std::io::Write;
                std::io::stdout().write_all(bytes).ok();
            }
            OutputSink::Buffer(buf) => buf.extend_from_slice(bytes),
            OutputSink::Forward(sink) => sink(bytes),
        }
    }

    pub fn write_str(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
    }

    pub fn write_byte(&mut self, byte: u8) {
        self.write_bytes(&[byte]);
    }
}

/// Where program input comes from, the mirror of OutputSink. Keeping the source injectable lets the
/// CLI read real stdin, tests feed a canned buffer deterministically, and the WASM host supply input
/// synchronously through a callback. The read builtins sit behind this.
pub enum InputSource {
    Stdin,
    Buffer { data: Vec<u8>, pos: usize },
    Forward(Box<dyn FnMut() -> Option<Vec<u8>>>),
    Empty,
}

impl std::fmt::Debug for InputSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InputSource::Stdin => write!(f, "InputSource::Stdin"),
            InputSource::Buffer { data, pos } => {
                write!(f, "InputSource::Buffer({} bytes, pos {pos})", data.len())
            }
            InputSource::Forward(_) => write!(f, "InputSource::Forward(..)"),
            InputSource::Empty => write!(f, "InputSource::Empty"),
        }
    }
}

impl InputSource {
    /// Read the next line, the bytes up to and excluding the next newline, advancing past it. A
    /// trailing carriage return is stripped too. None means end of input with no bytes left.
    pub fn read_line(&mut self) -> Option<Vec<u8>> {
        match self {
            InputSource::Stdin => {
                use std::io::BufRead;
                let mut line = String::new();
                match std::io::stdin().lock().read_line(&mut line) {
                    Ok(0) | Err(_) => None,
                    Ok(_) => {
                        if line.ends_with('\n') {
                            line.pop();
                            if line.ends_with('\r') {
                                line.pop();
                            }
                        }
                        Some(line.into_bytes())
                    }
                }
            }
            InputSource::Buffer { data, pos } => {
                if *pos >= data.len() {
                    return None;
                }
                let start = *pos;
                match data[start..].iter().position(|&b| b == b'\n') {
                    Some(rel) => {
                        let nl = start + rel;
                        *pos = nl + 1;
                        let mut line = &data[start..nl];
                        if line.ends_with(b"\r") {
                            line = &line[..line.len() - 1];
                        }
                        Some(line.to_vec())
                    }
                    None => {
                        *pos = data.len();
                        Some(data[start..].to_vec())
                    }
                }
            }
            InputSource::Forward(f) => f(),
            InputSource::Empty => None,
        }
    }
}

/// Per-run profiling counters, populated only under the `vm-counters` feature. The counts are
/// deterministic (a program does the same work every run), so they measure the interpreter workload
/// shape without depending on wall-clock, and the increments compile out of the normal build. See
/// plans/PROFILING.md.
#[cfg(feature = "vm-counters")]
#[derive(Default, Debug, Clone, Copy)]
pub struct PerfCounters {
    pub instructions: u64,
    pub incref: u64,
    pub decref: u64,
}

pub struct VmInterpretedExecutor {
    pub frame_stack: Vec<CallFrame>,
    pub stack_top: usize,
    pub error_code: i64,
    pub prev_error_code: i64,
    /// The recoverable status set by the last fallible builtin (0 = ok). Persists across instructions
    /// (unlike `error_code`, reset each instruction) until the next fallible builtin sets it, so a
    /// prelude wrapper can read it with `__status()` after calling the builtin. See plans/BUILTINS.md.
    pub last_status: i64,
    /// The op handle materialized by the last I/O call that reported Pending, read by `__last_op`.
    /// The sibling of `last_status`: meaningful only immediately after a Pending status.
    pub last_op: i64,
    max_stack_depth: usize,
    program_counter: usize,
    heap: VmHeap,
    bytecode_pc_to_instr_index: Vec<usize>,
    constants: Vec<Vec<u8>>,
    functions: Vec<FunctionMeta>,
    /// Function entry points resolved from bytecode offsets to instruction indices. Held
    /// separately from `functions` so the offsets in `functions` survive repeated preprocessing.
    function_entries: Vec<usize>,
    descriptors: Vec<Descriptor>,
    output: OutputSink,
    input: InputSource,
    /// The filesystem capability behind the file builtins. Denied by default: an embedder opts in.
    filesystem: FileSystem,
    /// The network capability behind the socket builtins. Denied by default, and the wasm build
    /// has no other option, so the browser never has sockets.
    network: Network,
    /// Which coroutine context is running. Zero is main (the scheduler's home, never in the
    /// table), anything else is a Context handle.
    pub current_ctx: i64,
    /// Main's execution state while another context runs.
    main_stash: Option<SavedContext>,
    /// How deep finalizer re-entry currently is. A finalizer runs as a nested execution inside
    /// whatever context triggered the release, driven by a loop that watches this context's stack
    /// depth, so switching contexts mid-finalizer would compare depths across unrelated stacks
    /// and teleport the program counter. Switches are refused while this is nonzero.
    pub finalizer_depth: usize,
    /// Global cells: plain word storage for prelude-level singletons such as the scheduler's
    /// lists. A plain cell never owns what it names. A reference cell (stored through the
    /// retaining setter) owns one count of its referent for the rest of the program, and its
    /// occupancy is tracked in `global_ref_bits`, since zero is a legitimate heap section id and
    /// cannot double as an emptiness sentinel.
    globals: Vec<i64>,
    global_ref_bits: u64,
    /// The host-side handle table: what each I/O handle denotes and whether it is still valid.
    /// See `handles.rs` for why validity lives beneath everything a program can reach.
    handles: HandleTable,
    /// The decoded program, indexed by program counter. Held on the executor so a function can be
    /// run re-entrantly from inside an opcode handler (a `Delete` finalizer during `DecRef`), where
    /// the bytecode is otherwise out of reach.
    program: Vec<DecodedInstruction>,
    /// The native builtin table. The core installs a default set at construction, and a host may
    /// add or override handlers through `register_builtin`, so the VM core does not hardcode which
    /// builtins exist. See `plans/BUILTIN_REGISTRY.md`.
    builtins: BuiltinRegistry,
    /// Per-run profiling counters, only under the `vm-counters` feature so the increments compile
    /// out of the normal build.
    #[cfg(feature = "vm-counters")]
    perf: PerfCounters,
}

impl VmInterpretedExecutor {
    pub fn new(constants: Option<Vec<Vec<u8>>>) -> Self {
        Self {
            frame_stack: vec![CallFrame::new(); INITIAL_FRAMES_CAPACITY],
            stack_top: 0,
            error_code: 0,
            prev_error_code: 0,
            last_status: 0,
            last_op: 0,
            program_counter: 0,
            heap: VmHeap::new(),
            max_stack_depth: (u32::MAX / 2048) as usize,
            bytecode_pc_to_instr_index: Vec::new(),
            constants: constants.unwrap_or_default(),
            functions: Vec::new(),
            function_entries: Vec::new(),
            descriptors: Vec::new(),
            output: OutputSink::Stdout,
            input: InputSource::Empty,
            filesystem: FileSystem::Denied,
            network: Network::Denied,
            current_ctx: 0,
            main_stash: None,
            finalizer_depth: 0,
            globals: vec![0; GLOBAL_CELLS],
            global_ref_bits: 0,
            handles: HandleTable::default(),
            program: Vec::new(),
            builtins: BuiltinRegistry::with_defaults(),
            #[cfg(feature = "vm-counters")]
            perf: PerfCounters::default(),
        }
    }

    // The counter methods are no-ops without `vm-counters`, so call sites stay unconditional.
    #[cfg(feature = "vm-counters")]
    #[inline(always)]
    pub fn perf_instr(&mut self) {
        self.perf.instructions += 1;
    }
    #[cfg(not(feature = "vm-counters"))]
    #[inline(always)]
    pub fn perf_instr(&mut self) {}

    #[cfg(feature = "vm-counters")]
    #[inline(always)]
    pub fn perf_incref(&mut self) {
        self.perf.incref += 1;
    }
    #[cfg(not(feature = "vm-counters"))]
    #[inline(always)]
    pub fn perf_incref(&mut self) {}

    #[cfg(feature = "vm-counters")]
    #[inline(always)]
    pub fn perf_decref(&mut self) {
        self.perf.decref += 1;
    }
    #[cfg(not(feature = "vm-counters"))]
    #[inline(always)]
    pub fn perf_decref(&mut self) {}

    #[cfg(feature = "vm-counters")]
    pub fn perf_report(&self) -> String {
        format!(
            "vm-counters: instructions={} allocations={} incref={} decref={}",
            self.perf.instructions,
            self.heap.alloc_count(),
            self.perf.incref,
            self.perf.decref,
        )
    }

    /// The builtin handler at an index, if one is installed. Read out before dispatch so the call
    /// holds no borrow into the executor it mutates (handlers are `Copy` function pointers).
    #[inline(always)]
    pub(crate) fn builtin_handler(&self, index: u64) -> Option<BuiltinHandler> {
        self.builtins.get(index)
    }

    /// Install a native builtin at a function-id index, adding a new builtin or overriding a
    /// default. The pluggable-builtin seam: a host extends the VM without editing the core set.
    /// See `plans/BUILTIN_REGISTRY.md`.
    pub fn register_builtin(&mut self, index: u64, handler: BuiltinHandler) {
        self.builtins.register(index, handler);
    }

    /// Install the type descriptor table (descriptor id -> metadata).
    pub fn set_descriptors(&mut self, descriptors: Vec<Descriptor>) {
        self.descriptors = descriptors;
    }

    /// Descriptor for a type id, if registered.
    pub fn descriptor(&self, id: usize) -> Option<&Descriptor> {
        self.descriptors.get(id)
    }

    /// Choose where program output goes. Defaults to stdout.
    pub fn set_output(&mut self, output: OutputSink) {
        self.output = output;
    }

    /// Choose where program input comes from. Defaults to empty (immediate end of input).
    pub fn set_input(&mut self, input: InputSource) {
        self.input = input;
    }

    /// Read the next line of input through the configured source. Used by the read builtins.
    pub fn read_input_line(&mut self) -> Option<Vec<u8>> {
        self.input.read_line()
    }

    /// Choose which filesystem the file builtins reach. Defaults to `Denied`, so an embedder must
    /// opt in before a program touches any files.
    pub fn set_filesystem(&mut self, filesystem: FileSystem) {
        self.filesystem = filesystem;
    }

    /// The filesystem capability and the handle table together, split-borrowed so a builtin can
    /// open through the capability and insert into the table in one call.
    pub fn io_parts(&mut self) -> (&mut FileSystem, &mut HandleTable) {
        (&mut self.filesystem, &mut self.handles)
    }

    pub fn handles(&self) -> &HandleTable {
        &self.handles
    }

    /// Choose which network the socket builtins reach. Defaults to `Denied`.
    pub fn set_network(&mut self, network: Network) {
        self.network = network;
    }

    pub fn network(&self) -> &Network {
        &self.network
    }

    /// The network capability and the handle table together, split-borrowed for the socket
    /// builtins and the poller.
    pub fn net_parts(&mut self) -> (&mut Network, &mut HandleTable) {
        (&mut self.network, &mut self.handles)
    }

    pub fn global_cell(&self, slot: usize) -> Option<i64> {
        self.globals.get(slot).copied()
    }

    pub fn set_global_cell(&mut self, slot: usize, value: i64) -> bool {
        match self.globals.get_mut(slot) {
            Some(cell) => {
                *cell = value;
                true
            }
            None => false,
        }
    }

    /// Whether a reference was stored into this cell through the retaining setter.
    pub fn global_ref_occupied(&self, slot: usize) -> bool {
        slot < 64 && (self.global_ref_bits >> slot) & 1 == 1
    }

    pub fn mark_global_ref(&mut self, slot: usize) {
        if slot < 64 {
            self.global_ref_bits |= 1 << slot;
        }
    }

    /// Switch execution to another context: stash the running state (into the main slot for
    /// context zero, into the table otherwise), install the target's saved state, and record the
    /// new current. The program counter already points past the switch call when a builtin runs,
    /// so both sides resume exactly after their own switch. Fails recoverably on a stale target,
    /// a switch to the running context, or table corruption, with nothing disturbed.
    pub fn switch_context(&mut self, target: i64) -> Result<(), i64> {
        use super::handles::IO_STATUS_OTHER;

        if target == self.current_ctx {
            return Err(IO_STATUS_OTHER);
        }
        // A finalizer's nested drive loop watches this context's stack depth. Switching under it
        // would compare depths across unrelated stacks, so blocking I/O inside a `delete` fails
        // recoverably instead.
        if self.finalizer_depth > 0 {
            return Err(IO_STATUS_OTHER);
        }
        // Validate the outgoing slot before taking anything, so failure leaves state intact.
        if self.current_ctx != 0 {
            match self.handles.get_mut(self.current_ctx, HandleKind::Context) {
                Ok(Resource::Context(slot)) if slot.is_none() => {}
                _ => return Err(IO_STATUS_OTHER),
            }
        }
        let incoming = if target == 0 {
            self.main_stash.take().ok_or(IO_STATUS_OTHER)?
        } else {
            match self.handles.get_mut(target, HandleKind::Context) {
                Ok(Resource::Context(slot)) => slot.take().ok_or(IO_STATUS_OTHER)?,
                _ => return Err(IO_STATUS_OTHER),
            }
        };

        let outgoing = SavedContext {
            frame_stack: std::mem::take(&mut self.frame_stack),
            stack_top: self.stack_top,
            program_counter: self.program_counter,
        };
        if self.current_ctx == 0 {
            self.main_stash = Some(outgoing);
        } else if let Ok(Resource::Context(slot)) =
            self.handles.get_mut(self.current_ctx, HandleKind::Context)
        {
            *slot = Some(outgoing);
        }

        self.frame_stack = incoming.frame_stack;
        self.stack_top = incoming.stack_top;
        self.program_counter = incoming.program_counter;
        self.current_ctx = target;
        Ok(())
    }

    /// A context's root function returned: the task is done. Its handle dies (generation bump),
    /// its frames drop (the root's own return-path drops already released everything they held),
    /// and control returns to context zero, resuming main right after whichever switch last gave
    /// this task the thread.
    pub fn finish_current_context(&mut self) -> Result<(), VmExecutionError> {
        let finished = self.current_ctx;
        if finished == 0 {
            return Err(VmExecutionError::StackUnderflow);
        }
        let _ = self.handles.remove(finished, HandleKind::Context);
        let main = self
            .main_stash
            .take()
            .ok_or(VmExecutionError::StackUnderflow)?;
        self.frame_stack = main.frame_stack;
        self.stack_top = main.stack_top;
        self.program_counter = main.program_counter;
        self.current_ctx = 0;
        Ok(())
    }

    /// Run a function to completion from inside another instruction, used to invoke a `Delete`
    /// finalizer during `DecRef`. The object is placed in R1 (the `self` argument), a call frame is
    /// set up exactly as `CallFn` would, and the decoded program is run until that frame returns. The
    /// program counter is saved and restored, so the interrupted instruction stream resumes cleanly.
    pub fn invoke_finalizer(
        &mut self,
        func_id: u64,
        section_idx: usize,
    ) -> Result<(), VmExecutionError> {
        let saved_pc = self.program_counter;
        let saved_top = self.stack_top;

        // The finalizer is `delete(self)`: pass the object as the single argument in R1.
        self.frame_stack[self.stack_top].registers.raw[1] = section_idx as u64;
        crate::executor::interpreted::opcode_impl::function::callfn(self, (func_id,))?;

        // Drive the finalizer frame to its return, then restore the caller's program counter.
        // The depth guard makes context switches fail recoverably in here: this loop watches the
        // triggering context's stack depth, which is meaningless across a switch.
        self.finalizer_depth += 1;
        while self.stack_top > saved_top {
            let decoded = self.program[self.program_counter];
            self.program_counter += 1;
            if let Err(e) = decoded.exec(self) {
                self.finalizer_depth -= 1;
                return Err(e);
            }
        }
        self.finalizer_depth -= 1;
        self.program_counter = saved_pc;
        Ok(())
    }

    /// Take any buffered output, leaving an empty buffer. Returns empty for non-`Buffer` sinks.
    pub fn take_output(&mut self) -> Vec<u8> {
        match &mut self.output {
            OutputSink::Buffer(buf) => std::mem::take(buf),
            _ => Vec::new(),
        }
    }

    /// Write text to the configured output sink. Used by the print opcodes.
    pub fn write_output(&mut self, s: &str) {
        self.output.write_str(s);
    }

    /// Write a single byte to the configured output sink. Used by the print opcodes.
    pub fn write_output_byte(&mut self, byte: u8) {
        self.output.write_byte(byte);
    }

    pub fn get_constant(&self, id: usize) -> Option<&[u8]> {
        self.constants.get(id).map(|v| v.as_slice())
    }

    pub fn set_constants(&mut self, constants: Vec<Vec<u8>>) {
        self.constants = constants;
    }

    /// Install the function registry (FuncId -> metadata). Entry points are resolved on the
    /// next `preprocess_bytecode`.
    pub fn set_functions(&mut self, functions: Vec<FunctionMeta>) {
        self.functions = functions;
    }

    /// Metadata for a function id, if registered.
    pub fn function_meta(&self, id: usize) -> Option<FunctionMeta> {
        self.functions.get(id).copied()
    }

    /// Resolved entry instruction index for a function id (valid after preprocessing).
    pub fn function_entry(&self, id: usize) -> Option<usize> {
        self.function_entries.get(id).copied()
    }

    pub fn get_max_stack_depth(&self) -> usize {
        self.max_stack_depth
    }

    pub fn get_instr_idx_from_bc(&self, bc: usize) -> usize {
        self.bytecode_pc_to_instr_index[bc]
    }

    pub fn set_program_counter(&mut self, program_counter: usize) -> Result<(), VmExecutionError> {
        self.program_counter = program_counter;
        Ok(())
    }

    pub fn get_program_counter(&self) -> Result<usize, VmExecutionError> {
        Ok(self.program_counter)
    }

    pub fn registers(&self) -> &RegisterFile {
        &self.frame_stack[self.stack_top].registers
    }

    pub fn registers_mut(&mut self) -> &mut RegisterFile {
        &mut self.frame_stack[self.stack_top].registers
    }

    pub fn heap(&self) -> &VmHeap {
        &self.heap
    }

    /// Number of heap section slots, for tests checking that memory is reclaimed.
    pub fn heap_section_count(&self) -> usize {
        self.heap.section_count()
    }

    pub fn heap_mut(&mut self) -> &mut VmHeap {
        &mut self.heap
    }

    /// A/B benchmark variant of [`VmExecutorExt::execute_processeded_bytecode`] that
    /// dispatches through the precomputed boxed `Box<dyn Fn>` closures instead of the
    /// `DecodedInstruction::exec` match. Kept so the closure machinery has a live consumer
    /// and so the two dispatch strategies can be compared head-to-head in benches.
    /// Pair each instruction of the loaded program with its boxed handler. Only the boxed-dispatch
    /// benchmark needs this representation; normal execution runs `self.program` directly.
    pub fn build_boxed_program(
        &self,
    ) -> Vec<(
        DecodedInstruction,
        Box<dyn Fn(&mut VmInterpretedExecutor) -> Result<(), VmExecutionError>>,
    )> {
        self.program
            .iter()
            .map(|d| (*d, d.exec_instr_fn()))
            .collect()
    }

    pub fn execute_processeded_bytecode_boxed(
        &mut self,
        processed_bytecode: &[(
            DecodedInstruction,
            Box<dyn Fn(&mut VmInterpretedExecutor) -> Result<(), VmExecutionError>>,
        )],
    ) -> Result<i64, VmExecutionError> {
        self.program_counter = 0;

        loop {
            let (decoded, exec_instr_fn) = &processed_bytecode[self.program_counter];

            if let DecodedInstruction::Halt((exit_code,)) = decoded {
                return Ok(*exit_code);
            }
            self.prev_error_code = self.error_code;
            self.error_code = 0;
            self.program_counter += 1;
            exec_instr_fn(self)?;
        }
    }
}

impl VmExecutorExt for VmInterpretedExecutor {
    // TODO Add Label fake instruction, that binds an address to an id, used for jumppoints. Pre processing can eliminate indirection. Cleaner for hot loading code especially
    fn preprocess_bytecode(&mut self, bytecode: &[u8]) -> Result<(), VmExecutionError> {
        let mut processed_bytecode = Vec::with_capacity(bytecode.len());
        let mut bc_counter = 0;
        self.bytecode_pc_to_instr_index = vec![usize::MAX; bytecode.len()];
        loop {
            let jump_bc_counter = bc_counter;
            let forward_window: &[u8] = &bytecode[bc_counter..];

            if forward_window.is_empty() {
                break;
            } else if 2 > forward_window.len() {
                return Err(VmExecutionError::UnexpectedEOF);
            }

            let opcode_bytes: [u8; 2] = [forward_window[0], forward_window[1]];
            let opcode = u16::from_be_bytes(opcode_bytes);
            let opcode_enum =
                OpCode::try_from(opcode).map_err(|_| VmExecutionError::InvalidOpCode)?;
            bc_counter += size_of::<u16>();
            self.bytecode_pc_to_instr_index[jump_bc_counter] = processed_bytecode.len();
            let enum_opcode = OpCode::try_from(opcode).map_err(
                |_: num_enum::TryFromPrimitiveError<OpCode>| VmExecutionError::InvalidOpCode,
            )?;
            let look_ahead_bytes = opcode_enum.args_size();
            let look_ahead = &forward_window[2..2 + look_ahead_bytes];
            let decoded_instruction = DecodedInstruction::decode(enum_opcode, look_ahead);
            processed_bytecode.push(decoded_instruction);
            bc_counter += look_ahead_bytes;
        }

        // Resolve function-table entry offsets to instruction indices (rebuilt each pass).
        let function_entries: Vec<usize> = self
            .functions
            .iter()
            .map(|f| self.bytecode_pc_to_instr_index[f.entry as usize])
            .collect();
        self.function_entries = function_entries;

        // Preprocess jump address to the processed bytecode
        let processed_bytecode_second_pass = processed_bytecode
            .into_iter()
            .map(|instr| match instr {
                DecodedInstruction::Jump((target,)) => {
                    let resolved = self.get_instr_idx_from_bc(target as usize) as u64;
                    DecodedInstruction::Jump((resolved,))
                }
                DecodedInstruction::JumpIf((target, reg)) => {
                    let resolved = self.get_instr_idx_from_bc(target as usize) as u64;
                    DecodedInstruction::JumpIf((resolved, reg))
                }
                DecodedInstruction::JumpIfFalse((target, reg)) => {
                    let resolved = self.get_instr_idx_from_bc(target as usize) as u64;
                    DecodedInstruction::JumpIfFalse((resolved, reg))
                }
                DecodedInstruction::CallFunction((target,)) => {
                    let resolved = self.get_instr_idx_from_bc(target as usize) as u64;
                    DecodedInstruction::CallFunction((resolved,))
                }
                _ => instr,
            })
            .collect::<Vec<_>>();

        // The executor owns the linked program. The main dispatch loop and re-entrant finalizer
        // calls both read it from here, so it is never threaded through opcode handlers.
        self.program = processed_bytecode_second_pass;

        Ok(())
    }

    fn execute_processeded_bytecode(&mut self) -> Result<i64, VmExecutionError> {
        self.program_counter = 0;

        loop {
            // Dispatch via the autogenerated `DecodedInstruction::exec` match (direct call + jump
            // table). The instruction is copied out of `self.program` before the mutable call, which
            // is also what lets a handler re-enter the program (see `invoke_finalizer`).
            let decoded = self.program[self.program_counter];

            if let DecodedInstruction::Halt((exit_code,)) = decoded {
                #[cfg(feature = "vm-counters")]
                eprintln!("{}", self.perf_report());
                return Ok(exit_code);
            }
            self.prev_error_code = self.error_code;
            self.error_code = 0; // TODO: examine if any instruction will need it kept set between multiple instructions.
            self.program_counter += 1;
            self.perf_instr();
            decoded.exec(self)?;
        }
    }

    fn set_error(&mut self, error_code: i64) {
        self.error_code = error_code
    }
}

#[macro_export]
macro_rules! set_error_if {
    ($executor:expr, $cond:expr, $error:expr) => {
        $executor.error_code |= ($cond as i64) * ($error as i64);
    };
}

pub trait ExecutableInstruction {
    fn execute(&self, executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError>;
}

pub type ExecutableInstructionFn =
    Box<dyn Fn(&mut VmInterpretedExecutor) -> Result<(), VmExecutionError>>;
