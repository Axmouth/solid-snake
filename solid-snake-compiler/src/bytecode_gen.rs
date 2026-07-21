use solid_snake_vm::executor::interpreted::opcode_decoder::RegisterType;
use solid_snake_vm::{
    executor::interpreted::implimentation::{FunctionMeta, MAX_REGISTERS},
    opcodes::{BuiltinFn, DecodedInstruction, UnprocessedInstruction},
};

use paste::paste;

use crate::ast::{BinaryOp, IntermediateType, ProcessedType, UnaryOp};
use crate::error_reporting::CompileError;
use crate::intermediate_pass1::{
    Builtin, IrParam, TypedIRExpr, TypedIRInstruction, TypedIRStmt, TypedIrFunction,
};

use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BCType {
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
}

fn string_type() -> IntermediateType {
    let mut properties = BTreeMap::new();

    properties.insert("length".to_string(), IntermediateType::Int);

    let str_type = IntermediateType::Object { properties };

    str_type
}

impl BCType {
    pub fn from_ir_type(typ: ProcessedType) -> Self {
        match typ {
            ProcessedType::Boolean => Self::U8,
            ProcessedType::String => Self::U64,
            ProcessedType::Int => Self::I64,
            ProcessedType::UInt => Self::U64,
            ProcessedType::Float => Self::F64,
            ProcessedType::Byte => Self::U8,
            // An array or list value is a heap section index, carried in a u64 register.
            ProcessedType::Array { inner: _ } => Self::U64,
            ProcessedType::List { inner: _ } => Self::U64,
            // A map value is a heap section index, carried in a u64 register.
            ProcessedType::Map { .. } => Self::U64,
            // A string buffer is a heap section index, carried in a u64 register.
            ProcessedType::StrBuf => Self::U64,
            ProcessedType::Object { properties } => todo!(),
            ProcessedType::Tuple { inner } => todo!(),
            ProcessedType::Indirect { target } => todo!(),
            ProcessedType::Enum { variants } => todo!(),
            // A struct value is a heap section index, carried in a u64 register.
            ProcessedType::Custom { name: _ } => Self::U64,
        }
    }
}

macro_rules! match_ops_for_type {
    ($op:expr, $target:ident, $lhs:ident, $rhs:ident, $type:ident, [$($opname:ident),*]) => {
        match $op {
            $(
                BinaryOp::$opname => {
                    paste! {
                        Some(UnprocessedInstruction::[<$opname $type>]((
                            $target.into(),
                            $lhs.into(),
                            $rhs.into(),
                        )))
                    }
                }
            )*
            _ => {
                None
            }
        }
    };
}

macro_rules! impl_op_match {
    ($op:expr, $typ:expr, $target:ident, $lhs:ident, $rhs:ident => {
        $($type:ident : [$($opname:ident),*]),* $(,)?
    }) => {{
        match $typ {
            $(
                BCType::$type => {
                    match_ops_for_type!($op, $target, $lhs, $rhs, $type, [$($opname),*])
                }
            )*
            _ => {
                None
            }
        }
    }};
}

// R0 is the return value and R1..R7 carry call arguments, so a call supports up to seven
// arguments before the argument band would overlap allocator-owned registers. Widening this band
// costs variable registers one for one, which is cheap against the ~117 usable ones.
pub const RESERVED_REGS: u8 = 8;
pub const SCRATCH_REGS: u8 = 6; // r8–r13: for immediate loads, alloc, math, etc.
pub const SPILL_TABLE_REG: u8 = 14; // holds the pointer to the spill table
pub const FIRST_USABLE_REG: u8 = SPILL_TABLE_REG + 1;
// The top of the usable range is reserved as working registers: scratch-like slots that materialize
// a memory-resident variable transiently within a single statement (a load before a use, a store
// after a def). One statement touches at most a few variables at once, so a small pool suffices.
pub const WORKING_REGS: u8 = 8;

// An access inside a loop is weighted by this factor per loop-nesting level when choosing spill
// victims, since a memory-resident variable pays a load or store on every iteration. Depth is capped
// so deep nesting cannot overflow the weight.
const LOOP_ACCESS_WEIGHT: usize = 10;
const MAX_LOOP_DEPTH_FOR_WEIGHT: usize = 6;

#[derive(Debug)]
pub struct ScratchPool {
    pool: Vec<u8>,
}

impl ScratchPool {
    pub fn new(scratch_regs: &[u8]) -> Self {
        Self {
            pool: scratch_regs.to_vec(),
        }
    }

    pub fn take(&mut self) -> Option<u8> {
        self.pool.pop()
    }

    pub fn give_back(&mut self, reg: u8) {
        self.pool.push(reg);
    }

    pub fn take_n(&mut self, n: usize) -> Option<Vec<u8>> {
        if self.pool.len() >= n {
            Some((0..n).filter_map(|_| self.take()).collect())
        } else {
            None
        }
    }
}

pub struct RegisterAllocator {
    max_registers: usize,
    // Register-resident variables: allocated a real register on first use, reused after their last
    // drop. A variable's location never changes reactively, so it cannot diverge between paths.
    reg_to_var: [Option<usize>; MAX_REGISTERS],
    var_to_reg: HashMap<usize, u8>,
    // Memory-resident variables: a fixed spill-table slot chosen up front by `plan`, never changed.
    // Reached by a load before each use and a store after each def, always to the same slot, so all
    // control-flow paths agree on where the variable lives.
    slot_of: HashMap<usize, usize>,
    slot_count: usize,
    // The working register a memory-resident variable was loaded into during the statement being
    // lowered, so repeated uses (and a def that reads itself) share one load. Reset per statement.
    stmt_working: HashMap<usize, u8>,
    working_pool: Vec<u8>,
    free_regs: Vec<u8>,
    scratch_pool: ScratchPool,
}

/// How many register-resident variables fit: the usable range minus the working registers.
fn register_resident_capacity(max_registers: usize) -> usize {
    (max_registers - WORKING_REGS as usize) - FIRST_USABLE_REG as usize
}

impl RegisterAllocator {
    pub fn new(max_registers: usize) -> Self {
        assert!(max_registers <= MAX_REGISTERS);
        let working_start = max_registers as u8 - WORKING_REGS;
        let resident_range = FIRST_USABLE_REG..working_start;
        let working_range = working_start..(max_registers as u8);
        let scratch_range = RESERVED_REGS..(RESERVED_REGS + SCRATCH_REGS - 1);
        Self {
            max_registers,
            reg_to_var: [None; MAX_REGISTERS],
            var_to_reg: HashMap::new(),
            slot_of: HashMap::new(),
            slot_count: 0,
            stmt_working: HashMap::new(),
            working_pool: working_range.rev().collect(), // LIFO
            free_regs: resident_range.rev().collect(),    // LIFO
            scratch_pool: ScratchPool::new(&scratch_range.rev().collect::<Vec<u8>>()), // LIFO
        }
    }

    pub fn spill_table_register(&self) -> u8 {
        SPILL_TABLE_REG
    }

    /// Decide, up front, which of this function's variables are memory-resident. If there are more
    /// distinct variables than register-resident capacity, the lowest-weighted ones get fixed
    /// spill-table slots; the rest stay register-resident. An access is weighted by loop depth, so a
    /// variable used in a loop (which would otherwise pay a load or store every iteration) resists
    /// spilling. Because the choice is fixed for the whole function, no branch can change a
    /// variable's location.
    pub fn plan(&mut self, ir: &[TypedIRInstruction], params: &[IrParam<ProcessedType>]) {
        let capacity = register_resident_capacity(self.max_registers);

        let depths = loop_depths(ir);

        let mut counts: HashMap<usize, usize> = HashMap::new();
        let mut order: Vec<usize> = Vec::new();
        let mut note =
            |v: usize, weight: usize, counts: &mut HashMap<usize, usize>, order: &mut Vec<usize>| {
                if !counts.contains_key(&v) {
                    order.push(v);
                }
                *counts.entry(v).or_insert(0) += weight;
            };
        // Parameters are written by the prologue and often read throughout, so seed them so an
        // unused one still gets a location and a used one leans register-resident.
        for p in params {
            note(p.id, 1, &mut counts, &mut order);
        }
        for (i, instr) in ir.iter().enumerate() {
            let weight = LOOP_ACCESS_WEIGHT.saturating_pow(depths[i].min(MAX_LOOP_DEPTH_FOR_WEIGHT) as u32);
            for_each_stmt_var(&instr.kind, &mut |v| note(v, weight, &mut counts, &mut order));
        }

        if order.len() <= capacity {
            return; // Everything fits in registers; no spilling.
        }

        // Spill the lowest-weighted variables. Sort by weight ascending, tie-broken by first-seen
        // order for determinism.
        let mut ranked: Vec<usize> = order.clone();
        ranked.sort_by_key(|v| (counts.get(v).copied().unwrap_or(0), position_in(&order, *v)));
        let spill_n = order.len() - capacity;
        for &v in ranked.iter().take(spill_n) {
            let slot = self.slot_count;
            self.slot_count += 1;
            self.slot_of.insert(v, slot);
        }
    }

    /// Whether this function needs a spill table (any variable is memory-resident).
    pub fn needs_spill_table(&self) -> bool {
        self.slot_count > 0
    }

    pub fn spill_slot_count(&self) -> usize {
        self.slot_count
    }

    fn is_memory_resident(&self, var_id: usize) -> bool {
        self.slot_of.contains_key(&var_id)
    }

    /// Release a register-resident variable at end of life so its register can be reused. Memory
    /// residents keep their fixed slot, so nothing to do for them.
    pub fn free(&mut self, var_id: usize) {
        if let Some(reg) = self.var_to_reg.remove(&var_id) {
            self.reg_to_var[reg as usize] = None;
            self.free_regs.push(reg);
        }
    }

    /// After a memory-resident variable is written this statement, store its working register back
    /// to its slot so later statements (and other paths) read the new value. A no-op for a
    /// register-resident variable, which already holds its value in place.
    pub fn store_back_def(
        &mut self,
        var_id: usize,
        out: &mut Vec<UnprocessedInstruction>,
    ) -> Result<(), CompileError> {
        if let Some(&slot) = self.slot_of.get(&var_id) {
            let reg = self.stmt_working.get(&var_id).copied().ok_or_else(|| {
                CompileError::internal_compiler_error(
                    "memory-resident variable defined without a working register",
                )
            })?;
            out.extend(self.emit_slot_store(reg, slot)?);
        }
        Ok(())
    }

    /// Return a use's working register to the pool early, for statements (such as literals) that
    /// touch many memory-resident operands one at a time. A no-op for register-resident variables.
    pub fn release_working_for(&mut self, var_id: usize) {
        if let Some(reg) = self.stmt_working.remove(&var_id) {
            self.working_pool.push(reg);
        }
    }

    /// End the current statement: return every working register to the pool. Between statements a
    /// memory-resident variable lives only in its slot, which is the branch-safe resting state.
    pub fn end_statement(&mut self) {
        for (_, reg) in self.stmt_working.drain() {
            self.working_pool.push(reg);
        }
    }

    /// Store a register's value into a spill slot, taking and returning a scratch register for the
    /// slot-offset immediate.
    fn emit_slot_store(
        &mut self,
        reg: u8,
        slot: usize,
    ) -> Result<Vec<UnprocessedInstruction>, CompileError> {
        let off = self.scratch_pool.take().ok_or_else(|| {
            CompileError::internal_compiler_error(
                "no scratch register to store a variable to the spill table",
            )
        })?;
        let instrs = vec![
            UnprocessedInstruction::LoadImmediateU64((off.into(), (slot * 8) as u64)),
            // Operand order is (section, value, offset): the spill table is the section, the
            // variable's register the value.
            UnprocessedInstruction::StoreIndirectWithOffsetU64((
                SPILL_TABLE_REG.into(),
                reg.into(),
                off.into(),
            )),
        ];
        self.scratch_pool.give_back(off);
        Ok(instrs)
    }

    /// Load a spilled variable's value from its slot into a register.
    fn emit_slot_load(
        &mut self,
        reg: u8,
        slot: usize,
    ) -> Result<Vec<UnprocessedInstruction>, CompileError> {
        let off = self.scratch_pool.take().ok_or_else(|| {
            CompileError::internal_compiler_error("no scratch register to reload a spilled variable")
        })?;
        let instrs = vec![
            UnprocessedInstruction::LoadImmediateU64((off.into(), (slot * 8) as u64)),
            UnprocessedInstruction::LoadIndirectWithOffsetU64((
                reg.into(),
                SPILL_TABLE_REG.into(),
                off.into(),
            )),
        ];
        self.scratch_pool.give_back(off);
        Ok(instrs)
    }

    pub fn emit_spillage_table_init(
        &self,
        slot_count: usize,
        scratch_reg: u8,
    ) -> Vec<UnprocessedInstruction> {
        vec![
            UnprocessedInstruction::LoadImmediateU64((scratch_reg.into(), (slot_count * 8) as u64)),
            // Store into the dedicated SPILL_TABLE_REG
            UnprocessedInstruction::Allocate((
                self.spill_table_register().into(),
                scratch_reg.into(),
            )),
        ]
    }
}

/// Index of `v` in `order`, for a stable tie-break. Small `order` (bounded by variable count), so a
/// linear scan is fine.
fn position_in(order: &[usize], v: usize) -> usize {
    order.iter().position(|&x| x == v).unwrap_or(usize::MAX)
}

/// The instruction ranges of loops, as `(header index, back-jump index)` for each back-edge (a jump
/// to an earlier label). An index inside such a range can re-execute, so a variable read there may be
/// read again on a later iteration, which is what makes a linear last-use unsound as a move signal.
fn loop_ranges(ir: &[TypedIRInstruction]) -> Vec<(usize, usize)> {
    let mut label_index: HashMap<String, usize> = HashMap::new();
    for (i, instr) in ir.iter().enumerate() {
        if let TypedIRStmt::Label(name) = &instr.kind {
            label_index.insert(name.to_string(), i);
        }
    }

    let mut back_edges: Vec<(usize, usize)> = Vec::new();
    for (i, instr) in ir.iter().enumerate() {
        let target = match &instr.kind {
            TypedIRStmt::Jump { target } => Some(target),
            TypedIRStmt::JumpIf { target, .. } => Some(target),
            TypedIRStmt::JumpIfNot { target, .. } => Some(target),
            _ => None,
        };
        if let Some(t) = target {
            if let Some(&ti) = label_index.get(&t.to_string()) {
                if ti < i {
                    back_edges.push((ti, i));
                }
            }
        }
    }
    back_edges
}

/// The loop-nesting depth of each statement in the flat IR. A statement's depth is how many loop
/// ranges contain it, so nested loops read as deeper. Used to weight accesses when choosing spill
/// victims.
fn loop_depths(ir: &[TypedIRInstruction]) -> Vec<usize> {
    let back_edges = loop_ranges(ir);
    (0..ir.len())
        .map(|idx| {
            back_edges
                .iter()
                .filter(|(start, end)| idx >= *start && idx <= *end)
                .count()
        })
        .collect()
}

/// Visit every variable referenced by a statement (definitions and uses alike), for access
/// counting during planning.
fn for_each_stmt_var(stmt: &TypedIRStmt, f: &mut impl FnMut(usize)) {
    match stmt {
        TypedIRStmt::Assign { target, value } => {
            f(target.id());
            for v in value.read_vars() {
                f(v);
            }
        }
        TypedIRStmt::Drop { target, .. } => f(target.id()),
        TypedIRStmt::Jump { .. } | TypedIRStmt::Label(_) => {}
        TypedIRStmt::JumpIf { condition, .. } | TypedIRStmt::JumpIfNot { condition, .. } => {
            f(condition.id())
        }
        TypedIRStmt::Call { args, dest, .. } => {
            for a in args {
                f(a.id());
            }
            f(dest.id());
        }
        TypedIRStmt::CallBuiltin { args, dest, .. } => {
            for a in args {
                f(a.id());
            }
            if let Some(d) = dest {
                f(d.id());
            }
        }
        TypedIRStmt::StructNew { dest, args, .. } => {
            f(dest.id());
            for a in args {
                f(a.id());
            }
        }
        TypedIRStmt::ArrayNew { dest, elements, .. } => {
            f(dest.id());
            for e in elements {
                f(e.id());
            }
        }
        TypedIRStmt::FieldGet { dest, base, .. } => {
            f(dest.id());
            f(base.id());
        }
        TypedIRStmt::FieldSet { base, value, .. } => {
            f(base.id());
            f(value.id());
        }
        TypedIRStmt::Return { value } => {
            if let Some(v) = value {
                f(v.id());
            }
        }
    }
}

/// Read-only measurement of what the lowering emits and elides for one function body, produced by
/// the same classification codegen consults (`elidable_moves` and the parameter modes), so the
/// report cannot drift from the transform. Totals count retains that are actually emitted (Owned
/// call positions, aliasing copies, spawn arguments), movable counts the elided subset, and
/// `call_arg_borrowed` counts reference arguments at Borrowed positions, which need no retain at
/// all. The kept categories (a borrowed element load, a store into an aggregate) are genuinely
/// shared references. See plans/RC_ELISION.md.
#[derive(Default, Clone, Copy)]
pub struct RcElisionReport {
    pub alias_total: u64,
    pub alias_movable: u64,
    pub call_arg_total: u64,
    pub call_arg_movable: u64,
    pub call_arg_borrowed: u64,
    pub spawn_arg_total: u64,
    pub spawn_arg_movable: u64,
    pub indexed_load_kept: u64,
    pub aggregate_store_kept: u64,
}

impl RcElisionReport {
    pub fn add(&mut self, other: &RcElisionReport) {
        self.alias_total += other.alias_total;
        self.alias_movable += other.alias_movable;
        self.call_arg_total += other.call_arg_total;
        self.call_arg_movable += other.call_arg_movable;
        self.call_arg_borrowed += other.call_arg_borrowed;
        self.spawn_arg_total += other.spawn_arg_total;
        self.spawn_arg_movable += other.spawn_arg_movable;
        self.indexed_load_kept += other.indexed_load_kept;
        self.aggregate_store_kept += other.aggregate_store_kept;
    }

    pub fn movable(&self) -> u64 {
        self.alias_movable + self.call_arg_movable + self.spawn_arg_movable
    }

    pub fn line(&self) -> String {
        format!(
            "rc-elision (static, per function set): alias {}/{} moved, call-arg {}/{} moved plus {} borrowed (no retain), spawn-arg {}/{} moved, indexed-load {} kept, aggregate-store {} kept; elided moves total {} (each pairs with a drop)",
            self.alias_movable, self.alias_total,
            self.call_arg_movable, self.call_arg_total,
            self.call_arg_borrowed,
            self.spawn_arg_movable, self.spawn_arg_total,
            self.indexed_load_kept, self.aggregate_store_kept,
            self.movable(),
        )
    }
}

/// Last index at which each variable is read for a real use (excluding its `Drop`, which is a release
/// rather than a keeping use). The move signal: when a reference's last real use is a retain site, the
/// retain transfers the only live reference and can become a move.
fn last_real_use(ir: &[TypedIRInstruction]) -> HashMap<usize, usize> {
    let mut last: HashMap<usize, usize> = HashMap::new();
    for (i, instr) in ir.iter().enumerate() {
        if matches!(instr.kind, TypedIRStmt::Drop { .. }) {
            continue;
        }
        for_each_stmt_read(&instr.kind, &mut |v| {
            last.insert(v, i);
        });
    }
    last
}

/// Visit only the variables a statement reads (its uses), not the variable it defines. The read side
/// of an `Assign` comes from the value expression, so a self-referential `x = x + 1` still counts the
/// read of `x`.
fn for_each_stmt_read(stmt: &TypedIRStmt, f: &mut impl FnMut(usize)) {
    match stmt {
        TypedIRStmt::Assign { value, .. } => {
            for v in value.read_vars() {
                f(v);
            }
        }
        TypedIRStmt::Drop { target, .. } => f(target.id()),
        TypedIRStmt::JumpIf { condition, .. } | TypedIRStmt::JumpIfNot { condition, .. } => {
            f(condition.id())
        }
        TypedIRStmt::Jump { .. } | TypedIRStmt::Label(_) => {}
        TypedIRStmt::Call { args, .. } | TypedIRStmt::CallBuiltin { args, .. } => {
            for a in args {
                f(a.id());
            }
        }
        TypedIRStmt::StructNew { args, .. } => {
            for a in args {
                f(a.id());
            }
        }
        TypedIRStmt::ArrayNew { elements, .. } => {
            for e in elements {
                f(e.id());
            }
        }
        TypedIRStmt::FieldGet { base, .. } => f(base.id()),
        TypedIRStmt::FieldSet { base, value, .. } => {
            f(base.id());
            f(value.id());
        }
        TypedIRStmt::Return { value } => {
            if let Some(v) = value {
                f(v.id());
            }
        }
    }
}

/// Each variable whose reference is moved into a call, spawn, or aliasing copy that consumes it,
/// mapped to the instruction index of that move. The retain is elided only at that move site (a
/// variable used at several sites is still retained at the earlier ones), and the variable's own drop
/// is elided (it was consumed). Conservative and sound: the move must dominate the drop, approximated
/// by a single drop with no control flow between the move and it (a straight-line consumed value), and
/// it is loop-aware (a variable carried into a loop is live across the back-edge, never a move). When
/// it cannot prove a move it keeps the reference counting. Borrowed call positions are not move
/// candidates (the callee no longer consumes there, so a move would leak), and the current
/// function's own Borrowed parameters are excluded defensively (a function cannot give away a
/// reference it only borrows, and the escape fixpoint already forces anything it aliases, spawns,
/// or hands to an Owned position to be Owned itself). See plans/PROFILING.md and RC_ELISION.md.
fn elidable_moves(
    ir: &[TypedIRInstruction],
    modes: &HashMap<String, Vec<ParamMode>>,
    own_borrowed: &HashSet<usize>,
) -> HashMap<usize, usize> {
    let last = last_real_use(ir);
    let loops = loop_ranges(ir);
    let mut defs: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut drops: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, instr) in ir.iter().enumerate() {
        if let Some(v) = stmt_def_var(&instr.kind) {
            defs.entry(v).or_default().push(i);
        }
        if let TypedIRStmt::Drop { target, .. } = &instr.kind {
            drops.entry(target.id()).or_default().push(i);
        }
    }
    let is_movable = |v: usize, i: usize| -> bool {
        if last.get(&v) != Some(&i) {
            return false;
        }
        for &(start, end) in &loops {
            if start <= i && i <= end {
                let defined_in_loop = defs
                    .get(&v)
                    .is_some_and(|ds| ds.iter().any(|&d| start <= d && d <= i));
                if !defined_in_loop {
                    return false;
                }
            }
        }
        true
    };
    // A branch or jump between the move and the drop means the move may not dominate the drop (the
    // drop could be reached on a path that skips the move), so the value stays counted.
    let control_flow_between = |m: usize, d: usize| -> bool {
        ir.get(m + 1..=d).is_some_and(|slice| {
            slice.iter().any(|ins| {
                matches!(
                    ins.kind,
                    TypedIRStmt::Jump { .. }
                        | TypedIRStmt::JumpIf { .. }
                        | TypedIRStmt::JumpIfNot { .. }
                        | TypedIRStmt::Label(_)
                )
            })
        })
    };

    // Candidate (moved-from variable, is_rc, retain-site index), collected before deciding so the
    // decision reads the fully-built def/drop maps.
    let mut candidates: Vec<(usize, bool, usize)> = Vec::new();
    for (i, instr) in ir.iter().enumerate() {
        match &instr.kind {
            TypedIRStmt::Assign {
                value: TypedIRExpr::Var(src),
                ..
            } => candidates.push((src.id(), is_rc(src.typ()), i)),
            TypedIRStmt::Call { function_name, args, .. } => {
                for (j, a) in args.iter().enumerate() {
                    if param_mode(modes, function_name, j) == ParamMode::Owned {
                        candidates.push((a.id(), is_rc(a.typ()), i));
                    }
                }
            }
            TypedIRStmt::CallBuiltin {
                builtin: Builtin::CtxNew,
                args,
                ..
            } => {
                for (idx, a) in args.iter().enumerate() {
                    if idx > 0 {
                        candidates.push((a.id(), is_rc(a.typ()), i));
                    }
                }
            }
            _ => {}
        }
    }

    // How many times each variable is a retain candidate at a given instruction. A variable passed
    // more than once in one call (`f(a, a)`) hands the callee several references and is not a single
    // move, so it must stay counted.
    let mut occurrences: HashMap<(usize, usize), usize> = HashMap::new();
    for &(v, _, i) in &candidates {
        *occurrences.entry((v, i)).or_insert(0) += 1;
    }

    let mut elidable: HashMap<usize, usize> = HashMap::new();
    for (v, is_rc_v, i) in candidates {
        if !is_rc_v
            || own_borrowed.contains(&v)
            || occurrences.get(&(v, i)) != Some(&1)
            || !is_movable(v, i)
        {
            continue;
        }
        if let Some(ds) = drops.get(&v) {
            if ds.len() == 1 && ds[0] > i && !control_flow_between(i, ds[0]) {
                elidable.insert(v, i);
            }
        }
    }
    elidable
}

/// The ids of a function's Borrowed parameters under the given modes. Shared by the lowering, the
/// report, and the tests, so every consumer reads the same set.
pub fn borrowed_param_ids(
    f: &TypedIrFunction,
    modes: &HashMap<String, Vec<ParamMode>>,
) -> HashSet<usize> {
    f.params
        .iter()
        .zip(modes.get(&f.name).map(Vec::as_slice).unwrap_or(&[]))
        .filter(|(_, m)| **m == ParamMode::Borrowed)
        .map(|(p, _)| p.id)
        .collect()
}

/// Classify one function body for the report using exactly the decisions codegen makes: the elided
/// moves come from `elidable_moves` and the borrowed positions from the parameter modes, so the
/// report counts what the lowering emits and cannot drift from it.
pub fn analyze_rc_elision(
    ir: &[TypedIRInstruction],
    modes: &HashMap<String, Vec<ParamMode>>,
    own_borrowed: &HashSet<usize>,
) -> RcElisionReport {
    let elidable = elidable_moves(ir, modes, own_borrowed);
    let moved_here = |v: usize, i: usize| elidable.get(&v) == Some(&i);
    let mut r = RcElisionReport::default();
    for (i, instr) in ir.iter().enumerate() {
        match &instr.kind {
            // Aliasing `q = p` retains the copied reference unless the source is moved here.
            TypedIRStmt::Assign {
                target,
                value: TypedIRExpr::Var(src),
            } if is_rc(target.typ()) => {
                r.alias_total += 1;
                if moved_here(src.id(), i) {
                    r.alias_movable += 1;
                }
            }
            // A reference argument at an Owned position is retained (the callee drops it) unless it
            // is moved here. A Borrowed position needs no retain at all.
            TypedIRStmt::Call { function_name, args, .. } => {
                for (j, a) in args.iter().enumerate() {
                    if is_rc(a.typ()) {
                        if param_mode(modes, function_name, j) == ParamMode::Borrowed {
                            r.call_arg_borrowed += 1;
                        } else {
                            r.call_arg_total += 1;
                            if moved_here(a.id(), i) {
                                r.call_arg_movable += 1;
                            }
                        }
                    }
                }
            }
            TypedIRStmt::CallBuiltin { builtin, args, dest } => match builtin {
                // Spawn retains its reference arguments (argument zero is the function id).
                Builtin::CtxNew => {
                    for (idx, a) in args.iter().enumerate() {
                        if idx > 0 && is_rc(a.typ()) {
                            r.spawn_arg_total += 1;
                            if moved_here(a.id(), i) {
                                r.spawn_arg_movable += 1;
                            }
                        }
                    }
                }
                // A loaded element or map value is a borrowed reference into a live collection, so it
                // is a genuine new reference that stays counted.
                Builtin::ArrayGet | Builtin::ListGet | Builtin::MapGet => {
                    if let Some(d) = dest {
                        if is_rc(d.typ()) {
                            r.indexed_load_kept += 1;
                        }
                    }
                }
                _ => {}
            },
            // Storing a reference into an object field or array element makes the aggregate share it,
            // an escape that stays counted.
            TypedIRStmt::FieldSet { value, .. } if is_rc(value.typ()) => {
                r.aggregate_store_kept += 1;
            }
            TypedIRStmt::ArrayNew {
                elem_is_ref: true,
                elements,
                ..
            } => {
                r.aggregate_store_kept += elements.len() as u64;
            }
            _ => {}
        }
    }
    r
}

/// A function parameter's ownership mode under the borrow analysis (plans/RC_ELISION.md). Borrowed
/// means the callee only reads the parameter, so the caller passes it without a retain and keeps
/// its own drop, and the callee never drops it. Owned means the parameter escapes (stored,
/// returned, reassigned, spawned, aliased, or handed to an Owned position elsewhere) and keeps the
/// callee-owns convention. Non-reference parameters carry no count and report as Borrowed
/// trivially. One summary map drives both sides of the calling convention in `lower_program`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamMode {
    Borrowed,
    Owned,
}

/// A callee parameter's mode at a call position, defaulting to Owned for an unknown callee so
/// everything unknown keeps the retain-and-callee-drops convention.
fn param_mode(
    modes: &HashMap<String, Vec<ParamMode>>,
    function_name: &str,
    position: usize,
) -> ParamMode {
    modes
        .get(function_name)
        .and_then(|m| m.get(position))
        .copied()
        .unwrap_or(ParamMode::Owned)
}

/// The argument positions a builtin stores or keeps, making the value escape. Exhaustive over the
/// `Builtin` enum with no wildcard, so adding a builtin forces a decision here rather than silently
/// classifying it as read-only. `CtxNew` is handled at its call site since every argument past the
/// function id escapes into the task.
fn builtin_escaping_positions(builtin: &Builtin) -> &'static [usize] {
    match builtin {
        Builtin::Push => &[1],
        Builtin::Set => &[2],
        Builtin::MapSet => &[1, 2],
        Builtin::GlobalSet | Builtin::GlobalSetList => &[1],
        Builtin::CtxNew => &[],
        Builtin::Print
        | Builtin::ReadLine
        | Builtin::ReadInt
        | Builtin::Len
        | Builtin::ArrayGet
        | Builtin::ListGet
        | Builtin::Pop
        | Builtin::IntToStr
        | Builtin::FloatToStr
        | Builtin::BoolToStr
        | Builtin::MapNew
        | Builtin::MapGet
        | Builtin::MapHas
        | Builtin::MapLen
        | Builtin::WriteStr
        | Builtin::WriteByte
        | Builtin::ByteAt
        | Builtin::BufNew
        | Builtin::BufPush
        | Builtin::BufPushByte
        | Builtin::BufToStr
        | Builtin::BufLen
        | Builtin::ArrayClone
        | Builtin::StrConcat2
        | Builtin::Substring
        | Builtin::ParseInt
        | Builtin::Status
        | Builtin::FileOpen
        | Builtin::FileRead
        | Builtin::FileWrite
        | Builtin::FileClose
        | Builtin::FileExists
        | Builtin::Poll
        | Builtin::LastOp
        | Builtin::OpResultStr
        | Builtin::OpResultInt
        | Builtin::TcpListen
        | Builtin::TcpAccept
        | Builtin::TcpRecv
        | Builtin::TcpSend
        | Builtin::TcpClose
        | Builtin::CtxSwitch
        | Builtin::CtxLive
        | Builtin::GlobalGet
        | Builtin::GlobalGetList => &[],
    }
}

/// Classify every function's parameters as Borrowed or Owned (plans/RC_ELISION.md). Seeds each
/// parameter's escape from its own body (returned, stored into an aggregate or collection or global,
/// reassigned, aliased under the conservative first cut, spawned), records a dependency edge when a
/// parameter is passed on to another function's parameter position, marks spawn-target functions
/// all-Owned (the task outlives the spawner's frame, so no caller lifetime guarantee exists), and
/// propagates escapes over the static call graph to a fixpoint. Escape facts only grow and the graph
/// is finite, so it terminates, and recursion needs no special case. Unknown callees and unresolvable
/// spawn targets degrade conservatively to Owned.
pub fn analyze_param_modes(ir_functions: &[&TypedIrFunction]) -> HashMap<String, Vec<ParamMode>> {
    // Escape flags per function, indexed like its params. Only reference-typed params matter, the
    // rest stay false and report Borrowed trivially.
    let mut escapes: HashMap<String, Vec<bool>> = ir_functions
        .iter()
        .map(|f| (f.name.clone(), vec![false; f.params.len()]))
        .collect();
    // (dependent function, param index) escapes when (callee, callee param index) does.
    let mut deps: HashSet<((String, usize), (String, usize))> = HashSet::new();
    let by_raw_id: HashMap<u64, &TypedIrFunction> = ir_functions
        .iter()
        .map(|f| (f.id.raw() as u64, *f))
        .collect();

    for &f in ir_functions {
        let param_index: HashMap<usize, usize> = f
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| (p.id, i))
            .collect();
        let mut escape = |escapes: &mut HashMap<String, Vec<bool>>, var: usize| {
            if let Some(&i) = param_index.get(&var) {
                escapes.get_mut(&f.name).expect("seeded above")[i] = true;
            }
        };
        for (idx, instr) in f.body.iter().enumerate() {
            match &instr.kind {
                TypedIRStmt::Assign { target, value } => {
                    // Reassigning a param means its end-of-scope drop releases the new value, and
                    // aliasing a param is the conservative first cut for alias-tracked escape.
                    escape(&mut escapes, target.id());
                    if let TypedIRExpr::Var(src) = value {
                        escape(&mut escapes, src.id());
                    }
                }
                TypedIRStmt::Return { value: Some(v) } => escape(&mut escapes, v.id()),
                TypedIRStmt::FieldSet { value, .. } => escape(&mut escapes, value.id()),
                TypedIRStmt::StructNew { args, .. } => {
                    for a in args {
                        escape(&mut escapes, a.id());
                    }
                }
                TypedIRStmt::ArrayNew { elements, .. } => {
                    for e in elements {
                        escape(&mut escapes, e.id());
                    }
                }
                TypedIRStmt::Call { function_name, args, .. } => {
                    for (j, a) in args.iter().enumerate() {
                        if let Some(&i) = param_index.get(&a.id()) {
                            if escapes.contains_key(function_name) {
                                deps.insert(((f.name.clone(), i), (function_name.clone(), j)));
                            } else {
                                escapes.get_mut(&f.name).expect("seeded above")[i] = true;
                            }
                        }
                    }
                }
                TypedIRStmt::CallBuiltin { builtin, args, .. } => {
                    if *builtin == Builtin::CtxNew {
                        // Every argument past the function id escapes into the task, and the target
                        // function itself must keep owned params (the task runtime drops them and
                        // the spawner's frame may be gone before the task runs).
                        for a in args.iter().skip(1) {
                            escape(&mut escapes, a.id());
                        }
                        let target_fid = args.first().and_then(|a| {
                            f.body[..idx].iter().rev().find_map(|prev| match &prev.kind {
                                TypedIRStmt::Assign {
                                    target,
                                    value: TypedIRExpr::Int(k),
                                } if target.id() == a.id() => Some(*k as u64),
                                _ => None,
                            })
                        });
                        match target_fid.and_then(|fid| by_raw_id.get(&fid)) {
                            Some(task) => {
                                if let Some(flags) = escapes.get_mut(&task.name) {
                                    flags.iter_mut().for_each(|e| *e = true);
                                }
                            }
                            None => {
                                // Unresolvable spawn target: every function might be the task, so
                                // everything degrades to Owned rather than guessing.
                                for flags in escapes.values_mut() {
                                    flags.iter_mut().for_each(|e| *e = true);
                                }
                            }
                        }
                    } else {
                        for &pos in builtin_escaping_positions(builtin) {
                            if let Some(a) = args.get(pos) {
                                escape(&mut escapes, a.id());
                            }
                        }
                    }
                }
                TypedIRStmt::Drop { .. }
                | TypedIRStmt::Jump { .. }
                | TypedIRStmt::JumpIf { .. }
                | TypedIRStmt::JumpIfNot { .. }
                | TypedIRStmt::Label(_)
                | TypedIRStmt::FieldGet { .. }
                | TypedIRStmt::Return { value: None } => {}
            }
        }
    }

    // Propagate escapes through the call graph until stable.
    let mut changed = true;
    while changed {
        changed = false;
        for ((fname, i), (gname, j)) in &deps {
            let callee_escapes = escapes
                .get(gname)
                .and_then(|flags| flags.get(*j).copied())
                .unwrap_or(true);
            if callee_escapes {
                let flags = escapes.get_mut(fname).expect("seeded above");
                if !flags[*i] {
                    flags[*i] = true;
                    changed = true;
                }
            }
        }
    }

    ir_functions
        .iter()
        .map(|f| {
            let flags = &escapes[&f.name];
            let modes = f
                .params
                .iter()
                .zip(flags)
                .map(|(p, &esc)| {
                    if is_rc(&p.typ) && esc {
                        ParamMode::Owned
                    } else {
                        ParamMode::Borrowed
                    }
                })
                .collect();
            (f.name.clone(), modes)
        })
        .collect()
}

/// The variable a statement defines (writes a fresh value into a variable), if any. Used to emit a
/// store-back when that variable is memory-resident. Statements that only read (drops, jumps,
/// returns) or write into an object field rather than a variable define nothing.
fn stmt_def_var(stmt: &TypedIRStmt) -> Option<usize> {
    match stmt {
        TypedIRStmt::Assign { target, .. } => Some(target.id()),
        TypedIRStmt::Call { dest, .. } => Some(dest.id()),
        TypedIRStmt::CallBuiltin { dest, .. } => dest.as_ref().map(|d| d.id()),
        TypedIRStmt::StructNew { dest, .. } => Some(dest.id()),
        TypedIRStmt::ArrayNew { dest, .. } => Some(dest.id()),
        TypedIRStmt::FieldGet { dest, .. } => Some(dest.id()),
        _ => None,
    }
}

/// Give a variable a register to work in, returning it and any instructions that must run first.
///
/// A register-resident variable returns its fixed register (allocated on first use). A
/// memory-resident variable is materialized into a working register with a load from its slot,
/// cached so repeated references within one statement share the load; the caller emits a store-back
/// (via `store_back_def`) after writing it. Because a variable's residency is fixed for the whole
/// function, this never moves a variable between register and memory, so control-flow paths cannot
/// disagree on where it lives.
pub fn get_var_register(
    var_id: usize,
    reg_alloc: &mut RegisterAllocator,
) -> Result<(u8, Vec<UnprocessedInstruction>), CompileError> {
    if reg_alloc.is_memory_resident(var_id) {
        if let Some(&reg) = reg_alloc.stmt_working.get(&var_id) {
            return Ok((reg, vec![]));
        }
        let reg = reg_alloc.working_pool.pop().ok_or_else(|| {
            CompileError::internal_compiler_error(
                "statement needs more working registers than are available",
            )
        })?;
        let slot = reg_alloc.slot_of.get(&var_id).copied().ok_or_else(|| {
            CompileError::internal_compiler_error("memory-resident variable without a slot")
        })?;
        let load = reg_alloc.emit_slot_load(reg, slot)?;
        reg_alloc.stmt_working.insert(var_id, reg);
        return Ok((reg, load));
    }

    if let Some(&reg) = reg_alloc.var_to_reg.get(&var_id) {
        return Ok((reg, vec![]));
    }
    // Register-resident variables never exceed capacity (the planning pass caps them), so a free
    // register is always available.
    let reg = reg_alloc.free_regs.pop().ok_or_else(|| {
        CompileError::internal_compiler_error("no free register for a register-resident variable")
    })?;
    reg_alloc.reg_to_var[reg as usize] = Some(var_id);
    reg_alloc.var_to_reg.insert(var_id, reg);
    Ok((reg, vec![]))
}

fn lower_expr_to_bytecode_stage_one(
    expr: &TypedIRExpr,
    target_reg: u8,
    reg_alloc: &mut RegisterAllocator,
    constants: &mut Vec<Vec<u8>>,
) -> Result<Vec<UnprocessedInstruction>, CompileError> {
    let mut instructions = Vec::with_capacity(10);

    match expr {
        TypedIRExpr::Var(var) => {
            let (reg_from, instrs) = get_var_register(var.id(), reg_alloc)?;
            instructions.extend_from_slice(&instrs);
            instructions.push(UnprocessedInstruction::MoveU64((
                target_reg.into(),
                reg_from.into(),
            )));
        }
        TypedIRExpr::Bool(val) => {
            let byte = *val as u8;
            instructions.push(UnprocessedInstruction::LoadImmediateU8((
                target_reg.into(),
                byte,
            )));
        }
        TypedIRExpr::Int(val) => {
            instructions.push(UnprocessedInstruction::LoadImmediateI64((
                target_reg.into(),
                *val,
            )));
        }
        TypedIRExpr::UInt(val) => {
            instructions.push(UnprocessedInstruction::LoadImmediateU64((
                target_reg.into(),
                *val,
            )));
        }
        TypedIRExpr::Float(val) => {
            instructions.push(UnprocessedInstruction::LoadImmediateF64((
                target_reg.into(),
                *val,
            )));
        }
        // TODO StoreArrayImmediate?
        TypedIRExpr::String(val) => {
            // TODO: Allocate string constants once and reuse them.
            // The full string object image (header and content) is baked into the constant pool, and
            // the literal is materialized by allocating a section and copying that image whole. The
            // machine holds no string layout, it just copies an opaque blob (see
            // plans/INSTRUCTION_SET_DOCTRINE.md).
            let image = string_object_image(val.as_bytes());
            let total_size = image.len();
            constants.push(image);
            let const_id = (constants.len() - 1) as u64;
            let instrs = emit_string_literal(target_reg, const_id, total_size, reg_alloc)?;
            instructions.extend(instrs);
        }
        TypedIRExpr::Binary { op, left, right } => {
            let (reg_left, instrs) = get_var_register(left.id(), reg_alloc)?;
            instructions.extend(instrs);
            let (reg_right, instrs) = get_var_register(right.id(), reg_alloc)?;
            instructions.extend(instrs);

            // `and`/`or` are single untyped opcodes over the operands' truthiness, not a per-type
            // arithmetic op, so they are emitted directly rather than through the typed op match.
            if matches!(op, BinaryOp::LogicalAnd | BinaryOp::LogicalOr) {
                let instr = if *op == BinaryOp::LogicalAnd {
                    UnprocessedInstruction::LogicalAnd((
                        target_reg.into(),
                        reg_left.into(),
                        reg_right.into(),
                    ))
                } else {
                    UnprocessedInstruction::LogicalOr((
                        target_reg.into(),
                        reg_left.into(),
                        reg_right.into(),
                    ))
                };
                instructions.push(instr);
            } else if *left.typ() == ProcessedType::String && *right.typ() == ProcessedType::String {
                match op {
                    // `==`/`!=` compare by content through the StrEq builtin (heap identity would be
                    // wrong: a runtime-built string must equal an identical constant). Arguments go in
                    // R1/R2, the boolean result comes back in R0, and `!=` negates it.
                    BinaryOp::Equal | BinaryOp::NotEqual => {
                        instructions.push(UnprocessedInstruction::MoveU64((1u8.into(), reg_left.into())));
                        instructions.push(UnprocessedInstruction::MoveU64((2u8.into(), reg_right.into())));
                        instructions.push(UnprocessedInstruction::CallFn((BuiltinFn::StrEq.id(),)));
                        instructions.push(UnprocessedInstruction::MoveU64((target_reg.into(), 0u8.into())));
                        if *op == BinaryOp::NotEqual {
                            instructions.push(UnprocessedInstruction::LogicalNot((
                                target_reg.into(),
                                target_reg.into(),
                            )));
                        }
                    }
                    // `+` is desugared to a StrBuf build in the lowering (see
                    // `lower_string_concat_run`), so no string concatenation reaches codegen; any
                    // other string operator is unsupported.
                    other => {
                        return Err(CompileError::internal_compiler_error(format!(
                            "unsupported string operator {other}"
                        )));
                    }
                }
            } else {
                let maybe_instr = impl_op_match!(
                    *op,       // BCType
                    BCType::from_ir_type(left.typ().clone()),
                    target_reg,
                    reg_left,
                    reg_right => {
                        I64: [Add, Subtract, Multiply, Divide, Modulo, Equal, NotEqual, GreaterThan, LessThan, GreaterThanOrEqual, LessThanOrEqual, BitwiseAnd, BitwiseOr],
                        F64: [Add, Subtract, Multiply, Divide, Modulo, Equal, NotEqual, GreaterThan, LessThan, GreaterThanOrEqual, LessThanOrEqual],
                        U8: [Add, Subtract, Multiply, Divide, Modulo, Equal, NotEqual, GreaterThan, GreaterThanOrEqual],
                        // ...
                    }
                );

                if let Some(instr) = maybe_instr {
                    instructions.push(instr);
                } else {
                    return Err(CompileError::internal_compiler_error(format!(
                        "no opcode for operator {} on type {:?}",
                        op,
                        BCType::from_ir_type(left.typ().clone())
                    )));
                }
            }
        }
        TypedIRExpr::Unary { op, expr } => {
            let (src, instrs) = get_var_register(expr.id(), reg_alloc)?;
            instructions.extend(instrs);
            match op {
                UnaryOp::Not => {
                    instructions.push(UnprocessedInstruction::LogicalNot((
                        target_reg.into(),
                        src.into(),
                    )));
                }
                // No dedicated negate opcode, so compute 0 - x.
                UnaryOp::Neg => {
                    let zero = reg_alloc.scratch_pool.take().ok_or_else(|| {
                        CompileError::internal_compiler_error(
                            "no scratch register available for negation",
                        )
                    })?;
                    match expr.typ() {
                        ProcessedType::Int => {
                            instructions.push(UnprocessedInstruction::LoadImmediateI64((
                                zero.into(),
                                0,
                            )));
                            instructions.push(UnprocessedInstruction::SubtractI64((
                                target_reg.into(),
                                zero.into(),
                                src.into(),
                            )));
                        }
                        ProcessedType::Float => {
                            instructions.push(UnprocessedInstruction::LoadImmediateF64((
                                zero.into(),
                                0.0,
                            )));
                            instructions.push(UnprocessedInstruction::SubtractF64((
                                target_reg.into(),
                                zero.into(),
                                src.into(),
                            )));
                        }
                        other => {
                            reg_alloc.scratch_pool.give_back(zero);
                            return Err(CompileError::internal_compiler_error(format!(
                                "negation of {other:?} is not supported"
                            )));
                        }
                    }
                    reg_alloc.scratch_pool.give_back(zero);
                }
            }
        }
        // The converter rejects VagueValue, so strict IR reaching codegen never holds one.
        TypedIRExpr::VagueValue(name) => {
            return Err(CompileError::internal_compiler_error(format!(
                "unresolved value '{name}' reached codegen"
            )));
        }
    }

    Ok(instructions)
}

/// Whether a value of this type is a reference-counted heap object: nominal structs, strings, and
/// arrays/lists. All carry the shared object header and are managed by IncRef/DecRef, and a
/// container's descriptor traces its elements on free.
pub fn is_rc(typ: &ProcessedType) -> bool {
    matches!(
        typ,
        ProcessedType::Custom { .. }
            | ProcessedType::String
            | ProcessedType::Array { .. }
            | ProcessedType::List { .. }
            | ProcessedType::Map { .. }
            | ProcessedType::StrBuf
    )
}

/// The memory-management glue for a value of a given type, in the style of drop glue or a
/// value-witness table: the type itself decides what retaining or releasing it requires, so every
/// call site asks here rather than repeating the reference-vs-scalar decision. Scalars emit
/// nothing; compound types (nested references, strings, arrays) extend these as they gain heap
/// representation.
///
/// `emit_retain` is what to emit when a new reference to a value is created (a clone).
fn emit_retain(typ: &ProcessedType, reg: u8, out: &mut Vec<UnprocessedInstruction>) {
    if is_rc(typ) {
        out.push(UnprocessedInstruction::IncRef((reg.into(),)));
    }
}

/// What to emit when a reference to a value goes away (a cleanup).
fn emit_release(typ: &ProcessedType, reg: u8, out: &mut Vec<UnprocessedInstruction>) {
    if is_rc(typ) {
        out.push(UnprocessedInstruction::DecRef((reg.into(),)));
    }
}

/// Lower one flat IR body to stage-one bytecode, without a prologue or terminator. The caller
/// supplies the register allocator (one per frame), the shared constant pool, and the
/// name-to-id map used to resolve calls.
fn lower_body(
    ir: &[TypedIRInstruction],
    reg_alloc: &mut RegisterAllocator,
    constants: &mut Vec<Vec<u8>>,
    func_ids: &HashMap<String, u64>,
    has_spill_table: bool,
    modes: &HashMap<String, Vec<ParamMode>>,
    borrowed_params: &HashSet<usize>,
) -> Result<Vec<UnprocessedInstruction>, CompileError> {
    let mut instructions = Vec::with_capacity(ir.len());

    // Register allocation is a single linear pass, but the IR is branchy: a Drop appears on every
    // path that a variable can die on, so an early-return branch drops the same variable the
    // fall-through path still needs. Freeing the register at the first Drop would hand it to a
    // temporary on the sibling path and clobber a still-live value. Free a register only at a
    // variable's final Drop in linear order; earlier drops still emit DecRef (each path must
    // decrement the refcount) but keep the register reserved.
    let mut last_drop_index: HashMap<usize, usize> = HashMap::new();
    for (idx, ir_instr) in ir.iter().enumerate() {
        if let TypedIRStmt::Drop { target, .. } = &ir_instr.kind {
            last_drop_index.insert(target.id(), idx);
        }
    }

    // Variables whose reference is moved into a consumer, so their retain and drop are both elided.
    let elidable = elidable_moves(ir, modes, borrowed_params);

    for (idx, ir_instr) in ir.iter().enumerate() {
        match &ir_instr.kind {
            TypedIRStmt::Assign { target, value } => {
                let (reg, instrs) = get_var_register(target.id(), reg_alloc)?;
                instructions.extend_from_slice(&instrs);
                let instrs = lower_expr_to_bytecode_stage_one(value, reg, reg_alloc, constants)?;
                instructions.extend_from_slice(&instrs);
                // Aliasing (`q = p`) creates another reference to the same value, unless the source is
                // moved here (its last use), in which case `q` takes the reference and no retain is
                // needed.
                if let TypedIRExpr::Var(src) = value {
                    if elidable.get(&src.id()) != Some(&idx) {
                        emit_retain(target.typ(), reg, &mut instructions);
                    }
                }
            }
            TypedIRStmt::Drop { target, .. } => {
                // Releasing a reference at end of life, freeing the object at zero. A moved variable
                // was consumed at its last use, so its reference is already gone and its drop is elided
                // (the register is still freed below). A Borrowed parameter of this function is never
                // dropped by it: the caller kept ownership and its own drop.
                if is_rc(target.typ())
                    && !elidable.contains_key(&target.id())
                    && !borrowed_params.contains(&target.id())
                {
                    let (reg, instrs) = get_var_register(target.id(), reg_alloc)?;
                    instructions.extend_from_slice(&instrs);
                    emit_release(target.typ(), reg, &mut instructions);
                }
                // Only the last Drop of a variable releases its register (see note above).
                if last_drop_index.get(&target.id()) == Some(&idx) {
                    reg_alloc.free(target.id());
                }
            }
            TypedIRStmt::Jump { target } => {
                instructions.push(UnprocessedInstruction::Jump((target.to_string(),)));
            }
            TypedIRStmt::JumpIf { condition, target } => {
                let (reg, instrs) = get_var_register(condition.id(), reg_alloc)?;
                instructions.extend_from_slice(&instrs);
                instructions.push(UnprocessedInstruction::JumpIf((target.to_string(), reg.into())));
            }
            TypedIRStmt::JumpIfNot { condition, target } => {
                let (reg, instrs) = get_var_register(condition.id(), reg_alloc)?;
                instructions.extend_from_slice(&instrs);
                instructions
                    .push(UnprocessedInstruction::JumpIfFalse((target.to_string(), reg.into())));
            }
            TypedIRStmt::Label(label) => {
                instructions.push(UnprocessedInstruction::Label((label.to_string(),)));
            }
            TypedIRStmt::Call {
                function_name,
                args,
                dest,
            } => {
                let func_id = *func_ids.get(function_name).ok_or_else(|| {
                    CompileError::internal_compiler_error(format!(
                        "call to unresolved function '{function_name}'"
                    ))
                })?;
                // Arguments go into R1.. in order; CallFn copies exactly nparams of them into
                // the callee frame. With four reserved registers this supports up to three
                // arguments before they would overlap the scratch range.
                if args.len() > (RESERVED_REGS as usize - 1) {
                    return Err(CompileError::internal_compiler_error(format!(
                        "function '{function_name}' has {} arguments, only {} are supported for now",
                        args.len(),
                        RESERVED_REGS - 1
                    )));
                }
                for (i, arg) in args.iter().enumerate() {
                    let (reg, instrs) = get_var_register(arg.id(), reg_alloc)?;
                    instructions.extend_from_slice(&instrs);
                    let arg_reg = (i as u8) + 1;
                    instructions
                        .push(UnprocessedInstruction::MoveU64((arg_reg.into(), reg.into())));
                    // An Owned parameter keeps the callee-owns convention: the callee drops it, so
                    // the argument gets an extra reference here to balance that drop, unless it is
                    // moved into the call (its last use), where the caller hands over its reference
                    // and skips both this retain and the argument's drop. A Borrowed parameter is
                    // only read by the callee and never dropped there, so the caller passes it with
                    // no retain and keeps its own drop, which guarantees the value outlives the
                    // synchronous call.
                    if param_mode(modes, function_name, i) == ParamMode::Owned
                        && elidable.get(&arg.id()) != Some(&idx)
                    {
                        emit_retain(arg.typ(), reg, &mut instructions);
                    }
                }
                instructions.push(UnprocessedInstruction::CallFn((func_id,)));
                // The return value comes back in R0.
                let (dreg, instrs) = get_var_register(dest.id(), reg_alloc)?;
                instructions.extend_from_slice(&instrs);
                instructions.push(UnprocessedInstruction::MoveU64((dreg.into(), 0u8.into())));
            }
            TypedIRStmt::CallBuiltin { builtin, args, dest } => match builtin {
                Builtin::ReadLine
                | Builtin::ReadInt
                | Builtin::Len
                | Builtin::ArrayGet
                | Builtin::ListGet
                | Builtin::Push
                | Builtin::Pop
                | Builtin::Set
                | Builtin::IntToStr
                | Builtin::FloatToStr
                | Builtin::BoolToStr
                | Builtin::MapNew
                | Builtin::MapSet
                | Builtin::MapGet
                | Builtin::MapHas
                | Builtin::MapLen
                | Builtin::WriteStr
                | Builtin::WriteByte
                | Builtin::ByteAt
                | Builtin::Substring
                | Builtin::ParseInt
                | Builtin::Status
                | Builtin::FileOpen
                | Builtin::FileRead
                | Builtin::FileWrite
                | Builtin::FileClose
                | Builtin::FileExists
                | Builtin::Poll
                | Builtin::LastOp
                | Builtin::OpResultStr
                | Builtin::OpResultInt
                | Builtin::TcpListen
                | Builtin::TcpAccept
                | Builtin::TcpRecv
                | Builtin::TcpSend
                | Builtin::TcpClose
                | Builtin::CtxNew
                | Builtin::CtxSwitch
                | Builtin::CtxLive
                | Builtin::GlobalSet
                | Builtin::GlobalGet
                | Builtin::GlobalGetList
                | Builtin::GlobalSetList
                | Builtin::BufNew
                | Builtin::BufPush
                | Builtin::BufPushByte
                | Builtin::BufToStr
                | Builtin::BufLen
                | Builtin::ArrayClone
                | Builtin::StrConcat2 => {
                    // Builtins that take their arguments in R1.. and (optionally) return in R0.
                    for (i, arg) in args.iter().enumerate() {
                        let (reg, instrs) = get_var_register(arg.id(), reg_alloc)?;
                        instructions.extend_from_slice(&instrs);
                        instructions
                            .push(UnprocessedInstruction::MoveU64(((i as u8 + 1).into(), reg.into())));
                        // Builtins borrow their arguments, except spawn: the new task owns its
                        // reference arguments (its own return-path drops release them), so they
                        // get the same extra reference an ordinary call's arguments do. Argument
                        // zero is the function id, never a reference.
                        if *builtin == Builtin::CtxNew
                            && i > 0
                            && elidable.get(&arg.id()) != Some(&idx)
                        {
                            emit_retain(arg.typ(), reg, &mut instructions);
                        }
                    }
                    let func = match builtin {
                        Builtin::ReadLine => BuiltinFn::ReadLine,
                        Builtin::ReadInt => BuiltinFn::ReadInt,
                        Builtin::Len => BuiltinFn::ArrayLen,
                        Builtin::ArrayGet => BuiltinFn::ArrayGet,
                        Builtin::ListGet => BuiltinFn::ListGet,
                        Builtin::Push => BuiltinFn::ListPush,
                        Builtin::Pop => BuiltinFn::ListPop,
                        Builtin::Set => BuiltinFn::ListSet,
                        Builtin::IntToStr => BuiltinFn::IntToStr,
                        Builtin::FloatToStr => BuiltinFn::FloatToStr,
                        Builtin::BoolToStr => BuiltinFn::BoolToStr,
                        Builtin::MapNew => BuiltinFn::MapNew,
                        Builtin::MapSet => BuiltinFn::MapSet,
                        Builtin::MapGet => BuiltinFn::MapGet,
                        Builtin::MapHas => BuiltinFn::MapHas,
                        Builtin::MapLen => BuiltinFn::MapLen,
                        Builtin::WriteStr => BuiltinFn::WriteStr,
                        Builtin::WriteByte => BuiltinFn::WriteByte,
                        Builtin::ByteAt => BuiltinFn::StrByteAt,
                        Builtin::Substring => BuiltinFn::StrSubstring,
                        Builtin::ParseInt => BuiltinFn::ParseInt,
                        Builtin::Status => BuiltinFn::Status,
                        Builtin::FileOpen => BuiltinFn::FileOpen,
                        Builtin::FileRead => BuiltinFn::FileRead,
                        Builtin::FileWrite => BuiltinFn::FileWrite,
                        Builtin::FileClose => BuiltinFn::FileClose,
                        Builtin::FileExists => BuiltinFn::FileExists,
                        Builtin::Poll => BuiltinFn::Poll,
                        Builtin::LastOp => BuiltinFn::LastOp,
                        Builtin::OpResultStr => BuiltinFn::OpResultStr,
                        Builtin::OpResultInt => BuiltinFn::OpResultInt,
                        Builtin::TcpListen => BuiltinFn::TcpListen,
                        Builtin::TcpAccept => BuiltinFn::TcpAccept,
                        Builtin::TcpRecv => BuiltinFn::TcpRecv,
                        Builtin::TcpSend => BuiltinFn::TcpSend,
                        Builtin::TcpClose => BuiltinFn::TcpClose,
                        Builtin::CtxNew => BuiltinFn::CtxNew,
                        Builtin::CtxSwitch => BuiltinFn::CtxSwitch,
                        Builtin::CtxLive => BuiltinFn::CtxLive,
                        Builtin::GlobalSet => BuiltinFn::GlobalSet,
                        Builtin::GlobalGet => BuiltinFn::GlobalGet,
                        Builtin::GlobalGetList => BuiltinFn::GlobalGetList,
                        Builtin::GlobalSetList => BuiltinFn::GlobalSetList,
                        Builtin::BufNew => BuiltinFn::BufNew,
                        Builtin::BufPush => BuiltinFn::BufPush,
                        Builtin::BufPushByte => BuiltinFn::BufPushByte,
                        Builtin::BufToStr => BuiltinFn::BufToStr,
                        Builtin::BufLen => BuiltinFn::BufLen,
                        Builtin::ArrayClone => BuiltinFn::ArrayClone,
                        Builtin::StrConcat2 => BuiltinFn::StrConcat2,
                        Builtin::Print => unreachable!(),
                    };
                    instructions.push(UnprocessedInstruction::CallFn((func.id(),)));
                    if let Some(dest) = dest {
                        let (dreg, instrs) = get_var_register(dest.id(), reg_alloc)?;
                        instructions.extend_from_slice(&instrs);
                        instructions.push(UnprocessedInstruction::MoveU64((dreg.into(), 0u8.into())));
                        // An indexed element or a map value is a borrowed reference, so retain it.
                        // (read_line and the conversions return a fresh string already owning its one
                        // reference, so they are not retained.)
                        if matches!(builtin, Builtin::ArrayGet | Builtin::ListGet | Builtin::MapGet) {
                            emit_retain(dest.typ(), dreg, &mut instructions);
                        }
                    }
                }
                // `print` is desugared to `write_str`/`write_byte` over `str` during lowering, so it
                // never reaches codegen as a builtin call.
                Builtin::Print => unreachable!("print is desugared during lowering"),
            },
            TypedIRStmt::StructNew {
                dest,
                descriptor,
                size,
                offsets,
                args,
            } => {
                let (dreg, instrs) = get_var_register(dest.id(), reg_alloc)?;
                instructions.extend_from_slice(&instrs);

                let scratch = reg_alloc.scratch_pool.take_n(2).ok_or_else(|| {
                    CompileError::internal_compiler_error(
                        "not enough scratch registers for struct allocation",
                    )
                })?;
                let [val_scratch, off_scratch] = match scratch.as_slice() {
                    [a, b] => [*a, *b],
                    _ => {
                        return Err(CompileError::internal_compiler_error(
                            "scratch pool returned the wrong number of registers",
                        ));
                    }
                };

                // Allocate `size` bytes for the object.
                instructions.push(UnprocessedInstruction::LoadImmediateU64((
                    val_scratch.into(),
                    *size as u64,
                )));
                instructions.push(UnprocessedInstruction::Allocate((
                    dreg.into(),
                    val_scratch.into(),
                )));

                // Write the descriptor id into the header at offset 0.
                instructions.push(UnprocessedInstruction::LoadImmediateU64((
                    val_scratch.into(),
                    *descriptor as u64,
                )));
                instructions.push(UnprocessedInstruction::LoadImmediateU64((off_scratch.into(), 0)));
                instructions.push(UnprocessedInstruction::StoreIndirectWithOffsetU64((
                    dreg.into(),
                    val_scratch.into(),
                    off_scratch.into(),
                )));

                // Initialize the reference count to 1 (the reference held by `dest`).
                instructions.push(UnprocessedInstruction::LoadImmediateU64((val_scratch.into(), 1)));
                instructions.push(UnprocessedInstruction::LoadImmediateU64((
                    off_scratch.into(),
                    crate::intermediate_pass1::REFCOUNT_OFFSET as u64,
                )));
                instructions.push(UnprocessedInstruction::StoreIndirectWithOffsetU64((
                    dreg.into(),
                    val_scratch.into(),
                    off_scratch.into(),
                )));

                // Store each field at its offset. A reference stored into a field is now held by
                // the object, so retain it (balanced by the recursive release when the object is
                // freed).
                for (arg, off) in args.iter().zip(offsets.iter()) {
                    let (areg, instrs) = get_var_register(arg.id(), reg_alloc)?;
                    instructions.extend_from_slice(&instrs);
                    instructions.push(UnprocessedInstruction::LoadImmediateU64((
                        off_scratch.into(),
                        *off as u64,
                    )));
                    instructions.push(UnprocessedInstruction::StoreIndirectWithOffsetU64((
                        dreg.into(),
                        areg.into(),
                        off_scratch.into(),
                    )));
                    emit_retain(arg.typ(), areg, &mut instructions);
                    // The field is stored; free its working register so many memory-resident fields
                    // do not exhaust the pool (a no-op for a register-resident field).
                    reg_alloc.release_working_for(arg.id());
                }

                reg_alloc.scratch_pool.give_back(val_scratch);
                reg_alloc.scratch_pool.give_back(off_scratch);
            }
            TypedIRStmt::ArrayNew {
                dest,
                descriptor,
                elem_is_ref,
                elements,
            } => {
                use solid_snake_vm::executor::interpreted::opcode_impl::memory::{
                    ARRAY_DATA_OFFSET, ARRAY_LENGTH_OFFSET, DESCRIPTOR_OFFSET, REFCOUNT_OFFSET,
                };
                let (dreg, instrs) = get_var_register(dest.id(), reg_alloc)?;
                instructions.extend_from_slice(&instrs);

                let scratch = reg_alloc.scratch_pool.take_n(2).ok_or_else(|| {
                    CompileError::internal_compiler_error(
                        "not enough scratch registers for array allocation",
                    )
                })?;
                let [val, off] = match scratch.as_slice() {
                    [a, b] => [*a, *b],
                    _ => {
                        return Err(CompileError::internal_compiler_error(
                            "scratch pool returned the wrong number of registers",
                        ));
                    }
                };

                let alloc_size = (ARRAY_DATA_OFFSET + elements.len() * size_of::<u64>()) as u64;
                instructions.push(UnprocessedInstruction::LoadImmediateU64((val.into(), alloc_size)));
                instructions.push(UnprocessedInstruction::Allocate((dreg.into(), val.into())));

                // Header: descriptor id, refcount 1, element count.
                let mut store_header = |value: u64, offset: usize, out: &mut Vec<UnprocessedInstruction>| {
                    out.push(UnprocessedInstruction::LoadImmediateU64((val.into(), value)));
                    out.push(UnprocessedInstruction::LoadImmediateU64((off.into(), offset as u64)));
                    out.push(UnprocessedInstruction::StoreIndirectWithOffsetU64((
                        dreg.into(),
                        val.into(),
                        off.into(),
                    )));
                };
                store_header(*descriptor as u64, DESCRIPTOR_OFFSET, &mut instructions);
                store_header(1, REFCOUNT_OFFSET, &mut instructions);
                store_header(elements.len() as u64, ARRAY_LENGTH_OFFSET, &mut instructions);

                // Store each element, retaining reference elements (balanced by recursive release).
                for (i, elem) in elements.iter().enumerate() {
                    let (ereg, instrs) = get_var_register(elem.id(), reg_alloc)?;
                    instructions.extend_from_slice(&instrs);
                    let elem_off = (ARRAY_DATA_OFFSET + i * size_of::<u64>()) as u64;
                    instructions.push(UnprocessedInstruction::LoadImmediateU64((off.into(), elem_off)));
                    instructions.push(UnprocessedInstruction::StoreIndirectWithOffsetU64((
                        dreg.into(),
                        ereg.into(),
                        off.into(),
                    )));
                    if *elem_is_ref {
                        instructions.push(UnprocessedInstruction::IncRef((ereg.into(),)));
                    }
                    // The element is stored; free its working register so many memory-resident
                    // elements do not exhaust the pool (a no-op for a register-resident element).
                    reg_alloc.release_working_for(elem.id());
                }

                reg_alloc.scratch_pool.give_back(val);
                reg_alloc.scratch_pool.give_back(off);
            }
            TypedIRStmt::FieldGet { dest, base, offset } => {
                let (dreg, di) = get_var_register(dest.id(), reg_alloc)?;
                instructions.extend_from_slice(&di);
                let (breg, bi) = get_var_register(base.id(), reg_alloc)?;
                instructions.extend_from_slice(&bi);
                let off_scratch = reg_alloc.scratch_pool.take().ok_or_else(|| {
                    CompileError::internal_compiler_error("no scratch register for field load")
                })?;
                instructions.push(UnprocessedInstruction::LoadImmediateU64((
                    off_scratch.into(),
                    *offset as u64,
                )));
                instructions.push(UnprocessedInstruction::LoadIndirectWithOffsetU64((
                    dreg.into(),
                    breg.into(),
                    off_scratch.into(),
                )));
                reg_alloc.scratch_pool.give_back(off_scratch);
                // Reading a field out into `dest` creates a new reference to it.
                emit_retain(dest.typ(), dreg, &mut instructions);
            }
            TypedIRStmt::FieldSet {
                base,
                offset,
                value,
            } => {
                let (breg, bi) = get_var_register(base.id(), reg_alloc)?;
                instructions.extend_from_slice(&bi);
                let (vreg, vi) = get_var_register(value.id(), reg_alloc)?;
                instructions.extend_from_slice(&vi);
                let off_scratch = reg_alloc.scratch_pool.take().ok_or_else(|| {
                    CompileError::internal_compiler_error("no scratch register for field store")
                })?;
                instructions.push(UnprocessedInstruction::LoadImmediateU64((
                    off_scratch.into(),
                    *offset as u64,
                )));
                // Releasing a reference field's previous value before overwriting it. Construction
                // always initializes every field, so the slot already holds a valid value here.
                if is_rc(value.typ()) {
                    let old_scratch = reg_alloc.scratch_pool.take().ok_or_else(|| {
                        CompileError::internal_compiler_error(
                            "no scratch register to release old field value",
                        )
                    })?;
                    instructions.push(UnprocessedInstruction::LoadIndirectWithOffsetU64((
                        old_scratch.into(),
                        breg.into(),
                        off_scratch.into(),
                    )));
                    emit_release(value.typ(), old_scratch, &mut instructions);
                    reg_alloc.scratch_pool.give_back(old_scratch);
                }
                instructions.push(UnprocessedInstruction::StoreIndirectWithOffsetU64((
                    breg.into(),
                    vreg.into(),
                    off_scratch.into(),
                )));
                reg_alloc.scratch_pool.give_back(off_scratch);
                // Storing into a field makes the field hold a reference to the value.
                emit_retain(value.typ(), vreg, &mut instructions);
            }
            TypedIRStmt::Return { value } => {
                if let Some(var) = value {
                    let (reg, instrs) = get_var_register(var.id(), reg_alloc)?;
                    instructions.extend_from_slice(&instrs);
                    instructions.push(UnprocessedInstruction::MoveU64((0u8.into(), reg.into())));
                }
                // The return value is already in R0, so freeing the spill table (a separate
                // register) here reclaims it on every return path, not just the fall-through.
                if has_spill_table {
                    instructions.push(UnprocessedInstruction::Deallocate((SPILL_TABLE_REG.into(),)));
                }
                instructions.push(UnprocessedInstruction::Return(()));
            }
        }
        // A memory-resident variable written this statement must be stored back to its slot before
        // the next one, so later statements and other paths read the new value. Then return the
        // working registers, leaving every memory-resident variable in its slot: the branch-safe
        // resting state each statement starts from.
        if let Some(def) = stmt_def_var(&ir_instr.kind) {
            reg_alloc.store_back_def(def, &mut instructions)?;
        }
        reg_alloc.end_statement();
    }

    Ok(instructions)
}

/// Lower a whole program (main plus user functions) into one bytecode stream and the function
/// table the VM needs. Main is emitted first at offset 0 and ends in `Halt`; each user function
/// follows behind its entry label, moves its incoming arguments out of R1.. into local
/// registers, runs its body, and ends in `Return`. The function table is indexed by `FuncId`.
pub fn lower_program(
    main: &TypedIrFunction,
    functions: &[TypedIrFunction],
) -> Result<(Vec<DecodedInstruction>, Vec<Vec<u8>>, Vec<FunctionMeta>), CompileError> {
    let mut program: Vec<UnprocessedInstruction> = Vec::new();
    let mut constants: Vec<Vec<u8>> = Vec::new();

    let mut func_ids: HashMap<String, u64> = HashMap::new();
    for f in functions {
        func_ids.insert(f.name.clone(), f.id.raw() as u64);
    }

    // The borrow analysis over the whole program: one summary map drives the caller side (skip the
    // retain into a Borrowed position) and the callee side (skip the drop of a Borrowed parameter),
    // so the two-sided contract is agreed by construction. See plans/RC_ELISION.md.
    let mut all_funcs: Vec<&TypedIrFunction> = Vec::with_capacity(functions.len() + 1);
    all_funcs.push(main);
    all_funcs.extend(functions.iter());
    let modes = analyze_param_modes(&all_funcs);

    // Main, at byte offset 0. Main runs once and ends in Halt, so its spill table (if any) is
    // reclaimed at VM teardown rather than per call, and needs no explicit free.
    {
        let mut reg_alloc = RegisterAllocator::new(MAX_REGISTERS);
        reg_alloc.plan(&main.body, &[]);
        program.extend(maybe_spillage_table_init(&mut reg_alloc)?);
        let borrowed_params = borrowed_param_ids(main, &modes);
        program.extend(lower_body(
            &main.body,
            &mut reg_alloc,
            &mut constants,
            &func_ids,
            false,
            &modes,
            &borrowed_params,
        )?);
        program.push(UnprocessedInstruction::Halt((0,)));
    }

    // Each user function behind its entry label.
    for f in functions {
        program.push(UnprocessedInstruction::Label((function_entry_label(f.id.raw()),)));

        let mut reg_alloc = RegisterAllocator::new(MAX_REGISTERS);
        reg_alloc.plan(&f.body, &f.params);
        let has_spill_table = reg_alloc.needs_spill_table();
        program.extend(maybe_spillage_table_init(&mut reg_alloc)?);

        // Move incoming arguments from R1.. into the parameters' locations. A memory-resident
        // parameter is stored into its slot; each move is its own statement so the working register
        // it borrows is returned before the next.
        for (i, p) in f.params.iter().enumerate() {
            let (reg, instrs) = get_var_register(p.id, &mut reg_alloc)?;
            program.extend(instrs);
            let arg_reg = (i as u8) + 1;
            program.push(UnprocessedInstruction::MoveU64((reg.into(), arg_reg.into())));
            reg_alloc.store_back_def(p.id, &mut program)?;
            reg_alloc.end_statement();
        }

        let borrowed_params = borrowed_param_ids(f, &modes);
        program.extend(lower_body(
            &f.body,
            &mut reg_alloc,
            &mut constants,
            &func_ids,
            has_spill_table,
            &modes,
            &borrowed_params,
        )?);
        // Fallthrough terminator for functions whose control reaches the end without a return,
        // freeing the spill table on that path too.
        if has_spill_table {
            program.push(UnprocessedInstruction::Deallocate((SPILL_TABLE_REG.into(),)));
        }
        program.push(UnprocessedInstruction::Return(()));
    }

    let (decoded, labels) = UnprocessedInstruction::process_instructions_with_labels(&program);

    let max_id = functions.iter().map(|f| f.id.raw()).max().unwrap_or(0);
    let mut metas = vec![
        FunctionMeta {
            entry: 0,
            nparams: 0,
            nlocals: 0,
        };
        max_id + 1
    ];
    // Slot 0 is main, present for index alignment though it is never called via CallFn.
    metas[0].nlocals = main.var_count as u16;
    for f in functions {
        let entry = *labels
            .get(&function_entry_label(f.id.raw()))
            .ok_or_else(|| {
                CompileError::internal_compiler_error("function entry label was not resolved")
            })?;
        metas[f.id.raw()] = FunctionMeta {
            entry,
            nparams: f.params.len() as u16,
            nlocals: f.var_count as u16,
        };
    }

    Ok((decoded, constants, metas))
}

fn function_entry_label(func_id: usize) -> String {
    format!("__fn_{func_id}")
}

/// Emit the spill-table allocation only when the planning pass placed a variable in memory. Sizing
/// it to the number of memory-resident variables (one 8-byte slot each) keeps small functions from
/// allocating a table at all. Must be called after `plan`.
fn maybe_spillage_table_init(
    reg_alloc: &mut RegisterAllocator,
) -> Result<Vec<UnprocessedInstruction>, CompileError> {
    if !reg_alloc.needs_spill_table() {
        return Ok(Vec::new());
    }
    let slot_count = reg_alloc.spill_slot_count();
    let scratch = reg_alloc.scratch_pool.take().ok_or_else(|| {
        CompileError::internal_compiler_error("no scratch register available for spill-table init")
    })?;
    let instrs = reg_alloc.emit_spillage_table_init(slot_count, scratch);
    reg_alloc.scratch_pool.give_back(scratch);
    Ok(instrs)
}

/// Build a string object's full image for the constant pool: the shared object header (descriptor, a
/// reference count of 1, the byte length) at the object offsets, followed by the bytes. A literal is
/// materialized by allocating a section and copying this whole image, so the machine writes no header
/// fields and holds no string layout.
pub fn string_object_image(bytes: &[u8]) -> Vec<u8> {
    use solid_snake_vm::executor::interpreted::opcode_impl::memory::{
        DESCRIPTOR_OFFSET, REFCOUNT_OFFSET, STRING_BYTES_OFFSET, STRING_DESCRIPTOR_ID,
        STRING_LENGTH_OFFSET,
    };
    let mut image = vec![0u8; STRING_BYTES_OFFSET + bytes.len()];
    image[DESCRIPTOR_OFFSET..DESCRIPTOR_OFFSET + 8]
        .copy_from_slice(&STRING_DESCRIPTOR_ID.to_be_bytes());
    image[REFCOUNT_OFFSET..REFCOUNT_OFFSET + 8].copy_from_slice(&1u64.to_be_bytes());
    image[STRING_LENGTH_OFFSET..STRING_LENGTH_OFFSET + 8]
        .copy_from_slice(&(bytes.len() as u64).to_be_bytes());
    image[STRING_BYTES_OFFSET..].copy_from_slice(bytes);
    image
}

/// Materialize a string literal into `target_reg`: allocate a section of `total_size` bytes and copy
/// the literal's full object image (built into the constant pool by `string_object_image`) into it.
/// The machine only allocates and copies an opaque blob, so it holds no string layout. `total_size`
/// is the image's byte length, known at compile time.
pub fn emit_string_literal(
    target_reg: u8,
    const_id: u64,
    total_size: usize,
    reg_alloc: &mut RegisterAllocator,
) -> Result<Vec<UnprocessedInstruction>, CompileError> {
    let size_reg = reg_alloc.scratch_pool.take().ok_or_else(|| {
        CompileError::internal_compiler_error("no scratch register for string literal size")
    })?;
    let instrs = vec![
        UnprocessedInstruction::LoadImmediateU64((size_reg.into(), total_size as u64)),
        UnprocessedInstruction::Allocate((target_reg.into(), size_reg.into())),
        UnprocessedInstruction::StoreConstantArray((target_reg.into(), 0, const_id)),
    ];
    reg_alloc.scratch_pool.give_back(size_reg);
    Ok(instrs)
}

pub fn builtin_prin(section_idx_reg: RegisterType) {}

#[cfg(test)]
mod codegen_tests {
    use super::lower_program;
    use crate::intermediate_pass1::{analyze_ast_with_opts, AnalysisOptions};
    use crate::parser::TokenStream;
    use crate::parser::lexer::lex;
    use crate::parser::statement::parse_program;
    use crate::preprocessor::preprocess_indentation;
    use solid_snake_vm::executor::ext::VmExecutorExt;
    use solid_snake_vm::executor::interpreted::handles::{
        FileSystem, Network, VirtualConnSpec, VirtualNet,
    };
    use solid_snake_vm::executor::interpreted::implimentation::{
        InputSource, OutputSink, VmInterpretedExecutor,
    };
    use solid_snake_vm::opcodes::DecodedInstruction;

    /// Compile a source string through the full pipeline and run it with output captured into a
    /// buffer. Returns the VM (the call result lives in R0) and the captured output as text.
    fn run_src(src: &str) -> (VmInterpretedExecutor, String) {
        run_src_with_input(src, "")
    }

    /// Like `run_src`, but with constant folding disabled, so runtime paths that folding would
    /// evaluate away (such as string concatenation of constants) are compiled and run.
    fn run_src_no_opt(src: &str) -> (VmInterpretedExecutor, String) {
        run_src_opts(
            src,
            "",
            AnalysisOptions {
                fold_constants: false,
            },
        )
    }

    /// Like `run_src`, but with `input` fed to the read builtins through an input buffer. Runs the
    /// program under every configuration mode (folding on and off) and asserts the output is
    /// identical, so a difference between modes (such as a runtime path that disagrees with its
    /// folded form) fails the test. Returns the folded run for any further VM inspection.
    fn run_src_with_input(src: &str, input: &str) -> (VmInterpretedExecutor, String) {
        let modes = [
            AnalysisOptions {
                fold_constants: true,
            },
            AnalysisOptions {
                fold_constants: false,
            },
        ];
        let (mut result, mut baseline_out) = (None, None);
        for opts in modes {
            let (vm, out) = run_src_opts(src, input, opts);
            match &baseline_out {
                None => baseline_out = Some(out.clone()),
                Some(baseline) => assert_eq!(
                    &out, baseline,
                    "output differs between config modes (fold_constants={})",
                    opts.fold_constants
                ),
            }
            if opts.fold_constants {
                result = Some((vm, out));
            }
        }
        result.expect("folded run produced a result")
    }

    /// Like `run_src`, but with a virtual filesystem seeded from `files`, so file builtins are
    /// exercised without touching the host. Runs both fold modes and asserts they agree.
    fn run_src_with_files(src: &str, files: &[(&str, &str)]) -> (VmInterpretedExecutor, String) {
        run_src_with_files_pending(src, files, 0)
    }

    /// Like `run_src_with_files`, but every opened read pends `pend_reads` times before
    /// completing, driving the full op path (Pending, `__last_op`, `__poll`, fetch) that inline
    /// backends never take.
    fn run_src_with_files_pending(
        src: &str,
        files: &[(&str, &str)],
        pend_reads: u32,
    ) -> (VmInterpretedExecutor, String) {
        run_src_with_io(src, files, pend_reads, &[])
    }

    /// The widest seeding helper: a virtual filesystem plus a virtual network whose scripted
    /// connections (inbound bytes, reads-pend count) the program's listener will accept. Runs both
    /// fold modes and asserts they agree.
    fn run_src_with_io(
        src: &str,
        files: &[(&str, &str)],
        pend_reads: u32,
        conns: &[(&str, u32, usize)],
    ) -> (VmInterpretedExecutor, String) {
        let modes = [
            AnalysisOptions {
                fold_constants: true,
            },
            AnalysisOptions {
                fold_constants: false,
            },
        ];
        let (mut result, mut baseline_out) = (None, None);
        for opts in modes {
            let (vm, out) = run_src_opts_fs(src, "", opts, files, pend_reads, conns);
            match &baseline_out {
                None => baseline_out = Some(out.clone()),
                Some(baseline) => assert_eq!(
                    &out, baseline,
                    "output differs between config modes (fold_constants={})",
                    opts.fold_constants
                ),
            }
            if opts.fold_constants {
                result = Some((vm, out));
            }
        }
        result.expect("folded run produced a result")
    }

    fn run_src_opts(
        src: &str,
        input: &str,
        opts: AnalysisOptions,
    ) -> (VmInterpretedExecutor, String) {
        run_src_opts_fs(src, input, opts, &[], 0, &[])
    }

    /// The full pipeline with an explicit filesystem seed. An empty seed keeps the denied default,
    /// so ordinary tests cannot reach any filesystem.
    fn run_src_opts_fs(
        src: &str,
        input: &str,
        opts: AnalysisOptions,
        files: &[(&str, &str)],
        pend_reads: u32,
        conns: &[(&str, u32, usize)],
    ) -> (VmInterpretedExecutor, String) {
        let pre = preprocess_indentation(src).expect("preprocess");
        let tokens: Vec<_> = lex(&pre.transformed)
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let mut stream = TokenStream::new(tokens);
        let (ast, parse_errors) = parse_program(&mut stream);
        assert!(parse_errors.is_empty(), "parse errors: {parse_errors:?}");

        // Resolve imports so source tests can exercise std modules; import-free sources include
        // nothing and behave exactly as before.
        let mut test_sources = crate::source_map::SourceMap::new();
        let ast = match crate::modules::resolve_imports(&ast, &mut test_sources) {
            Ok(mut included) => {
                included.extend(ast);
                included
            }
            Err(errors) => panic!("import resolution failed: {errors:?}"),
        };

        let ctx = analyze_ast_with_opts(&ast, opts);
        assert!(
            !ctx.errors().is_fatal(),
            "compile errors: {:?}",
            ctx.errors()
        );

        let main = ctx.main_function();
        let funcs = ctx.functions().to_vec();
        let (decoded, constants, metas) = lower_program(&main, &funcs).expect("lower_program");
        let bytes: Vec<u8> = decoded.iter().flat_map(DecodedInstruction::encode).collect();

        let mut vm = VmInterpretedExecutor::new(None);
        vm.set_output(OutputSink::Buffer(Vec::new()));
        vm.set_input(InputSource::Buffer {
            data: input.as_bytes().to_vec(),
            pos: 0,
        });
        if !files.is_empty() {
            let seeded = files
                .iter()
                .map(|(p, c)| (p.to_string(), c.as_bytes().to_vec()))
                .collect();
            vm.set_filesystem(FileSystem::Virtual {
                files: seeded,
                pend_reads,
            });
        }
        if !conns.is_empty() {
            vm.set_network(Network::Virtual(VirtualNet {
                connections: conns
                    .iter()
                    .map(|(bytes, pends, max_read)| VirtualConnSpec {
                        incoming: bytes.as_bytes().to_vec(),
                        pend_reads: *pends,
                        max_read: *max_read,
                    })
                    .collect(),
                sent: Vec::new(),
            }));
        }
        vm.set_constants(constants);
        vm.set_functions(metas);
        vm.set_descriptors(ctx.descriptors());
        vm.preprocess_bytecode(&bytes).unwrap();
        vm.execute_processeded_bytecode().unwrap();
        let output = String::from_utf8(vm.take_output()).expect("utf8 output");
        (vm, output)
    }

    /// Compile a source string to its decoded instruction stream for structural inspection.
    fn decoded_for(src: &str) -> Vec<DecodedInstruction> {
        let pre = preprocess_indentation(src).expect("preprocess");
        let tokens: Vec<_> = lex(&pre.transformed)
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let mut stream = TokenStream::new(tokens);
        let (ast, parse_errors) = parse_program(&mut stream);
        assert!(parse_errors.is_empty(), "parse errors: {parse_errors:?}");
        let ctx = analyze_ast_with_opts(&ast, AnalysisOptions::default());
        assert!(!ctx.errors().is_fatal(), "compile errors: {:?}", ctx.errors());
        let main = ctx.main_function();
        let funcs = ctx.functions().to_vec();
        let (decoded, _, _) = lower_program(&main, &funcs).expect("lower_program");
        decoded
    }

    /// Parse and analyze a source string, returning the analysis context for inspection.
    fn analyze_source(src: &str) -> crate::intermediate_pass1::AnalysisContext {
        let pre = preprocess_indentation(src).expect("preprocess");
        let tokens: Vec<_> = lex(&pre.transformed)
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let mut stream = TokenStream::new(tokens);
        let (ast, parse_errors) = parse_program(&mut stream);
        assert!(parse_errors.is_empty(), "parse errors: {parse_errors:?}");
        analyze_ast_with_opts(&ast, AnalysisOptions::default())
    }

    use super::ParamMode::{Borrowed, Owned};

    /// The whole program's IR (main first) for the elision analyses. Function names are mangled by
    /// parameter types, so `find_fn` matches a bare name against its mangled form, and "main" names
    /// the top-level body.
    fn program_ir(ctx: &crate::intermediate_pass1::AnalysisContext) -> Vec<crate::intermediate_pass1::TypedIrFunction> {
        let mut ir_functions = vec![ctx.main_function()];
        ir_functions.extend(ctx.functions().to_vec());
        ir_functions
    }

    fn find_fn<'a>(
        ir_functions: &'a [crate::intermediate_pass1::TypedIrFunction],
        fn_name: &str,
    ) -> &'a crate::intermediate_pass1::TypedIrFunction {
        let mangled = format!("{fn_name}$");
        ir_functions
            .iter()
            .find(|f| f.name == fn_name || f.name.starts_with(&mangled))
            .unwrap_or_else(|| panic!("no function named {fn_name}"))
    }

    /// Compile `src`, then run the elision report for one function with the same modes codegen uses.
    fn rc_report_for(src: &str, fn_name: &str) -> super::RcElisionReport {
        let ctx = analyze_source(src);
        assert!(!ctx.errors().is_fatal(), "compile errors: {:?}", ctx.errors());
        let ir_functions = program_ir(&ctx);
        let func_refs: Vec<_> = ir_functions.iter().collect();
        let modes = super::analyze_param_modes(&func_refs);
        let func = find_fn(&ir_functions, fn_name);
        let own_borrowed = super::borrowed_param_ids(func, &modes);
        super::analyze_rc_elision(&func.body, &modes, &own_borrowed)
    }

    /// A sink that owns its parameter (it returns it), so passing to it stays an Owned position and
    /// the move-elision categories are exercised rather than dissolving into borrows.
    const RC_SINK: &str = "def sink(s: String) -> String:\n    return s\n\n";

    /// The borrow analysis's parameter modes for one function.
    fn param_modes_for(src: &str, fn_name: &str) -> Vec<super::ParamMode> {
        let ctx = analyze_source(src);
        assert!(!ctx.errors().is_fatal(), "compile errors: {:?}", ctx.errors());
        let ir_functions = program_ir(&ctx);
        let func_refs: Vec<_> = ir_functions.iter().collect();
        let modes = super::analyze_param_modes(&func_refs);
        modes[&find_fn(&ir_functions, fn_name).name].clone()
    }

    #[test]
    fn borrow_read_only_param_is_borrowed() {
        let m = param_modes_for("def f(s: String) -> Int:\n    return len(s)\n", "f");
        assert_eq!(m, vec![Borrowed]);
    }

    #[test]
    fn borrow_returned_param_is_owned() {
        // Ownership rides out on the return, so the caller cannot keep the only reference.
        let m = param_modes_for("def f(s: String) -> String:\n    return s\n", "f");
        assert_eq!(m, vec![Owned]);
    }

    #[test]
    fn borrow_field_stored_param_is_owned() {
        let m = param_modes_for(
            "type Box:\n    v: String\n\ndef f(b: Box, s: String):\n    b.v = s\n",
            "f",
        );
        assert_eq!(m, vec![Borrowed, Owned], "the box is read, the stored value escapes");
    }

    #[test]
    fn borrow_reassigned_param_is_owned() {
        // The end-of-scope drop releases the reassigned value, so the param cannot be borrowed.
        let m = param_modes_for(
            "def f(s: String) -> Int:\n    s = \"other\"\n    return len(s)\n",
            "f",
        );
        assert_eq!(m, vec![Owned]);
    }

    #[test]
    fn borrow_list_pushed_param_is_owned_buf_pushed_is_borrowed() {
        // The list stores its element (escape), the buffer only copies bytes out (read).
        let m = param_modes_for(
            "def f(xs: List[String], s: String, b: StrBuf, t: String):\n    push(xs, s)\n    buf_push(b, t)\n",
            "f",
        );
        assert_eq!(m, vec![Borrowed, Owned, Borrowed, Borrowed]);
    }

    #[test]
    fn borrow_escape_propagates_transitively() {
        // g stores its param, f only forwards to g, so f's param is owned through the fixpoint,
        // while a forward to a read-only callee stays borrowed.
        let src = "type Box:\n    v: String\n\ndef store(b: Box, s: String):\n    b.v = s\n\ndef f(b: Box, s: String):\n    store(b, s)\n\ndef peek(s: String) -> Int:\n    return len(s)\n\ndef g(s: String) -> Int:\n    return peek(s)\n";
        assert_eq!(param_modes_for(src, "f"), vec![Borrowed, Owned]);
        assert_eq!(param_modes_for(src, "g"), vec![Borrowed]);
    }

    #[test]
    fn borrow_recursive_read_only_param_stays_borrowed() {
        // The fixpoint terminates on the self-edge with no escape seed, so recursion alone does not
        // pessimize.
        let m = param_modes_for(
            "def f(s: String, n: Int) -> Int:\n    if n <= 0:\n        return len(s)\n    return f(s, n - 1)\n",
            "f",
        );
        assert_eq!(m, vec![Borrowed, Borrowed], "the string param and the trivially non-ref Int");
    }

    #[test]
    fn borrow_spawn_target_params_are_owned() {
        // The task outlives the spawner's frame, so no caller lifetime guarantee exists.
        let m = param_modes_for(
            "def worker(s: String):\n    print(s)\n\nlet x = \"hi\"\nspawn worker(x)\nscheduler_run()\n",
            "worker",
        );
        assert_eq!(m, vec![Owned]);
    }

    #[test]
    fn rc_call_arg_last_use_is_movable() {
        // `x`'s only use is the call, so passing it is a move: the retain is elidable. Top level,
        // because a variable local to a function with a return carries two drops (the return path
        // plus the fall-through) and the single-drop guard rightly refuses those until the
        // dominance refinement lands.
        let r = rc_report_for(
            &format!("{RC_SINK}let x = read_line()\nlet y = sink(x)\nwrite_str(y)\n"),
            "main",
        );
        assert_eq!(r.call_arg_total, 1, "one reference argument");
        assert_eq!(r.call_arg_movable, 1, "its last use is the call, so movable");
    }

    #[test]
    fn rc_value_used_after_is_not_movable() {
        // `x` is passed twice, so the first pass is not a move (it is still live), only the last.
        let r = rc_report_for(
            &format!("{RC_SINK}let x = read_line()\nlet a = sink(x)\nlet b = sink(x)\nwrite_str(a)\nwrite_str(b)\n"),
            "main",
        );
        assert_eq!(r.call_arg_total, 2, "two reference arguments");
        assert_eq!(r.call_arg_movable, 1, "only the last use is a move");
    }

    #[test]
    fn rc_loop_carried_is_not_movable() {
        // `x` is read every iteration, so it is live across the back-edge: its last linear use inside
        // the loop is NOT a move. A linear last-use analysis would wrongly mark it movable.
        let r = rc_report_for(
            &format!("{RC_SINK}let x = read_line()\nlet total = 0\nlet i = 0\nwhile i < 2:\n    total = total + len(sink(x))\n    i = i + 1\nprint(total)\n"),
            "main",
        );
        assert_eq!(r.call_arg_total, 1, "one reference argument, in the loop");
        assert_eq!(
            r.call_arg_movable, 0,
            "a loop-carried variable is live across iterations, so it must not be counted movable"
        );
    }

    // Runtime elision regressions distilled from the adversarial memory-safety review's attack
    // programs. Each uses a printing Delete finalizer as the oracle: a double-free prints twice, a
    // leak prints zero times, and the print position pins when the elided ownership actually ends.
    const RES_TYPE: &str =
        "type Res(Delete):\n    id: Int\n    def delete(self):\n        print(\"D\", self.id)\n\n";

    #[test]
    fn rc_conditional_move_at_join_frees_exactly_once() {
        // The value is passed on one branch only and its drop sits after the join, so the
        // control-flow guard must keep the counting. One finalizer per run, on both branch outcomes.
        let (_, out) = run_src(&format!(
            "{RES_TYPE}def take(r: Res) -> Int:\n    return r.id\n\ndef run(flag: Bool) -> Int:\n    let a = Res(5)\n    let x = 0\n    if flag:\n        x = take(a)\n    return x\n\nprint(\"t\", run(true))\nprint(\"f\", run(false))\n"
        ));
        assert_eq!(out, "t D 5\n5\nf D 5\n0\n");
    }

    #[test]
    fn rc_two_calls_frees_exactly_once_at_scope_end() {
        // Both callees only read their parameter, so the borrow analysis marks it Borrowed: neither
        // call retains or consumes, the caller keeps the one reference, and the finalizer fires at
        // the owner's scope end after both calls. Exactly one free either way is the invariant.
        let (_, out) = run_src(&format!(
            "{RES_TYPE}def peek(r: Res) -> Int:\n    return r.id\n\ndef consume(r: Res) -> Int:\n    return r.id\n\nlet r = Res(5)\nlet a = peek(r)\nlet b = consume(r)\nprint(\"ab\", a, b)\n"
        ));
        assert_eq!(out, "ab 5 5\nD 5\n");
    }

    #[test]
    fn rc_returned_and_passed_value_stays_live() {
        // The callee both reads its parameter and returns it, so ownership rides out on the return
        // and the caller's binding stays valid after.
        let (_, out) = run_src(&format!(
            "{RES_TYPE}def peek(r: Res) -> Int:\n    return r.id\n\ndef wrap(r: Res) -> Res:\n    let x = peek(r)\n    return r\n\nlet r = wrap(Res(6))\nprint(\"id\", r.id)\n"
        ));
        assert_eq!(out, "id 6\nD 6\n");
    }

    #[test]
    fn rc_spawned_value_usable_by_spawner_and_freed_once() {
        // Spawn takes its own reference, the spawner keeps using the value after, and exactly one
        // finalizer fires once both are done.
        let (_, out) = run_src(&format!(
            "{RES_TYPE}def worker(r: Res):\n    print(\"worker\", r.id)\n\nlet r = Res(8)\nspawn worker(r)\nprint(\"main sees\", r.id)\nscheduler_run()\n"
        ));
        assert_eq!(out, "main sees 8\nworker 8\nD 8\n");
    }

    #[test]
    fn rc_move_heavy_loop_frees_all_and_stays_bounded() {
        // Per-iteration temporaries moved through aliases and calls, 200 iterations: every resource's
        // finalizer fires exactly once and the heap stays bounded, so the elision leaks nothing and
        // frees nothing twice under sustained reuse.
        let (vm, out) = run_src(&format!(
            "{RES_TYPE}def take(r: Res) -> Int:\n    return r.id\n\ndef combine(a: Res, b: Res) -> Int:\n    return a.id + b.id\n\nlet i = 0\nlet acc = 0\nwhile i < 200:\n    let r = Res(i)\n    let q = r\n    acc = acc + take(q)\n    let x = Res(i)\n    let y = Res(i)\n    acc = acc + combine(x, y)\n    i = i + 1\nprint(\"acc\", acc)\n"
        ));
        let finalized = out.lines().filter(|l| l.starts_with("D ")).count();
        assert_eq!(finalized, 600, "600 resources must each finalize exactly once");
        assert!(out.ends_with("acc 59700\n"), "unexpected tail: {out:?}");
        assert!(
            vm.heap_section_count() < 40,
            "heap should stay bounded under reuse, got {}",
            vm.heap_section_count()
        );
    }

    #[test]
    fn continue_releases_the_iterations_references() {
        // `continue` jumps past the body's scope-end drops, so it must release the iteration's live
        // references itself. The continued iteration's resource finalizes at the continue, in order.
        let (_, out) = run_src(&format!(
            "{RES_TYPE}let i = 0\nwhile i < 4:\n    let r = Res(i)\n    i = i + 1\n    if i == 2:\n        continue\n    print(\"use\", r.id)\n"
        ));
        assert_eq!(out, "use 0\nD 0\nD 1\nuse 2\nD 2\nuse 3\nD 3\n");
    }

    #[test]
    fn break_releases_the_iterations_references() {
        // Same for `break`: the final iteration's references release before leaving the loop.
        let (_, out) = run_src(&format!(
            "{RES_TYPE}let i = 0\nwhile i < 5:\n    let r = Res(i)\n    i = i + 1\n    if i == 3:\n        break\nprint(\"done\")\n"
        ));
        assert_eq!(out, "D 0\nD 1\nD 2\ndone\n");
    }

    #[test]
    fn rc_aliasing_last_use_is_movable() {
        // `let b = a` with `a` dead afterward is a move of the reference into `b`. The source is a
        // runtime string (a literal would fold away and emit no retain), at top level so the source
        // has the single scope-end drop the move guard requires.
        let r = rc_report_for(
            "let a = read_line()\nlet b = a\nwrite_str(b)\n",
            "main",
        );
        assert_eq!(r.alias_total, 1, "one aliasing copy");
        assert_eq!(r.alias_movable, 1, "the source is dead after, so it is a move");
    }

    #[test]
    fn rc_field_store_is_kept_not_movable() {
        // Storing a reference into a struct field makes the struct share it, an escape that stays
        // counted rather than becoming a move.
        let r = rc_report_for(
            "type Box:\n    v: String\n\ndef setit(b: Box, s: String):\n    b.v = s\n",
            "setit",
        );
        assert_eq!(r.aggregate_store_kept, 1, "the field store is a kept escape");
        assert_eq!(r.call_arg_movable, 0, "no movable call argument here");
    }

    #[test]
    fn rc_indexed_load_is_kept() {
        // A loaded element is a borrowed reference into a live collection, a genuine new reference
        // that stays counted.
        let r = rc_report_for(
            "def geti(arr: Array[String]) -> Int:\n    let x = arr[0]\n    return len(x)\n",
            "geti",
        );
        assert_eq!(r.indexed_load_kept, 1, "the element load is a kept borrow");
    }

    #[test]
    fn fallible_parse_int_returns_result() {
        // The fallible-builtin convention: __parse_int sets a status that the prelude parse_int
        // wrapper reads to build a Result. Valid input yields Ok, invalid yields Err, and it composes
        // with `?`.
        let (_, out) = run_src(
            "def show(r: Result[Int, Error]) -> String:\n    return match r:\n        case Ok(n): \"ok \" + str(n)\n        case Err(e): \"err\"\n\ndef add_two(a: String, b: String) -> Result[Int, Error]:\n    let x = parse_int(a)?\n    let y = parse_int(b)?\n    return Ok(x + y)\n\nprint(show(parse_int(\"42\")))\nprint(show(parse_int(\"-17\")))\nprint(show(parse_int(\"12x\")))\nprint(show(parse_int(\"\")))\nprint(show(add_two(\"10\", \"20\")))\nprint(show(add_two(\"10\", \"zz\")))\n",
        );
        assert_eq!(out, "ok 42\nok -17\nerr\nerr\nok 30\nerr\n");
    }

    #[test]
    fn try_operator_propagates_result() {
        // `expr?` yields the Ok payload or returns the Err from the enclosing function early.
        let (_, out) = run_src(
            "def parse_digit(s: String, i: Int) -> Result[Int, Error]:\n    let b = byte_at(s, i)\n    if b >= 48 and b <= 57:\n        return Ok(b - 48)\n    return Err(Invalid(\"bad\"))\n\ndef sum2(s: String) -> Result[Int, Error]:\n    let a = parse_digit(s, 0)?\n    let b = parse_digit(s, 1)?\n    return Ok(a + b)\n\ndef report(r: Result[Int, Error]) -> String:\n    return match r:\n        case Ok(n): str(n)\n        case Err(e): \"err\"\n\nprint(report(sum2(\"34\")))\nprint(report(sum2(\"3x\")))\nprint(report(sum2(\"xy\")))\n",
        );
        assert_eq!(out, "7\nerr\nerr\n");
    }

    #[test]
    fn try_operator_propagates_option() {
        // `expr?` on an Option yields Some's payload or returns None early.
        let (_, out) = run_src(
            "def first(s: String) -> Option[Int]:\n    if len(s) > 0:\n        return Some(byte_at(s, 0))\n    return None\n\ndef both(a: String, b: String) -> Option[Int]:\n    let x = first(a)?\n    let y = first(b)?\n    return Some(x + y)\n\ndef show(o: Option[Int]) -> String:\n    return match o:\n        case Some(v): str(v)\n        case None: \"none\"\n\nprint(show(both(\"A\", \"B\")))\nprint(show(both(\"A\", \"\")))\n",
        );
        assert_eq!(out, "131\nnone\n");
    }

    #[test]
    fn try_operator_does_not_leak_on_error_path() {
        // The error payload propagated by `?` must not leak: repeatedly hitting the error path with a
        // fresh reference payload keeps the heap flat.
        let (vm, _) = run_src(
            "def check(s: String) -> Result[Int, Error]:\n    return Err(Invalid(s))\n\ndef use(s: String) -> Result[Int, Error]:\n    let x = check(s)?\n    return Ok(x)\n\nlet i = 0\nwhile i < 60:\n    let r = use(\"row\" + str(i))\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 12,
            "? error path leaked, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn prelude_option_result_methods() {
        // The prelude Option/Result/Error enums and their methods work end to end, including a
        // method call on a value returned across a function boundary and the Err path.
        let (_, out) = run_src(
            "def find_digit(s: String) -> Option[Int]:\n    let i = 0\n    while i < len(s):\n        let b = byte_at(s, i)\n        if b >= 48 and b <= 57:\n            return Some(b - 48)\n        i = i + 1\n    return None\n\ndef divide(a: Int, b: Int) -> Result[Int, Error]:\n    if b == 0:\n        return Err(Invalid(\"divide by zero\"))\n    return Ok(a / b)\n\nprint(find_digit(\"ab7\").unwrap_or(0))\nprint(find_digit(\"abc\").is_some())\nprint(divide(10, 2).unwrap_or(0))\nprint(divide(10, 0).unwrap_or(-1))\nprint(divide(10, 0).is_err())\n",
        );
        assert_eq!(out, "7\nfalse\n5\n-1\ntrue\n");
    }

    #[test]
    fn enum_method_does_not_collide_with_returning_function() {
        // Regression: a function returning a generic enum with a method used to share the enum
        // method's function id (the id was assigned before the return type was resolved, which
        // registers the method), so calling the function jumped to the method and trapped.
        let (_, out) = run_src(
            "enum Box[T]:\n    Full(T)\n    Empty\n\n    def tag(self) -> Int:\n        return match self:\n            case Full(v): 1\n            case Empty: 0\n\ndef make() -> Box[Int]:\n    return Full(9)\n\nlet b = make()\nlet r = match b:\n    case Full(v): v\n    case Empty: 0\nprint(r)\n",
        );
        assert_eq!(out, "9\n");
    }

    #[test]
    fn generic_enum_across_function_signatures() {
        // A generic enum as a function parameter and return type is monomorphized in the signature,
        // so a function can return `Option[Int]` (including a bare `None`) and another can match on
        // an `Option[Int]` parameter.
        let (_, out) = run_src(
            "def find_digit(s: String) -> Option[Int]:\n    let i = 0\n    while i < len(s):\n        let b = byte_at(s, i)\n        if b >= 48 and b <= 57:\n            return Some(b - 48)\n        i = i + 1\n    return None\n\ndef show(o: Option[Int]) -> String:\n    return match o:\n        case Some(v): \"found \" + str(v)\n        case None: \"no digit\"\n\nprint(show(find_digit(\"abc7de\")))\nprint(show(find_digit(\"hello\")))\n",
        );
        assert_eq!(out, "found 7\nno digit\n");
    }

    #[test]
    fn statement_match_dispatches_and_binds() {
        // A statement match dispatches on the variant tag and binds the payload in the arm.
        let (_, out) = run_src(
            "enum Shape:\n    Circle(Float)\n    Rect(Float, Float)\n\nlet c = Circle(2.0)\nmatch c:\n    case Circle(r):\n        print(\"circle\")\n        print(r)\n    case Rect(w, h):\n        print(\"rect\")\n",
        );
        assert_eq!(out, "circle\n2.0\n");
    }

    #[test]
    fn expression_match_yields_a_value() {
        // A match in value position yields the matched arm's value.
        let (_, out) = run_src(
            "enum Opt:\n    Some(Int)\n    None\n\nlet x = Some(42)\nlet v = match x:\n    case Some(n): n\n    case None: 0\nprint(v)\nlet y = None\nlet w = match y:\n    case Some(n): n\n    case None: -1\nprint(w)\n",
        );
        assert_eq!(out, "42\n-1\n");
    }

    #[test]
    fn expression_match_block_arm_yields_trailing_value() {
        // A block match-arm in value position yields its trailing expression, not its
        // second-to-last statement. A leading statement may use the arm's payload binding, and the
        // trailing value may start with a literal. Previously the trailing expression was dropped
        // and the match result left unassigned, so this returned a stale value.
        let (_, out) = run_src(
            "enum Shape:\n    Circle(Int)\n    Square(Int)\n\ndef area(s: Shape) -> Int:\n    return match s:\n        case Circle(r):\n            let a = 3 * r * r\n            a\n        case Square(side):\n            let a = side * side\n            a\n\nprint(area(Circle(2)))\nprint(area(Square(3)))\n",
        );
        assert_eq!(out, "12\n9\n");

        // A String result, and a trailing value that begins with a string literal.
        let (_, out2) = run_src(
            "enum Shape:\n    Circle(Int)\n\ndef describe(s: Shape) -> String:\n    return match s:\n        case Circle(r):\n            let a = 3 * r * r\n            \"circle \" + str(a)\n\nprint(describe(Circle(2)))\n",
        );
        assert_eq!(out2, "circle 12\n");
    }

    #[test]
    fn expression_match_block_arm_reference_result_does_not_leak() {
        // The trailing value's scope-end drops fire after it is read, so a reference result built
        // from arm-local strings stays balanced. Repeatedly evaluating keeps the heap flat.
        let (vm, out) = run_src(
            "enum Msg:\n    Text(String)\n    Empty\n\ndef shout(m: Msg) -> String:\n    return match m:\n        case Text(s):\n            let loud = s + \"!\"\n            loud\n        case Empty:\n            \"quiet\"\n\nprint(shout(Text(\"hi\")))\nlet i = 0\nwhile i < 60:\n    let r = shout(Text(\"row\" + str(i)))\n    i = i + 1\n",
        );
        assert_eq!(out, "hi!\n");
        assert!(
            vm.heap_section_count() <= 12,
            "block-arm value leaked, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn match_binds_reference_payload_without_leaking() {
        // A reference payload bound in an arm and returned is retained correctly, so repeatedly
        // matching a fresh value keeps the heap flat.
        let (vm, out) = run_src(
            "enum Msg:\n    Text(String)\n    Empty\n\ndef describe(m: Msg) -> String:\n    return match m:\n        case Text(s): s\n        case Empty: \"empty\"\n\nprint(describe(Text(\"hi\")))\nlet i = 0\nwhile i < 60:\n    let r = describe(Text(\"row\" + str(i)))\n    i = i + 1\n",
        );
        assert_eq!(out, "hi\n");
        assert!(
            vm.heap_section_count() <= 10,
            "match leaked payloads, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn expression_match_computed_arm_types_the_result() {
        // A computed arm value (`v * 10`, not a bare binding) still gives the match result its type,
        // so a later use like printing it resolves the right overload instead of an untyped value.
        let (_, out) = run_src(
            "let a: Option[Int] = Some(7)\nlet x = match a:\n    case Some(v): v * 10\n    case None: 0\nprint(x)\n",
        );
        assert_eq!(out, "70\n");
    }

    #[test]
    fn match_in_loop_does_not_leak() {
        // A match directly inside a loop, binding and using a reference payload each iteration, must
        // release the binding and any arm-local so the heap stays flat.
        let (vm, _) = run_src(
            "enum Msg:\n    Text(String)\n    Empty\n\nlet i = 0\nwhile i < 80:\n    let m = Text(\"row\" + str(i))\n    match m:\n        case Text(s):\n            let up = s + \"!\"\n        case Empty:\n            print(\"empty\")\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 10,
            "match in a loop leaked, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn variant_construction_reference_counts() {
        // A reference-payload variant built in a loop must free its payload each iteration through
        // the ordinary struct path, so the heap stays flat rather than leaking a string per call.
        let (vm, _) = run_src(
            "enum Msg:\n    Text(String)\n    Empty\n\nlet i = 0\nwhile i < 60:\n    let m = Text(\"row\" + str(i))\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 8,
            "variant payloads leaked, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn generic_variant_instantiates_enum() {
        // Constructing variants of a generic enum instantiates the concrete instance with a backing
        // layout per variant. The annotation completes the type parameter the payload does not fix.
        let ctx = analyze_source(
            "let a: Result[Int, String] = Ok(5)\nlet b: Result[Int, String] = Err(\"bad\")\n",
        );
        assert!(!ctx.errors().is_fatal(), "compile errors: {:?}", ctx.errors());
        let inst = ctx
            .enum_layout("Result$Int$Str")
            .expect("Result[Int, String] instantiated");
        let names: Vec<&str> = inst.variants.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["Ok", "Err"]);
        // Ok holds the Int payload; Err holds the String payload, traced as a reference.
        let descriptors = ctx.descriptors();
        let err = ctx.struct_layout("Result$Int$Str.Err").expect("Err layout");
        assert_eq!(descriptors[err.id].ref_field_offsets, vec![16]);
    }

    #[test]
    fn generic_type_annotation_resolves_to_instance() {
        // Regression: a generic annotation (`Box[Int]`) must collapse to its monomorphized type so
        // it matches the initializer instead of reaching codegen as an unresolved generic.
        let (_, out) = run_src(
            "type Box[T]:\n    v: T\n\nlet b: Box[Int] = Box(5)\nprint(b.v)\n",
        );
        assert_eq!(out, "5\n");
    }

    #[test]
    fn enum_declaration_registers_variant_layouts() {
        // Each variant registers as a struct-like layout keyed `Enum.Variant`, and the enum layout
        // lists the variants. A reference payload becomes a traced reference field in the variant's
        // descriptor, so the variant is reference counted through the ordinary struct path.
        let ctx = analyze_source(
            "enum Shape:\n    Circle(Float)\n    Rect(Float, Float)\n\nenum Msg:\n    Text(String)\n    Empty\n",
        );
        assert!(!ctx.errors().is_fatal(), "compile errors: {:?}", ctx.errors());

        let shape = ctx.enum_layout("Shape").expect("Shape enum registered");
        let names: Vec<&str> = shape.variants.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["Circle", "Rect"]);

        // Rect's backing struct has two payload slots at the post-header offsets.
        let rect = ctx.struct_layout("Shape.Rect").expect("Rect variant layout");
        assert_eq!(rect.fields.len(), 2);
        assert_eq!(rect.fields[0].offset, 16);
        assert_eq!(rect.fields[1].offset, 24);

        // Text(String)'s descriptor traces its string payload; Empty's traces nothing.
        let descriptors = ctx.descriptors();
        let text = ctx.struct_layout("Msg.Text").expect("Text variant layout");
        assert_eq!(descriptors[text.id].ref_field_offsets, vec![16]);
        let empty = ctx.struct_layout("Msg.Empty").expect("Empty variant layout");
        assert!(descriptors[empty.id].ref_field_offsets.is_empty());
    }

    /// Compile a source string and return the body IR of the user function named `f`, for testing
    /// the planning pass in isolation.
    fn function_ir(src: &str) -> Vec<crate::intermediate_pass1::TypedIRInstruction> {
        let pre = preprocess_indentation(src).expect("preprocess");
        let tokens: Vec<_> = lex(&pre.transformed)
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let mut stream = TokenStream::new(tokens);
        let (ast, parse_errors) = parse_program(&mut stream);
        assert!(parse_errors.is_empty(), "parse errors: {parse_errors:?}");
        let ctx = analyze_ast_with_opts(&ast, AnalysisOptions::default());
        assert!(!ctx.errors().is_fatal(), "compile errors: {:?}", ctx.errors());
        ctx.functions()
            .iter()
            .find(|f| f.name == "f")
            .expect("function f")
            .body
            .clone()
    }

    #[test]
    fn spilling_function_computes_correctly() {
        // A function with far more live variables than usable registers must spill and reload
        // correctly. Each local depends on the previous, so all stay live to the end, and the
        // returned one is reloaded from the spill table. The chain a{i} = a{i-1} + 1 from a0 = 0
        // yields 129.
        let mut src = String::from("def big(x: Int) -> Int:\n    let a0 = x\n");
        for i in 1..130 {
            src.push_str(&format!("    let a{i} = a{prev} + 1\n", prev = i - 1));
        }
        src.push_str("    return a129\n\nlet r = big(0)\n");
        let (vm, _) = run_src(&src);
        assert_eq!(vm.registers().raw[0] as i64, 129);
    }

    #[test]
    fn loop_depths_mark_the_loop_body() {
        use super::loop_depths;
        // A straight-line function has no loop, so every statement is at depth 0.
        let straight = function_ir("def f(n: Int) -> Int:\n    let a = n + 1\n    return a\n");
        assert!(loop_depths(&straight).iter().all(|&d| d == 0));
        // A while loop puts its body at depth 1, so at least one statement is deeper than 0.
        let looped = function_ir(
            "def f(n: Int) -> Int:\n    let t = 0\n    let i = 0\n    while i < n:\n        t = t + i\n        i = i + 1\n    return t\n",
        );
        assert!(loop_depths(&looped).iter().any(|&d| d >= 1));
    }

    #[test]
    fn loop_weighting_keeps_a_loop_variable_in_registers() {
        // Over capacity by a few, one variable is used only inside a loop. By raw access count it
        // would be a spill candidate, but loop weighting makes its single in-loop use outweigh the
        // straight-line chain's, so it stays register-resident and does not reload every iteration.
        use super::{register_resident_capacity, RegisterAllocator};
        use solid_snake_vm::executor::interpreted::implimentation::MAX_REGISTERS;

        let capacity = register_resident_capacity(MAX_REGISTERS);
        let mut src = String::from("def f(n: Int) -> Int:\n    let a0 = n\n");
        // A straight-line chain of depth-0 variables, each used once after definition.
        for i in 1..capacity {
            src.push_str(&format!("    let a{i} = a{prev} + 0\n", prev = i - 1));
        }
        // A variable used only inside a loop, plus a couple of loop helpers, pushing over capacity.
        src.push_str("    let hot = n\n    let acc = 0\n    let i = 0\n    while i < 3:\n        acc = acc + hot\n        i = i + 1\n");
        src.push_str(&format!("    return acc + a{}\n", capacity - 1));
        let ir = function_ir(&src);

        // The loop-carried `hot` is the variable read in the `acc = acc + hot` statement inside the
        // loop; find its id as a variable that appears at loop depth >= 1.
        let depths = super::loop_depths(&ir);
        let mut in_loop_vars = std::collections::HashSet::new();
        for (idx, instr) in ir.iter().enumerate() {
            if depths[idx] >= 1 {
                super::for_each_stmt_var(&instr.kind, &mut |v| {
                    in_loop_vars.insert(v);
                });
            }
        }
        assert!(!in_loop_vars.is_empty(), "expected variables inside the loop");

        let mut alloc = RegisterAllocator::new(MAX_REGISTERS);
        alloc.plan(&ir, &[]);
        assert!(alloc.needs_spill_table(), "test should force spilling");
        for v in in_loop_vars {
            assert!(
                !alloc.is_memory_resident(v),
                "a loop-used variable was spilled despite loop weighting"
            );
        }
    }

    #[test]
    fn spilling_across_a_branch_is_correct() {
        // The reason spill assignment must be static, not reactive: an early-return branch used to
        // desync the compiler's idea of where a spilled variable lived from the path actually run,
        // corrupting a value read after the branch. With a fixed per-variable location this is
        // sound. All a{i} equal n, so a129 - a128 is 0 no matter how many spill, on every path.
        let mut src = String::from("def f(n: Int) -> Int:\n    let a0 = n\n");
        for i in 1..130 {
            src.push_str(&format!("    let a{i} = a{prev} + 0\n", prev = i - 1));
        }
        // A never-taken early return, then a use of two spilled variables on the fall-through path.
        src.push_str("    if n > 1000:\n        return a129\n    return a129 - a128\n\nlet r = f(7)\n");
        let (vm, _) = run_src(&src);
        assert_eq!(vm.registers().raw[0] as i64, 0);
    }

    #[test]
    fn spilling_function_with_reference_local_does_not_leak() {
        // A reference local created early is evicted by the following Int chain (which forces the
        // spill), then read at the end (forcing a reload) and dropped. If eviction or the drop of an
        // evicted reference mishandled the handle, the string would leak once per call, growing the
        // heap with the loop count. Correct release keeps the working set to one string per call.
        let mut src = String::from("def big(x: Int) -> Int:\n    let s = \"ref\"\n    let a0 = x\n");
        for i in 1..130 {
            src.push_str(&format!("    let a{i} = a{prev} + 1\n", prev = i - 1));
        }
        src.push_str("    return a129 + len(s)\n\nlet k = 0\nwhile k < 50:\n    let r = big(k)\n    k = k + 1\n");
        let (vm, _) = run_src(&src);
        assert!(
            vm.heap_section_count() <= 8,
            "spilling function leaked a reference local, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn non_spilling_function_emits_no_spill_table_free() {
        // A function well under the register threshold allocates no spill table, so it must emit no
        // Deallocate: the table is freed only when one was actually allocated.
        let decoded = decoded_for("def add(a: Int, b: Int) -> Int:\n    return a + b\n\nlet x = add(2, 3)\n");
        assert!(
            !decoded
                .iter()
                .any(|i| matches!(i, DecodedInstruction::Deallocate(_))),
            "a non-spilling function should not free a spill table it never allocated"
        );
    }

    #[test]
    fn planning_spills_only_past_capacity() {
        // The planning pass makes a variable memory-resident only when the function has more
        // distinct variables than register-resident capacity, and allocates exactly one slot per
        // memory-resident variable.
        use super::{register_resident_capacity, RegisterAllocator};
        use solid_snake_vm::executor::interpreted::implimentation::MAX_REGISTERS;

        let capacity = register_resident_capacity(MAX_REGISTERS);

        // A chain of `capacity` variables fits with no spilling.
        let mut fit = String::from("def f() -> Int:\n    let a0 = 0\n");
        for i in 1..capacity {
            fit.push_str(&format!("    let a{i} = a{prev} + 1\n", prev = i - 1));
        }
        fit.push_str(&format!("    return a{}\n", capacity - 1));
        let ir_fit = function_ir(&fit);
        let mut plan_fit = RegisterAllocator::new(MAX_REGISTERS);
        plan_fit.plan(&ir_fit, &[]);
        assert!(!plan_fit.needs_spill_table(), "should not spill at capacity");

        // Ten more variables force exactly ten slots.
        let mut over = String::from("def f() -> Int:\n    let a0 = 0\n");
        for i in 1..(capacity + 10) {
            over.push_str(&format!("    let a{i} = a{prev} + 1\n", prev = i - 1));
        }
        over.push_str(&format!("    return a{}\n", capacity + 9));
        let ir_over = function_ir(&over);
        let mut plan_over = RegisterAllocator::new(MAX_REGISTERS);
        plan_over.plan(&ir_over, &[]);
        assert_eq!(plan_over.spill_slot_count(), 10);
    }

    #[test]
    fn calls_function_and_returns_value() {
        let (vm, _) =
            run_src("def add(a: Int, b: Int) -> Int:\n    return a + b\n\nlet x = add(2, 3)\n");
        assert_eq!(vm.registers().raw[0] as i64, 5);
    }

    #[test]
    fn recursive_fibonacci() {
        let src = "def fib(n: Int) -> Int:\n    if n < 2:\n        return n\n    return fib(n - 1) + fib(n - 2)\n\nlet x = fib(10)\n";
        let (vm, _) = run_src(src);
        assert_eq!(vm.registers().raw[0] as i64, 55);
    }

    #[test]
    fn prints_ints_space_separated() {
        let (_, out) = run_src("let a = 2\nlet b = 3\nprint(a, b, a + b)\n");
        assert_eq!(out, "2 3 5\n");
    }

    #[test]
    fn prints_float_bool_string() {
        let (_, out) = run_src("let f = 1.5\nlet b = 1 < 2\nlet s = \"hi\"\nprint(f)\nprint(b)\nprint(s)\n");
        assert_eq!(out, "1.5\ntrue\nhi\n");
    }

    #[test]
    fn unary_negation_and_not() {
        let (_, out) = run_src("let a = 5\nlet b = -a\nlet t = 1 < 2\nlet f = not t\nprint(b)\nprint(f)\n");
        assert_eq!(out, "-5\nfalse\n");
    }

    #[test]
    fn rc_frees_dropped_structs() {
        // Each iteration allocates a Box and lets it drop at the loop body's scope end. With RC
        // the section is freed and reused, so the heap stays tiny rather than growing to 50.
        let (vm, _) =
            run_src("type Box:\n    v: Int\n\nlet i = 0\nwhile i < 50:\n    let b = Box(i)\n    i = i + 1\n");
        assert!(
            vm.heap_section_count() <= 4,
            "expected reuse, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn runtime_string_concat() {
        // With folding off, `a + b` compiles to a runtime concatenation rather than a folded
        // constant, exercising the StrBuf-build desugar.
        let (_, out) = run_src_no_opt("let a = \"hello\"\nlet b = \"world\"\nprint(a + b)\n");
        assert_eq!(out, "helloworld\n");
    }

    #[test]
    fn runtime_string_concat_of_literals() {
        let (_, out) = run_src_no_opt("print(\"x\" + \"y\")\n");
        assert_eq!(out, "xy\n");
    }

    #[test]
    fn opt_mode_folds_literal_concatenation() {
        // With folding on, a run of only string literals folds to one constant at compile time, so
        // the concatenation compiles to exactly the bytecode of the equivalent single literal (the
        // prelude is identical in both, so only the folded statement differs). The no-opt
        // counterpart above builds the buffer instead, and both produce the same string.
        let concat = decoded_for("let r = \"a\" + \"b\" + \"c\"\nprint(r)\n");
        let literal = decoded_for("let r = \"abc\"\nprint(r)\n");
        assert_eq!(
            concat.len(),
            literal.len(),
            "opt-mode literal concatenation should fold to the same bytecode as the single literal"
        );
        let (_, out) = run_src("let r = \"a\" + \"b\" + \"c\"\nprint(r)\n");
        assert_eq!(out, "abc\n");
    }

    #[test]
    fn string_parameter_and_return() {
        // A function taking and returning String, concatenating a parameter, run without folding so
        // the concatenation happens at runtime.
        let (_, out) = run_src_no_opt(
            "def greet(name: String) -> String:\n    return \"hello \" + name\n\nlet who = \"george\"\nprint(greet(who))\nprint(greet(\"world\"))\n",
        );
        assert_eq!(out, "hello george\nhello world\n");
    }

    #[test]
    fn str_surface_over_scalars() {
        // One `str` name resolves by argument type to the right conversion.
        let (_, out) = run_src(
            "print(str(42))\nprint(str(3.5))\nprint(str(1 < 2))\nprint(str(\"hi\"))\n",
        );
        assert_eq!(out, "42\n3.5\ntrue\nhi\n");
    }

    #[test]
    fn str_over_user_display_type() {
        // A user type conforming to Display joins the same `str` surface: str(p) routes through the
        // generic bridge to the type's str(self).
        let (_, out) = run_src(
            "type Point(Display):\n    x: Int\n    y: Int\n\n    def str(self) -> String:\n        return \"(\" + int_to_str(self.x) + \", \" + int_to_str(self.y) + \")\"\n\nprint(str(Point(3, 4)))\n",
        );
        assert_eq!(out, "(3, 4)\n");
    }

    #[test]
    fn number_to_string_conversions() {
        let (_, out) = run_src(
            "print(int_to_str(42))\nprint(float_to_str(3.5))\nprint(bool_to_str(1 < 2))\n",
        );
        assert_eq!(out, "42\n3.5\ntrue\n");
    }

    #[test]
    fn string_concat_preserves_operand_order() {
        // Regression: `+` normalization used to push a constant operand left, which is valid for
        // numbers but reverses string concatenation. A converted number then a literal must stay in
        // order. Runs under both fold modes.
        let (_, out) = run_src("let s = int_to_str(7) + \"!\"\nprint(s)\n");
        assert_eq!(out, "7!\n");
    }

    #[test]
    fn converted_number_concatenates_into_message() {
        let (_, out) = run_src("let n = 3\nprint(\"n = \" + int_to_str(n))\n");
        assert_eq!(out, "n = 3\n");
    }

    #[test]
    fn runtime_string_equality_by_content() {
        // A runtime-built string must equal an identical constant by content, not heap identity, so
        // == goes through the StrEq builtin rather than comparing pointers.
        let (_, out) = run_src_no_opt(
            "let x = \"h\" + \"i\"\nif x == \"hi\":\n    print(\"eq\")\nif x != \"ho\":\n    print(\"neq\")\n",
        );
        assert_eq!(out, "eq\nneq\n");
    }

    #[test]
    fn runtime_concat_does_not_leak() {
        // Each iteration allocates concatenated strings that must be freed. Repeating keeps the heap
        // bounded, so the concat desugar's buffer, its result, and its operands are reference counted
        // correctly.
        let (vm, _) = run_src_no_opt(
            "let i = 0\nwhile i < 50:\n    let s = \"a\" + \"b\"\n    let t = s + \"c\"\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 6,
            "expected concatenated strings freed, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn for_over_string_list_binds_string_elements() {
        // The visible payoff of Iterator[T]: iterating a List[String] binds String elements whose
        // methods and operators dispatch as strings, through ListIter[String](Iterator[String]).
        let (_, out) = run_src(
            "let parts = split(\"a,b,c\", \",\")\nlet joined = \"\"\nfor p in parts:\n    joined = joined + p + \"!\"\nprint(joined)\nprint(len(parts))\n",
        );
        assert_eq!(out, "a!b!c!\n3\n");
    }

    #[test]
    fn user_generic_iterator_conforms_and_runs() {
        // A user type conforming to the parameterized prelude protocol at a concrete element,
        // driven by the same for desugar as the built-in iterators.
        let (_, out) = run_src(
            "type Twice(Iterator[Int]):\n    left: Int\n    value: Int\n\n    def iter(self) -> Twice:\n        return Twice(2, self.value)\n\n    def has_next(self) -> Bool:\n        return self.left > 0\n\n    def next(self) -> Int:\n        self.left = self.left - 1\n        return self.value\n\nlet t = Twice(2, 7)\nfor x in t:\n    print(x)\n",
        );
        assert_eq!(out, "7\n7\n");
    }

    #[test]
    fn conditionally_reassigned_constant_does_not_fold_stale() {
        // A constant-initialized variable reassigned inside an if, then consumed by folding after
        // the merge. The linear fold used to carry the initializer's constant across the merge and
        // fold the concat against the untaken path's value.
        let (_, out) = run_src(
            "def f(s: String) -> String:\n    let parts = split(s, \" \")\n    let path = \"?\"\n    if len(parts) >= 2:\n        path = parts[1]\n    return \"served \" + path\n\nprint(f(\"GET /one HTTP/1.0\"))\n",
        );
        assert_eq!(out, "served /one\n");
    }

    #[test]
    fn if_else_assigned_constant_after_merge_is_sound() {
        // Both branches assign different constants. The fold must not pick either across the
        // merge; run_src already asserts folded and unfolded outputs agree.
        let (_, out) = run_src(
            "let x = 1\nif len(\"aa\") == 2:\n    x = 2\nelse:\n    x = 3\nprint(x + 10)\n",
        );
        assert_eq!(out, "12\n");
    }

    #[test]
    fn loop_condition_written_in_match_arm_terminates() {
        // A variable read by a loop condition and assigned inside a match arm within the loop must
        // register as a loop write. Dropping that fact let constant folding treat the condition as
        // fixed and fold an infinite loop.
        let (_, out) = run_src(
            "type Ctr:\n    n: Int\n\n    def step(self) -> Result[Int, Error]:\n        self.n = self.n + 1\n        return Ok(self.n)\n\nlet c = Ctr(0)\nlet done = false\nwhile not done:\n    match c.step():\n        case Ok(v):\n            if v > 2:\n                done = true\n        case Err(e):\n            done = true\nprint(c.n)\n",
        );
        assert_eq!(out, "3\n");
    }

    #[test]
    fn void_function_call_as_statement() {
        // A function with no return type called for effect. The discarded destination is pinned to
        // Int so nothing downstream sees an unresolved type.
        let (_, out) = run_src(
            "def shout(x: Int):\n    print(x * 2)\n\nshout(3)\nshout(4)\n",
        );
        assert_eq!(out, "6\n8\n");
    }

    #[test]
    fn read_file_returns_contents_or_error() {
        let (_, out) = run_src_with_files(
            "def show(r: Result[String, Error]) -> String:\n    return match r:\n        case Ok(c): \"ok \" + c\n        case Err(e): match e:\n            case NotFound: \"missing\"\n            case PermissionDenied: \"denied\"\n            case Invalid(p): \"invalid \" + p\n\nprint(show(read_file(\"config.txt\")))\nprint(show(read_file(\"absent.txt\")))\n",
            &[("config.txt", "port=8080")],
        );
        assert_eq!(out, "ok port=8080\nmissing\n");
    }

    #[test]
    fn write_file_round_trips_and_reports_count() {
        let (vm, out) = run_src_with_files(
            "match write_file(\"out.txt\", \"hello\"):\n    case Ok(n):\n        print(\"wrote\", n)\n    case Err(e):\n        print(\"failed\")\nprint(read_file(\"out.txt\").unwrap_or(\"?\"))\nprint(file_exists(\"out.txt\"))\nprint(file_exists(\"other.txt\"))\n",
            &[("seed.txt", "")],
        );
        assert_eq!(out, "wrote 5\nhello\ntrue\nfalse\n");
        assert_eq!(vm.handles().live_count(), 0, "all file handles closed");
    }

    #[test]
    fn denied_filesystem_maps_to_permission_error() {
        // Without a seeded filesystem the denied default refuses everything, and the wrapper turns
        // that into PermissionDenied rather than a trap.
        let (_, out) = run_src(
            "def show(e: Error) -> String:\n    return match e:\n        case PermissionDenied: \"denied\"\n        case NotFound: \"missing\"\n        case Invalid(p): \"invalid\"\n\nmatch read_file(\"anything.txt\"):\n    case Ok(c):\n        print(\"ok\")\n    case Err(e):\n        print(show(e))\nprint(file_exists(\"anything.txt\"))\n",
        );
        assert_eq!(out, "denied\nfalse\n");
    }

    #[test]
    fn stale_handle_after_close_is_recoverable() {
        // Reading through a closed File fails as an error value through the generation check,
        // never as a trap, and the handle table ends the program empty.
        let (vm, out) = run_src_with_files(
            "match open_file(\"f.txt\"):\n    case Ok(f):\n        f.close()\n        print(f.read(4).is_err())\n    case Err(e):\n        print(\"open failed\")\n",
            &[("f.txt", "data")],
        );
        assert_eq!(out, "true\n");
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn tcp_serves_one_scripted_request_end_to_end() {
        // The whole networking surface in one pass, over the virtual backend: listen, accept the
        // scripted connection, read its request (which pends once, exercising the socket op
        // path), look the file up on the virtual filesystem, write the response, close. The
        // response is asserted from the network capability's sent log.
        let (vm, out) = run_src_with_io(
            "match listen(80):\n    case Ok(server):\n        match server.accept():\n            case Ok(conn):\n                match conn.read(4096):\n                    case Ok(request):\n                        let body = read_file(\"cfg.txt\").unwrap_or(\"missing\")\n                        conn.write(\"HTTP/1.0 200 OK\\r\\n\\r\\n\" + body)\n                        conn.close()\n                        print(\"served\")\n                    case Err(e):\n                        print(\"read failed\")\n            case Err(e):\n                print(\"accept failed\")\n        server.close()\n    case Err(e):\n        print(\"no network\")\n",
            &[("cfg.txt", "port=1")],
            0,
            &[("GET /cfg.txt HTTP/1.0\r\n\r\n", 1, 0)],
        );
        assert_eq!(out, "served\n");
        match vm.network() {
            Network::Virtual(net) => {
                assert_eq!(net.sent.len(), 1);
                assert_eq!(
                    String::from_utf8_lossy(&net.sent[0]),
                    "HTTP/1.0 200 OK\r\n\r\nport=1"
                );
            }
            other => panic!("unexpected network: {other:?}"),
        }
        assert_eq!(vm.handles().live_count(), 0, "sockets and ops all closed");
    }

    #[test]
    fn spawned_tasks_run_and_complete() {
        // Two spawned tasks queue before the scheduler starts (lazy state), then run to
        // completion, and main resumes after the queue drains. Scheduling order beyond two
        // queued tasks is unspecified (the dequeue is swap-remove, not FIFO).
        let (vm, out) = run_src(
            "def shout(tag: String, n: Int):\n    print(tag, n)\n\nspawn shout(\"a\", 1)\nspawn shout(\"b\", 2)\nprint(\"before\")\nscheduler_run()\nprint(\"after\")\n",
        );
        assert_eq!(out, "before\na 1\nb 2\nafter\n");
        assert_eq!(vm.handles().live_count(), 0, "finished contexts leave no handles");
    }

    #[test]
    fn scheduler_run_from_a_task_is_a_no_op() {
        // Only main may drive the scheduler loop: a task calling scheduler_run would dequeue its
        // siblings and strand itself outside every list the moment one parked (found by the
        // adversarial review). The guard makes the call return immediately, so the sibling still
        // runs under main's loop, after the caller.
        let (vm, out) = run_src(
            "def naughty():\n    print(\"naughty: before\")\n    scheduler_run()\n    print(\"naughty: after\")\n\ndef other():\n    print(\"other\")\n\nspawn naughty()\nspawn other()\nscheduler_run()\nprint(\"main: done\")\n",
        );
        assert_eq!(out, "naughty: before\nnaughty: after\nother\nmain: done\n");
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn comment_lines_may_open_a_block_body() {
        // Whole-line comments between a block header and the first statement sit before the
        // Indent token (the preprocessor measures indentation from the first code line), which
        // used to fail the parse. Every block form takes leading comments, several in a row.
        let (_, out) = run_src(
            "def f(x: Int) -> Int:\n    # leading comment\n    # second consecutive comment\n    if x > 1:\n        # comment opening an if body\n        return x\n    while x < 1:\n        # comment opening a while body\n        x = x + 1\n    return x\n\nprint(f(0), f(2))\n",
        );
        assert_eq!(out, "1 2\n");
    }

    #[test]
    fn str_buf_builds_across_growth_and_stays_usable() {
        // The buffer grows through several doubling boundaries, reads back byte-identical, and
        // stays usable after buf_to_str (which copies out rather than consuming).
        let (vm, out) = run_src(
            "let b = str_buf()\nlet i = 0\nwhile i < 100:\n    buf_push(b, \"ab\")\n    i = i + 1\nprint(buf_len(b))\nlet s = buf_to_str(b)\nprint(len(s))\nbuf_push(b, \"!\")\nprint(buf_len(b))\nprint(substring(s, 0, 4))\n",
        );
        assert_eq!(out, "200\n200\n201\nabab\n");
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn str_buf_building_is_linear_not_quadratic() {
        // The point of the buffer: building a large string is linear. A per-character `+`
        // accumulator reallocates the whole result every step, so N characters cost O(N^2) heap
        // bytes churned; the buffer amortizes to O(N). The proxy for "linear" here is the heap
        // peak: building 4000 characters through the buffer holds one growing backing plus small
        // temporaries, a bounded number of live sections, not thousands. A quadratic `+` version
        // would leave a trail of ever-larger intermediate strings.
        let (vm, out) = run_src(
            "let b = str_buf()\nlet i = 0\nwhile i < 4000:\n    buf_push(b, \"x\")\n    i = i + 1\nprint(buf_len(b))\n",
        );
        assert_eq!(out, "4000\n");
        assert!(
            vm.heap_section_count() <= 12,
            "buffer building should hold a bounded working set, peak {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn str_buf_push_byte_builds_without_per_char_strings() {
        // buf_push_byte appends a byte value with no intermediate string. http_lower now uses it,
        // so lowercasing is byte-in, byte-out. This pins both the builtin and that shape.
        let (vm, out) = run_src(
            "let b = str_buf()\nbuf_push(b, \"ab\")\nbuf_push_byte(b, 67)\nbuf_push_byte(b, 68)\nprint(buf_to_str(b), buf_len(b))\n",
        );
        assert_eq!(out, "abCD 4\n");
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn str_buf_scoped_buffers_do_not_leak() {
        // A buffer created and dropped per call must release its object and backing every time:
        // heap peak stays flat across many iterations instead of growing by two sections each.
        let (vm, out) = run_src(
            "def build(n: Int) -> String:\n    let b = str_buf()\n    let i = 0\n    while i < n:\n        buf_push(b, \"x\")\n        i = i + 1\n    return buf_to_str(b)\n\nlet i = 0\nwhile i < 60:\n    let s = build(20)\n    i = i + 1\nprint(\"done\")\n",
        );
        assert_eq!(out, "done\n");
        assert!(
            vm.heap_section_count() <= 20,
            "buffers leaked: peak {} sections",
            vm.heap_section_count()
        );
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn statements_require_their_own_line() {
        // Several expressions on one line used to parse as separate silent statements,
        // so a stray pasted line like `derp derp derp` vanished without a diagnostic.
        let failure = crate::runner::compile("def f():\n    derp derp derp\n    print(1)\n\nf()\n")
            .err()
            .expect("garbage line must not compile");
        let rendered = format!("{:?}", failure.errors);
        assert!(
            rendered.contains("end of the statement"),
            "expected a statement-boundary error, got: {rendered}"
        );

        let failure = crate::runner::compile("let x = 1 let y = 2\nprint(x)\n")
            .err()
            .expect("two statements on one line must not compile");
        let rendered = format!("{:?}", failure.errors);
        assert!(
            rendered.contains("end of the statement"),
            "expected a statement-boundary error, got: {rendered}"
        );
    }

    #[test]
    fn type_mismatch_reports_declared_as_expected() {
        // The mismatch message once had expected and actual reversed, reporting the value's
        // type as what was expected. The declaration's type is the expectation.
        let failure = crate::runner::compile("let x: Int = \"text\"\n")
            .err()
            .expect("mismatched declaration must not compile");
        let rendered = format!("{:?}", failure.errors);
        assert!(
            rendered.contains("expected: \"Int\"") && rendered.contains("actual: \"String\""),
            "expected Int-expected/String-actual, got: {rendered}"
        );
    }

    #[test]
    fn user_errors_attribute_to_the_named_user_file() {
        // The renderer resolves each error's file through the span's source id, so an error in
        // user code names the user file. The prelude-side counterpart is pinned by
        // `prelude_spans_carry_the_prelude_source_id` (a healthy prelude produces no errors to
        // assert on directly).
        let failure = crate::runner::compile_named(
            "let x: Int = \"nope\"\n",
            "myprog.ss",
            crate::intermediate_pass1::AnalysisOptions::default(),
        )
        .err()
        .expect("type mismatch must not compile");
        let mut saw = false;
        for err in failure.errors.err_iter() {
            assert_eq!(err.span.source, crate::ast::SourceId::MAIN);
            let line = crate::runner::plain_message_in(err, &failure.sources);
            assert!(
                line.starts_with("[myprog.ss]"),
                "expected file-attributed diagnostic, got: {line}"
            );
            saw = true;
        }
        assert!(saw, "expected at least one error");
    }

    #[test]
    fn bare_expression_statements_are_checked_not_dropped() {
        // An expression statement was once silently discarded without name or
        // type checking, so `cleanup` (a typo of `cleanup()`) compiled to nothing.
        let failure = crate::runner::compile("nonexistent_variable\nprint(2)\n")
            .err()
            .expect("an undefined name in statement position must not compile");
        let rendered = format!("{:?}", failure.errors);
        assert!(
            rendered.contains("nonexistent_variable"),
            "expected an undefined-name error, got: {rendered}"
        );

        // A defined name in statement position is legal: evaluated and discarded.
        let (_, out) = run_src("let a = 7\na\nprint(a)\n");
        assert_eq!(out, "7\n");
    }

    /// A std.http echo server over scripted connections: method, path, body, and one looked-up
    /// header echoed back, served with a task per connection. `count` bounds the accept loop.
    fn http_echo_server(count: usize) -> String {
        format!(
            r#"import std.http

type Echo(Handler):
    tag: String

    def handle(self, req: Request) -> Result[Response, Error]:
        let host = req.header("Host").unwrap_or("-")
        return Ok(http_ok(req.method + " " + req.path + " " + host + " [" + req.body + "]"))

match listen(0):
    case Ok(server):
        spawn http_serve_n(server, Echo("t"), {count})
        scheduler_run()
        print("served")
    case Err(e):
        print("no network")
"#
        )
    }

    fn http_sent(vm: &VmInterpretedExecutor) -> Vec<String> {
        match vm.network() {
            Network::Virtual(net) => net
                .sent
                .iter()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .collect(),
            other => panic!("unexpected network: {other:?}"),
        }
    }

    #[test]
    fn http_serves_a_whole_request() {
        let (vm, out) = run_src_with_io(
            &http_echo_server(1),
            &[],
            0,
            &[("GET /hi HTTP/1.1\r\nHost: example\r\n\r\n", 0, 0)],
        );
        assert_eq!(out, "served\n");
        let sent = http_sent(&vm);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].starts_with("HTTP/1.1 200 OK\r\n"), "got: {}", sent[0]);
        assert!(sent[0].contains("Connection: close\r\n"), "got: {}", sent[0]);
        assert!(
            sent[0].ends_with("\r\n\r\nGET /hi example []"),
            "got: {}",
            sent[0]
        );
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn http_request_parses_identically_at_any_chunking() {
        // Criterion 2: the same request whole, split by a mid-header cap, and byte by byte must
        // produce identical responses. A POST carries a body so the Content-Length loop is
        // exercised across chunk boundaries too.
        let request = "POST /p HTTP/1.1\r\nHost: h\r\nContent-Length: 5\r\n\r\nworld";
        let mut responses = Vec::new();
        for chunk in [0usize, 7, 1] {
            let (vm, out) =
                run_src_with_io(&http_echo_server(1), &[], 0, &[(request, 0, chunk)]);
            assert_eq!(out, "served\n", "chunk size {chunk}");
            let sent = http_sent(&vm);
            assert_eq!(sent.len(), 1, "chunk size {chunk}");
            responses.push(sent[0].clone());
            assert_eq!(vm.handles().live_count(), 0);
        }
        assert_eq!(responses[0], responses[1]);
        assert_eq!(responses[0], responses[2]);
        assert!(
            responses[0].ends_with("\r\n\r\nPOST /p h [world]"),
            "got: {}",
            responses[0]
        );
    }

    #[test]
    fn http_pipelined_bytes_stay_unconsumed() {
        // The keep-alive-compatible rule: a request consumes exactly its own bytes, and whatever
        // follows stays in the reader's buffer. Observed directly on HttpReader.
        let src = r#"import std.http

def probe(conn: Connection):
    let reader = http_reader(conn)
    match reader.read_request():
        case HttpParsed(req):
            print("body [" + req.body + "]")
            print("leftover [" + reader.buffer + "]")
        case HttpRefused(resp):
            print("refused")
        case HttpClosed:
            print("closed")
    conn.close()

match listen(0):
    case Ok(server):
        match server.accept():
            case Ok(conn):
                probe(conn)
            case Err(e):
                print("accept failed")
        server.close()
    case Err(e):
        print("no network")
"#;
        let (vm, out) = run_src_with_io(
            src,
            &[],
            0,
            &[(
                "POST /a HTTP/1.1\r\nContent-Length: 3\r\n\r\nabcNEXT",
                0,
                0,
            )],
        );
        assert_eq!(out, "body [abc]\nleftover [NEXT]\n");
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn http_malformed_input_gets_refusals_not_traps() {
        // Criterion 4: each malformed shape answers its status and the server survives to serve.
        let cases: Vec<(String, &str)> = vec![
            ("BLAH\r\n\r\n".to_string(), "HTTP/1.1 400 "),
            ("GET /x HTTP/1.1\r\nno colon here\r\n\r\n".to_string(), "HTTP/1.1 400 "),
            (
                "GET /x HTTP/1.1\r\nContent-Length: abc\r\n\r\n".to_string(),
                "HTTP/1.1 400 ",
            ),
            (
                "GET /x HTTP/1.1\r\nContent-Length: 9999999\r\n\r\n".to_string(),
                "HTTP/1.1 413 ",
            ),
            (
                format!("GET /x HTTP/1.1\r\nA: {}\r\n\r\n", "a".repeat(9000)),
                "HTTP/1.1 431 ",
            ),
        ];
        for (request, expected) in &cases {
            let (vm, out) = run_src_with_io(&http_echo_server(1), &[], 0, &[(request, 0, 0)]);
            assert_eq!(out, "served\n", "request {request:?}");
            let sent = http_sent(&vm);
            assert_eq!(sent.len(), 1, "request {request:?}");
            assert!(
                sent[0].starts_with(expected),
                "request {request:?} answered: {}",
                sent[0]
            );
            assert_eq!(vm.handles().live_count(), 0);
        }
    }

    #[test]
    fn http_handler_err_becomes_500_and_serving_continues() {
        let src = r#"import std.http

type Flaky(Handler):
    tag: String

    def handle(self, req: Request) -> Result[Response, Error]:
        if req.path == "/boom":
            return Err(io_error("boom"))
        return Ok(http_ok("fine"))

match listen(0):
    case Ok(server):
        spawn http_serve_n(server, Flaky("t"), 2)
        scheduler_run()
        print("served")
    case Err(e):
        print("no network")
"#;
        let (vm, out) = run_src_with_io(
            src,
            &[],
            0,
            &[
                ("GET /boom HTTP/1.1\r\n\r\n", 0, 0),
                ("GET /ok HTTP/1.1\r\n\r\n", 0, 0),
            ],
        );
        assert_eq!(out, "served\n");
        let sent = http_sent(&vm);
        assert_eq!(sent.len(), 2);
        let all = sent.join("|");
        assert!(all.contains("HTTP/1.1 500 "), "got: {all}");
        assert!(all.contains("\r\n\r\nfine"), "got: {all}");
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn http_with_header_strips_crlf() {
        // Review finding 1: a header value built from client-controlled bytes (here the
        // reflected body) must not split the response into injected header lines.
        let src = r#"import std.http

type Reflect(Handler):
    tag: String

    def handle(self, req: Request) -> Result[Response, Error]:
        return Ok(http_ok("done").with_header("X-Echo", req.body))

match listen(0):
    case Ok(server):
        spawn http_serve_n(server, Reflect("t"), 1)
        scheduler_run()
        print("served")
    case Err(e):
        print("no network")
"#;
        let (vm, out) = run_src_with_io(
            src,
            &[],
            0,
            &[(
                "POST /r HTTP/1.1\r\nContent-Length: 16\r\n\r\na\r\nInjected: yes",
                0,
                0,
            )],
        );
        assert_eq!(out, "served\n");
        let sent = http_sent(&vm);
        assert_eq!(sent.len(), 1);
        assert!(
            sent[0].contains("X-Echo: aInjected: yes\r\n"),
            "CR and LF must be stripped: {}",
            sent[0]
        );
        assert!(
            !sent[0].contains("\r\nInjected: yes"),
            "no injected header line may exist: {}",
            sent[0]
        );
    }

    #[test]
    fn http_duplicate_content_length_is_refused() {
        // Review finding 2: conflicting lengths desynchronize body framing, so a repeated
        // content-length answers 400 instead of last-one-wins.
        let (vm, out) = run_src_with_io(
            &http_echo_server(1),
            &[],
            0,
            &[(
                "POST /p HTTP/1.1\r\nContent-Length: 3\r\nContent-Length: 5\r\n\r\nabcde",
                0,
                0,
            )],
        );
        assert_eq!(out, "served\n");
        let sent = http_sent(&vm);
        assert!(sent[0].starts_with("HTTP/1.1 400 "), "got: {}", sent[0]);
    }

    #[test]
    fn http_header_cap_is_chunk_independent() {
        // Review finding 3: the cap must accept or refuse the same request regardless of how
        // its bytes arrive. The cap counts the whole header block, terminator included.
        // Header block = "GET / HTTP/1.1\r\n" (16) + "A: " (3) + value + "\r\n\r\n" (4).
        let frame = 16 + 3 + 4;
        let at_cap = format!("GET / HTTP/1.1\r\nA: {}\r\n\r\n", "a".repeat(8192 - frame));
        let over_cap = format!("GET / HTTP/1.1\r\nA: {}\r\n\r\n", "a".repeat(8193 - frame));
        assert_eq!(at_cap.len(), 8192);
        assert_eq!(over_cap.len(), 8193);
        // Whole arrival and a coarse split both settle the boundary; byte-by-byte 8KB is left
        // to the smaller chunking-identity test since re-scanning per byte is quadratic.
        for chunk in [0usize, 4096] {
            let (vm, _) = run_src_with_io(&http_echo_server(1), &[], 0, &[(&at_cap, 0, chunk)]);
            let sent = http_sent(&vm);
            assert!(
                sent[0].starts_with("HTTP/1.1 200 "),
                "at-cap request must be accepted at chunk {chunk}: {}",
                sent[0]
            );
            let (vm, _) = run_src_with_io(&http_echo_server(1), &[], 0, &[(&over_cap, 0, chunk)]);
            let sent = http_sent(&vm);
            assert!(
                sent[0].starts_with("HTTP/1.1 431 "),
                "over-cap request must be refused at chunk {chunk}: {}",
                sent[0]
            );
        }
    }

    #[test]
    fn http_progress_messages_show_interleaving() {
        // The demo shape: a slow client holds its request while two fast ones are served, and
        // the handler's own progress prints show the fast responses landing first, with the
        // slow one visibly unfinished until the end.
        let src = r#"import std.http

type Chatty(Handler):
    tag: String

    def handle(self, req: Request) -> Result[Response, Error]:
        print("handled", req.path)
        return Ok(http_ok(req.path))

match listen(0):
    case Ok(server):
        spawn http_serve_n(server, Chatty("t"), 3)
        scheduler_run()
        print("all served")
    case Err(e):
        print("no network")
"#;
        let (vm, out) = run_src_with_io(
            src,
            &[],
            0,
            &[
                ("GET /slow HTTP/1.1\r\n\r\n", 5, 0),
                ("GET /fast1 HTTP/1.1\r\n\r\n", 0, 0),
                ("GET /fast2 HTTP/1.1\r\n\r\n", 0, 0),
            ],
        );
        // The slow request pends, so its handler runs last: both fast connections are handled
        // and answered while the slow one is still waiting on I/O. The two fast connections'
        // relative order is unspecified (scheduling is not FIFO), so only the slow-is-last
        // property is asserted.
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 4, "{out:?}");
        assert_eq!(lines[2], "handled /slow", "slow handled last: {out:?}");
        assert_eq!(lines[3], "all served");
        assert!(lines[0].starts_with("handled /fast"), "{out:?}");
        assert!(lines[1].starts_with("handled /fast"), "{out:?}");
        let sent = http_sent(&vm);
        assert!(sent[2].contains("/slow"), "slow answered last: {sent:?}");
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn http_serves_out_of_order_under_load() {
        // Criterion 5 at the http layer: the first-accepted connection pends its request three
        // reads, the second is ready, so the second's response completes first. The handler is
        // plain blocking-looking code throughout.
        let (vm, out) = run_src_with_io(
            &http_echo_server(2),
            &[],
            0,
            &[
                ("GET /slow HTTP/1.1\r\n\r\n", 3, 0),
                ("GET /fast HTTP/1.1\r\n\r\n", 0, 0),
            ],
        );
        assert_eq!(out, "served\n");
        let sent = http_sent(&vm);
        assert_eq!(sent.len(), 2);
        assert!(sent[0].contains("/fast"), "fast must finish first: {:?}", sent);
        assert!(sent[1].contains("/slow"), "slow finishes second: {:?}", sent);
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn http_serves_real_sockets_end_to_end() {
        // Criterion 6's live half: genuine HTTP bytes over a real socket. An ephemeral port is
        // reserved and released, the compiled server binds it (SO_REUSEADDR makes the rebind
        // race negligible), and a client thread speaks actual HTTP/1.1 at it.
        use std::io::{Read as _, Write as _};

        let port = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("probe bind");
            probe.local_addr().expect("probe addr").port()
        };
        let src = http_echo_server(1).replace("listen(0)", &format!("listen({port})"));

        let client = std::thread::spawn(move || {
            // The server needs a moment to bind; retry the connect briefly.
            let mut last_err = None;
            for _ in 0..50 {
                match std::net::TcpStream::connect(("127.0.0.1", port)) {
                    Ok(mut stream) => {
                        stream
                            .write_all(b"GET /real HTTP/1.1\r\nHost: e2e\r\n\r\n")
                            .expect("send");
                        let mut response = String::new();
                        stream.read_to_string(&mut response).expect("recv");
                        return response;
                    }
                    Err(e) => {
                        last_err = Some(e);
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                }
            }
            panic!("could not connect: {last_err:?}");
        });

        let pre = preprocess_indentation(&src).expect("preprocess");
        let tokens: Vec<_> = lex(&pre.transformed)
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let mut stream = TokenStream::new(tokens);
        let (ast, parse_errors) = parse_program(&mut stream);
        assert!(parse_errors.is_empty(), "parse errors: {parse_errors:?}");
        let mut test_sources = crate::source_map::SourceMap::new();
        let ast = match crate::modules::resolve_imports(&ast, &mut test_sources) {
            Ok(mut included) => {
                included.extend(ast);
                included
            }
            Err(errors) => panic!("import resolution failed: {errors:?}"),
        };
        let ctx = analyze_ast_with_opts(&ast, AnalysisOptions::default());
        assert!(!ctx.errors().is_fatal(), "compile errors: {:?}", ctx.errors());
        let main = ctx.main_function();
        let funcs = ctx.functions().to_vec();
        let (decoded, constants, metas) = lower_program(&main, &funcs).expect("lower_program");
        let bytes: Vec<u8> = decoded.iter().flat_map(DecodedInstruction::encode).collect();

        let mut vm = VmInterpretedExecutor::new(None);
        vm.set_output(OutputSink::Buffer(Vec::new()));
        vm.set_network(Network::real().expect("real network"));
        vm.set_constants(constants);
        vm.set_functions(metas);
        vm.set_descriptors(ctx.descriptors());
        vm.preprocess_bytecode(&bytes).expect("preprocess bytecode");
        vm.execute_processeded_bytecode().expect("execute");

        let response = client.join().expect("client thread");
        assert!(
            response.starts_with("HTTP/1.1 200 OK\r\n"),
            "got: {response}"
        );
        assert!(response.contains("Connection: close\r\n"), "got: {response}");
        assert!(
            response.ends_with("\r\n\r\nGET /real e2e []"),
            "got: {response}"
        );
        let out = String::from_utf8(vm.take_output()).expect("utf8");
        assert_eq!(out, "served\n");
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn spawn_instantiates_generic_task_bodies() {
        // The per-connection task of a generic server loop is generic over its handler, so spawn
        // must instantiate templates the way call sites do: directly, and from inside another
        // generic's monomorphized body (the bound method must still dispatch correctly).
        let (vm, out) = run_src(
            "protocol Greeter:\n    def greet(self) -> String\n\ntype Loud(Greeter):\n    tag: String\n\n    def greet(self) -> String:\n        return self.tag + \"!\"\n\ndef task_body[G: Greeter](g: G, n: Int):\n    print(g.greet(), n)\n\ndef launch[G: Greeter](g: G):\n    spawn task_body(g, 7)\n\nlet l = Loud(\"hi\")\nspawn task_body(l, 1)\nlaunch(l)\nscheduler_run()\nprint(\"done\")\n",
        );
        assert_eq!(out, "hi! 1\nhi! 7\ndone\n");
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn task_parks_at_pending_io_and_another_runs() {
        // The colorless seam under a scheduler: the reader's read pends, so it parks and the
        // compute task finishes first, then the reader resumes with its data. Same source, no
        // callbacks, no state machine.
        let (vm, out) = run_src_with_files_pending(
            "def reader():\n    print(\"reader: start\")\n    let content = read_file(\"f.txt\").unwrap_or(\"?\")\n    print(\"reader:\", content)\n\ndef counter():\n    print(\"counter: done\")\n\nspawn reader()\nspawn counter()\nscheduler_run()\nprint(\"main: done\")\n",
            &[("f.txt", "data")],
            1,
        );
        assert_eq!(
            out,
            "reader: start\ncounter: done\nreader: data\nmain: done\n"
        );
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn multi_pend_read_completes_by_readvancing() {
        // A read that pends more than once progresses only through repeated advancing, never
        // through the (absent) poller. Poll used to give up after one advance round when the
        // backend could not wait, stranding completable ops: found by the adversarial review.
        // Both the poll-one seam and the scheduler path must drain multi-pend scripts.
        let (vm, out) = run_src_with_files_pending(
            "print(read_file(\"f.txt\").unwrap_or(\"?\"))\n",
            &[("f.txt", "thrice")],
            3,
        );
        assert_eq!(out, "thrice\n");
        assert_eq!(vm.handles().live_count(), 0);

        let (vm2, out2) = run_src_with_files_pending(
            "def reader():\n    let content = read_file(\"f.txt\").unwrap_or(\"?\")\n    print(\"got\", content)\n\nspawn reader()\nscheduler_run()\nprint(\"done\")\n",
            &[("f.txt", "thrice")],
            3,
        );
        assert_eq!(out2, "got thrice\ndone\n");
        assert_eq!(vm2.handles().live_count(), 0);
    }

    #[test]
    fn spawned_tasks_leave_heap_and_handles_clean() {
        // Two waves of thirty tasks, each owning a reference argument. Thirty tasks queued
        // up-front legitimately hold thirty live arguments at once, so the peak section count is
        // real, but the second wave must reuse the first wave's slots: growth across waves is the
        // leak signal (`heap_section_count` measures peak slots, freed ones included).
        let (vm, out) = run_src(
            "def eat(s: String):\n    let local = s + \"!\"\n\ndef wave():\n    let i = 0\n    while i < 30:\n        spawn eat(\"x\" + str(i))\n        i = i + 1\n    scheduler_run()\n\nwave()\nlet peak = 0\nwave()\nprint(\"done\")\n",
        );
        assert_eq!(out, "done\n");
        assert!(
            vm.heap_section_count() <= 75,
            "expected the second wave to reuse the first wave's slots, peak {} sections",
            vm.heap_section_count()
        );
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn green_thread_server_serves_out_of_order() {
        // The acceptance payoff: the spawn-per-connection server passes the same out-of-order
        // proof as the hand-written event loop, with `serve` written as plain blocking-looking
        // code. Connection A is accepted first but pends its request; B is ready and finishes
        // first, shown by the sent log.
        let src = r#"
def serve(conn: Connection):
    match conn.read(4096):
        case Ok(request):
            let parts = split(request, " ")
            let path = "?"
            if len(parts) >= 2:
                path = parts[1]
            conn.write("served " + path)
        case Err(e):
            print("read failed")
    conn.close()

def acceptor(server: Listener, count: Int):
    let served = 0
    while served < count:
        match server.accept():
            case Ok(conn):
                spawn serve(conn)
                served = served + 1
            case Err(e):
                served = count
    server.close()

match listen(0):
    case Ok(server):
        spawn acceptor(server, 2)
        scheduler_run()
        print("all served")
    case Err(e):
        print("no network")
"#;
        let (vm, out) = run_src_with_io(
            src,
            &[],
            0,
            &[("GET /slow HTTP/1.0\r\n\r\n", 3, 0), ("GET /fast HTTP/1.0\r\n\r\n", 0, 0)],
        );
        assert_eq!(out, "all served\n");
        match vm.network() {
            Network::Virtual(net) => {
                assert_eq!(net.sent.len(), 2);
                assert_eq!(String::from_utf8_lossy(&net.sent[0]), "served /fast");
                assert_eq!(String::from_utf8_lossy(&net.sent[1]), "served /slow");
            }
            other => panic!("unexpected network: {other:?}"),
        }
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn poll_all_event_loop_serves_out_of_order() {
        // The reactor proof, scripted: connection A is accepted first but its request pends three
        // reads; connection B is ready immediately. A poll-all event loop (a trimmed
        // examples/poll_server.ss) must finish B before A, shown by the order of the network
        // capability's sent log. A serial blocking server would deadlock-order this A first.
        let src = r#"
def response_for(request: String) -> String:
    let parts = split(request, " ")
    let path = "?"
    if len(parts) >= 2:
        path = parts[1]
    return "served " + path

def start_send(conn: Int, resp: String, ops: List[Int], kinds: List[Int], conns: List[Int]) -> Int:
    let n = __tcp_send(conn, resp)
    if __status() == 0:
        __tcp_close(conn)
        return 1
    return 0

def start_read(conn: Int, ops: List[Int], kinds: List[Int], conns: List[Int]) -> Int:
    let data = __tcp_recv(conn, 4096)
    let s = __status()
    if s == 0:
        return start_send(conn, response_for(data), ops, kinds, conns)
    if s == 1:
        push(ops, __last_op())
        push(kinds, 1)
        push(conns, conn)
        return 0
    __tcp_close(conn)
    return 1

let want = 2
let listener = __tcp_listen(0)
let ops: List[Int] = list()
let kinds: List[Int] = list()
let conns: List[Int] = list()
let served = 0
let accepted = 0
while served < want:
    if accepted < want:
        let c = __tcp_accept(listener)
        if __status() == 0:
            accepted = accepted + 1
            served = served + start_read(c, ops, kinds, conns)
        continue
    if len(ops) == 0:
        served = want
        continue
    let idx = __poll(ops, 0 - 1)
    if __status() != 0:
        served = want
    else:
        let op = ops[idx]
        let kind = kinds[idx]
        let who = conns[idx]
        let last = len(ops) - 1
        set(ops, idx, ops[last])
        set(kinds, idx, kinds[last])
        set(conns, idx, conns[last])
        pop(ops)
        pop(kinds)
        pop(conns)
        let data = __op_result_str(op)
        if __status() == 0:
            served = served + start_send(who, response_for(data), ops, kinds, conns)
        else:
            __tcp_close(who)
            served = served + 1
__tcp_close(listener)
print("served", served)
"#;
        let (vm, out) = run_src_with_io(
            src,
            &[],
            0,
            &[("GET /slow HTTP/1.0\r\n\r\n", 3, 0), ("GET /fast HTTP/1.0\r\n\r\n", 0, 0)],
        );
        assert_eq!(out, "served 2\n");
        match vm.network() {
            Network::Virtual(net) => {
                assert_eq!(net.sent.len(), 2);
                let first = String::from_utf8_lossy(&net.sent[0]);
                let second = String::from_utf8_lossy(&net.sent[1]);
                assert_eq!(first, "served /fast", "the ready connection finishes first");
                assert_eq!(second, "served /slow");
            }
            other => panic!("unexpected network: {other:?}"),
        }
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn tcp_denied_network_fails_recoverably() {
        // The default capability refuses to listen, and the wrapper maps that to an error value.
        let (_, out) = run_src(
            "match listen(80):\n    case Ok(server):\n        print(\"bound\")\n    case Err(e):\n        print(\"denied\")\n",
        );
        assert_eq!(out, "denied\n");
    }

    #[test]
    fn string_escape_sequences_decode() {
        // HTTP needs real CRLF: escapes decode at parse time, and an unknown escape stays as
        // written rather than disappearing.
        let (_, out) = run_src("print(len(\"a\\r\\nb\"))\nprint(len(\"\\\\\"))\nprint(len(\"\\q\"))\n");
        assert_eq!(out, "4\n1\n2\n");
    }

    #[test]
    fn pending_read_completes_through_op_path() {
        // The full completion contract, end to end: the scripted backend pends every read once, so
        // File.read takes the Pending branch (materialize the op via __last_op, park in __poll,
        // fetch with __op_result_str), and read_file still returns the whole contents. This is the
        // path a real async backend will take, exercised years before one exists.
        let (vm, out) = run_src_with_files_pending(
            "print(read_file(\"f.txt\").unwrap_or(\"?\"))\n",
            &[("f.txt", "pended contents")],
            1,
        );
        assert_eq!(out, "pended contents\n");
        assert_eq!(vm.handles().live_count(), 0, "ops and files all consumed");
    }

    #[test]
    fn op_fetch_misuse_is_recoverable() {
        // Fetching a file handle as an op, polling a file handle, and double-fetching all fail as
        // status errors, never traps.
        let (_, out) = run_src_with_files(
            "let h = __file_open(\"f.txt\", 0)\nlet bogus = __op_result_str(h)\nprint(__status())\nlet ops: List[Int] = list()\npush(ops, h)\nlet idx = __poll(ops, 0)\nprint(__status())\n__file_close(h)\n",
            &[("f.txt", "x")],
        );
        assert_eq!(out, "4\n4\n");
    }

    #[test]
    fn repeated_file_reads_do_not_leak() {
        // Every iteration opens, reads, and closes. The heap stays bounded and no handles survive.
        let (vm, _) = run_src_with_files(
            "let i = 0\nwhile i < 50:\n    let r = read_file(\"f.txt\")\n    i = i + 1\nprint(\"done\")\n",
            &[("f.txt", "abc")],
        );
        assert!(
            vm.heap_section_count() <= 10,
            "expected read results freed, heap grew to {} sections",
            vm.heap_section_count()
        );
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn user_intrinsic_binding_lowers_to_builtin() {
        // A user-declared `@intrinsic.builtin` binds a fresh name to an existing intrinsic symbol
        // and calls lower straight to the builtin, proving the prelude's own declarations use a
        // generic mechanism rather than compiler-special names.
        let (_, out) = run_src(
            "@intrinsic.builtin(\"byte_at\")\ndef first_byte(s: String, i: Int) -> Int:\n    ...\n\nprint(first_byte(\"A\", 0))\n",
        );
        assert_eq!(out, "65\n");
    }

    #[test]
    fn string_reassign_reads_its_own_old_value() {
        // `s = s + t` (and `s = t + s`) must copy the old bytes before the fresh allocation lands
        // in `s`'s register. Lowering the concat straight into the target used to clobber the
        // aliased operand, printing NUL bytes in place of the old string's content.
        let (_, out) = run_src("let s = \"ab\" + \"cd\"\ns = s + \"XY\"\ns = \"<\" + s\nprint(s)\n");
        assert_eq!(out, "<abcdXY\n");
    }

    #[test]
    fn string_reassign_accumulates_in_loop() {
        // Every iteration rebuilds `s` from itself, so each must both read the old value
        // correctly and release it, keeping the heap bounded.
        let (vm, out) = run_src(
            "let s = \"x\"\nlet i = 0\nwhile i < 50:\n    s = s + \"y\"\n    i = i + 1\nprint(len(s))\n",
        );
        assert_eq!(out, "51\n");
        assert!(
            vm.heap_section_count() <= 6,
            "expected replaced strings freed, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn rc_releases_reassigned_list() {
        // Reassigning a collection variable must release the previous collection like any other
        // reference, so the 50 replaced lists are freed rather than leaked.
        let (vm, _) = run_src(
            "let xs: List[Int] = list()\nlet i = 0\nwhile i < 50:\n    xs = list()\n    push(xs, i)\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 8,
            "expected replaced lists freed, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn rc_recursively_frees_nested_structs() {
        // Each iteration builds an Outer holding an Inner, then drops Outer. Recursive release
        // must free the Inner too, so the heap stays small instead of leaking 50 Inners.
        let (vm, _) = run_src(
            "type Inner:\n    v: Int\n\ntype Outer:\n    inner: Inner\n\nlet i = 0\nwhile i < 50:\n    let o = Outer(Inner(i))\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 6,
            "expected recursive free, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn rc_releases_reassigned_variable() {
        // Reassigning a reference variable each iteration must release its previous value, so the
        // 50 replaced boxes are freed rather than leaked.
        let (vm, _) = run_src(
            "type Box:\n    v: Int\n\nlet p = Box(0)\nlet i = 0\nwhile i < 50:\n    p = Box(i)\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 8,
            "expected reassigned values freed, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn rc_releases_overwritten_field() {
        // Reassigning a reference field each iteration must release the previous value, so the
        // 50 replaced Inners are freed rather than leaked.
        let (vm, _) = run_src(
            "type Inner:\n    v: Int\n\ntype Outer:\n    inner: Inner\n\nlet o = Outer(Inner(0))\nlet i = 0\nwhile i < 50:\n    o.inner = Inner(i)\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 8,
            "expected overwritten fields freed, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn nested_field_access_and_assign() {
        let (_, out) = run_src(
            "type Inner:\n    v: Int\n\ntype Outer:\n    inner: Inner\n\nlet o = Outer(Inner(5))\nprint(o.inner.v)\no.inner.v = o.inner.v + 1\nprint(o.inner.v)\n",
        );
        assert_eq!(out, "5\n6\n");
    }

    #[test]
    fn struct_construct_access_assign() {
        let (_, out) = run_src(
            "type Point:\n    x: Int\n    y: Int\n\nlet p = Point(3, 4)\nprint(p.x)\nprint(p.y)\np.x = p.x + p.y\nprint(p.x)\n",
        );
        assert_eq!(out, "3\n4\n7\n");
    }

    #[test]
    fn read_int_is_not_folded_and_drives_runtime_arithmetic() {
        // read_int comes from input, so it cannot be constant folded: the addition runs at runtime.
        let (_, out) = run_src_with_input("let x = read_int()\nprint(x + 1)\n", "41\n");
        assert_eq!(out, "42\n");
    }

    #[test]
    fn read_line_returns_a_printable_string() {
        let (_, out) = run_src_with_input("let s = read_line()\nprint(s)\n", "hello\n");
        assert_eq!(out, "hello\n");
    }

    #[test]
    fn list_build_push_index_len() {
        let (_, out) = run_src(
            "let xs = list([1, 2, 3])\nprint(len(xs))\npush(xs, 4)\npush(xs, 5)\nprint(len(xs))\nprint(xs[0])\nprint(xs[4])\n",
        );
        assert_eq!(out, "3\n5\n1\n5\n");
    }

    #[test]
    fn list_of_strings_grows() {
        let (_, out) = run_src(
            "let xs = list([\"a\"])\npush(xs, \"b\")\npush(xs, \"c\")\nprint(xs[0])\nprint(xs[2])\nprint(len(xs))\n",
        );
        assert_eq!(out, "a\nc\n3\n");
    }

    #[test]
    fn list_from_named_array_does_not_alias_it() {
        // `list(arr)` once shared the source array as the list's backing, so growing
        // the list freed the still-live array. Now the list clones a uniquely-owned backing, so
        // the source array survives a grow intact, for both value and reference elements.
        let (vm, out) = run_src(
            "let a = [1, 2, 3]\nlet xs = list(a)\npush(xs, 4)\nlet s = \"AAAAAAAA\" + \"BBBBBBBB\"\nprint(a[0], a[1], a[2])\nprint(len(xs), xs[3])\n",
        );
        assert_eq!(out, "1 2 3\n4 4\n");
        assert_eq!(vm.handles().live_count(), 0);

        let (vm2, out2) = run_src(
            "let a = [\"aa\", \"bb\"]\nlet xs = list(a)\npush(xs, \"cc\")\nprint(a[0], a[1])\nprint(xs[0], xs[2], len(xs))\n",
        );
        assert_eq!(out2, "aa bb\naa cc 3\n");
        assert_eq!(vm2.handles().live_count(), 0);
    }

    #[test]
    fn list_from_array_of_references_does_not_leak() {
        // The clone retains reference elements, so the source array and the list each release
        // their own count exactly once. Repeated construct-and-drop keeps the heap flat.
        let (vm, out) = run_src(
            "type Box:\n    v: Int\n\nlet i = 0\nwhile i < 50:\n    let a = [Box(i), Box(i)]\n    let xs = list(a)\n    push(xs, Box(i))\n    i = i + 1\nprint(\"done\")\n",
        );
        assert_eq!(out, "done\n");
        assert!(
            vm.heap_section_count() <= 40,
            "list(arr) clone leaked, peak {} sections",
            vm.heap_section_count()
        );
        assert_eq!(vm.handles().live_count(), 0);
    }

    #[test]
    fn early_return_with_ref_params_keeps_params_live() {
        // Regression for a fixed bug: the early-return branch drops both reference params, and the
        // linear register allocator used to free those registers for the fall-through path where the
        // params are still live, clobbering them. A register is now freed only at a variable's final
        // Drop, so the fall-through path still reads the correct params.
        let (_, out) = run_src(
            "def m(s: String, p: String) -> Int:\n    if len(s) > 100:\n        return 1\n    return len(s) + len(p)\n\nprint(m(\"hi\", \"yo\"))\n",
        );
        assert_eq!(out, "4\n");
    }

    #[test]
    fn complex_fn_does_not_leak_iterators_elsewhere() {
        // Regression for a fixed bug: a complex (even uncalled) function used to push the whole
        // program's variable count over the register threshold, so every function allocated a
        // never-freed spill table. The spill decision is now per function, so unrelated iterators
        // are freed and the heap stays flat.
        let (vm, _) = run_src(
            "def parse(s: String) -> Int:\n    let result = 0\n    let i = 0\n    while i < len(s):\n        let b = byte_at(s, i)\n        if b > 47:\n            if b < 58:\n                result = result * 10 + b - 48\n        i = i + 1\n    return result\n\nlet n = 0\nwhile n < 30:\n    for i in range(3):\n        n = n + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 8,
            "iterators leaked, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn string_byte_at_and_substring() {
        let (_, out) = run_src(
            "let s = \"hello world\"\nprint(byte_at(s, 0))\nprint(substring(s, 0, 5))\nprint(substring(s, 6, 11))\n",
        );
        assert_eq!(out, "104\nhello\nworld\n");
    }

    #[test]
    fn comparison_operators() {
        let (_, out) = run_src(
            "print(3 >= 3)\nprint(3 >= 4)\nprint(2 <= 2)\nprint(3 <= 2)\nprint(1 != 2)\nprint(2 != 2)\n",
        );
        assert_eq!(out, "true\nfalse\ntrue\nfalse\ntrue\nfalse\n");
    }

    #[test]
    fn logical_and_or() {
        let (_, out) = run_src(
            "let b = 5\nprint(b > 3 and b < 10)\nprint(b > 3 and b < 4)\nprint(b < 3 or b > 4)\nprint(b < 3 or b > 9)\n",
        );
        assert_eq!(out, "true\nfalse\ntrue\nfalse\n");
    }

    #[test]
    fn map_set_get_update_has_len() {
        let (_, out) = run_src(
            "let m: Map[String, Int] = map()\nset(m, \"a\", 1)\nset(m, \"b\", 2)\nset(m, \"a\", 10)\nprint(len(m))\nprint(m[\"a\"])\nprint(m[\"b\"])\nif has(m, \"a\"):\n    print(\"yes\")\nif has(m, \"z\"):\n    print(\"no\")\nprint(\"end\")\n",
        );
        assert_eq!(out, "2\n10\n2\nyes\nend\n");
    }

    #[test]
    fn map_of_strings_updates_value() {
        let (_, out) = run_src(
            "let m: Map[String, String] = map()\nset(m, \"k\", \"first\")\nset(m, \"k\", \"second\")\nprint(m[\"k\"])\nprint(len(m))\n",
        );
        assert_eq!(out, "second\n1\n");
    }

    #[test]
    fn map_grows_past_initial_capacity() {
        // Insert more entries than the initial table holds, forcing a rehash, then read them back.
        let (_, out) = run_src(
            "let m: Map[String, Int] = map()\nlet i = 0\nwhile i < 30:\n    set(m, int_to_str(i), i)\n    i = i + 1\nprint(len(m))\nprint(m[\"7\"])\nprint(m[\"29\"])\n",
        );
        assert_eq!(out, "30\n7\n29\n");
    }

    #[test]
    fn map_of_references_does_not_leak() {
        // Each iteration builds a map whose keys and values are both references, then drops it.
        // `heap_section_count` is the peak simultaneous section usage, so a real leak accumulates and
        // grows it with iteration count while a correct release keeps it flat. Four entries keep the
        // peak small so the bound is tight. (Growth's transient double-backing is exercised by
        // map_grows_past_initial_capacity.)
        let (vm, _) = run_src_no_opt(
            "let n = 0\nwhile n < 40:\n    let m: Map[String, String] = map()\n    set(m, \"a\", \"1\")\n    set(m, \"b\", \"2\")\n    set(m, \"c\", \"3\")\n    set(m, \"d\", \"4\")\n    n = n + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 12,
            "expected maps and their keys/values freed, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn let_type_annotation_on_scalar() {
        let (_, out) = run_src("let x: Int = 5\nlet y: String = \"hi\"\nprint(x)\nprint(y)\n");
        assert_eq!(out, "5\nhi\n");
    }

    #[test]
    fn empty_list_from_annotation() {
        // `list()` with no argument takes its element type from the annotation, then grows by push.
        let (_, out) = run_src(
            "let xs: List[Int] = list()\npush(xs, 1)\npush(xs, 2)\npush(xs, 3)\nprint(len(xs))\nlet s = 0\nfor v in xs:\n    s = s + v\nprint(s)\n",
        );
        assert_eq!(out, "3\n6\n");
    }

    #[test]
    fn empty_list_of_references_does_not_leak() {
        let (vm, _) = run_src_no_opt(
            "let i = 0\nwhile i < 50:\n    let xs: List[String] = list()\n    push(xs, \"x\")\n    push(xs, \"y\")\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 8,
            "expected empty lists and elements freed, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn list_pop_and_set() {
        let (_, out) = run_src(
            "let xs = list([1, 2, 3])\nset(xs, 0, 10)\nprint(xs[0])\nlet last = pop(xs)\nprint(last)\nprint(len(xs))\n",
        );
        assert_eq!(out, "10\n3\n2\n");
    }

    #[test]
    fn list_pop_and_set_on_references_do_not_leak() {
        // set releases the old element and retains the new; pop transfers ownership. Repeating with
        // string elements keeps the heap bounded, so neither leaks nor double-frees.
        let (vm, _) = run_src_no_opt(
            "let i = 0\nwhile i < 50:\n    let xs = list([\"a\", \"b\"])\n    set(xs, 0, \"c\")\n    let top = pop(xs)\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 8,
            "expected balanced counts, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn list_of_references_does_not_leak() {
        // Each iteration builds a list of boxes and pushes more (forcing the backing to grow), then
        // drops the list. Freeing must release the backing and its elements, keeping the heap small.
        let (vm, _) = run_src(
            "type Box:\n    v: Int\n\nlet i = 0\nwhile i < 50:\n    let xs = list([Box(i)])\n    push(xs, Box(i))\n    push(xs, Box(i))\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 10,
            "expected list and elements freed, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn array_literal_index_and_len() {
        let (_, out) = run_src(
            "let xs = [10, 20, 30]\nprint(len(xs))\nprint(xs[0])\nprint(xs[2])\n",
        );
        assert_eq!(out, "3\n10\n30\n");
    }

    #[test]
    fn array_of_strings_indexes() {
        let (_, out) = run_src("let names = [\"a\", \"b\", \"c\"]\nprint(names[1])\n");
        assert_eq!(out, "b\n");
    }

    #[test]
    fn array_of_references_does_not_leak() {
        // Each iteration builds an array of two boxes, then drops it. Recursive release must trace
        // and free the elements, so the heap stays small instead of leaking 100 boxes.
        let (vm, _) = run_src(
            "type Box:\n    v: Int\n\nlet i = 0\nwhile i < 50:\n    let xs = [Box(i), Box(i)]\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 8,
            "expected elements freed, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn overload_by_arity() {
        // The prelude's range has range(n) and range(start, stop); both resolve by argument count.
        let (_, out) = run_src(
            "for i in range(3):\n    print(i)\nfor j in range(5, 7):\n    print(j)\n",
        );
        assert_eq!(out, "0\n1\n2\n5\n6\n");
    }

    #[test]
    fn range_with_start_after_stop_is_empty() {
        // range(5, 2) yields nothing rather than counting down or misbehaving (has_next is cur<stop).
        let (_, out) = run_src("print(1)\nfor i in range(5, 2):\n    print(i)\nprint(2)\n");
        assert_eq!(out, "1\n2\n");
    }

    #[test]
    fn overload_by_argument_type() {
        let (_, out) = run_src(
            "def label(x: Int) -> String:\n    return \"int\"\n\ndef label(x: Bool) -> String:\n    return \"bool\"\n\nprint(label(5))\nprint(label(1 < 2))\n",
        );
        assert_eq!(out, "int\nbool\n");
    }

    #[test]
    fn concrete_overload_specializes_generic() {
        // A concrete overload is preferred over a generic of the same name (most-specific wins);
        // other argument types fall back to the generic.
        let (_, out) = run_src(
            "def kind(x: Int) -> Int:\n    return 1\n\ndef kind[T](x: T) -> Int:\n    return 0\n\nprint(kind(5))\nprint(kind(1 < 2))\n",
        );
        assert_eq!(out, "1\n0\n");
    }

    #[test]
    fn for_loop_over_range() {
        let (_, out) = run_src("for i in range(4):\n    print(i)\n");
        assert_eq!(out, "0\n1\n2\n3\n");
    }

    #[test]
    fn for_loop_accumulates_and_continues() {
        // A for-loop followed by more code: the iterator is freed once (no double-free), and the
        // accumulator from the surrounding scope is correct.
        let (_, out) = run_src(
            "let total = 0\nfor j in range(5):\n    total = total + j\nprint(total)\nprint(\"done\")\n",
        );
        assert_eq!(out, "10\ndone\n");
    }

    #[test]
    fn for_loops_do_not_leak_iterators() {
        // Each loop allocates a Range iterator that must be freed at the loop's end, so repeating in
        // an outer loop keeps the heap flat.
        let (vm, _) = run_src(
            "let n = 0\nwhile n < 30:\n    for i in range(3):\n        n = n + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 6,
            "expected iterators freed, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn for_loop_over_array() {
        let (_, out) = run_src(
            "let arr = [10, 20, 30]\nlet s = 0\nfor x in arr:\n    s = s + x\nprint(s)\n",
        );
        assert_eq!(out, "60\n");
    }

    #[test]
    fn for_loop_over_array_literal() {
        // The iterable is an inline literal rather than a variable, so its type is resolved by the
        // speculative probe, not a scope lookup.
        let (_, out) = run_src("let s = 0\nfor x in [1, 2, 3, 4]:\n    s = s + x\nprint(s)\n");
        assert_eq!(out, "10\n");
    }

    #[test]
    fn for_loop_over_list() {
        let (_, out) = run_src(
            "let xs = list([1, 2, 3])\npush(xs, 4)\npush(xs, 5)\nlet t = 0\nfor v in xs:\n    t = t + v\nprint(t)\n",
        );
        assert_eq!(out, "15\n");
    }

    #[test]
    fn for_loop_over_list_of_strings() {
        let (_, out) = run_src(
            "let words = list([\"a\", \"b\"])\npush(words, \"c\")\nfor w in words:\n    print(w)\n",
        );
        assert_eq!(out, "a\nb\nc\n");
    }

    #[test]
    fn nested_for_over_arrays() {
        let (_, out) = run_src(
            "let grid = 0\nfor a in [1, 2]:\n    for b in [10, 20, 30]:\n        grid = grid + a * b\nprint(grid)\n",
        );
        assert_eq!(out, "180\n");
    }

    #[test]
    fn for_over_collections_do_not_leak() {
        // Each iteration builds a list and an array and iterates both. Repeating keeps the heap flat,
        // so the backing storage and its reference elements are freed at the end of every pass.
        let (vm, _) = run_src(
            "let n = 0\nwhile n < 30:\n    let xs = list([\"a\", \"b\"])\n    push(xs, \"c\")\n    for w in xs:\n        n = n + 1\n    for k in [1, 2, 3]:\n        n = n + 0\n",
        );
        assert!(
            vm.heap_section_count() <= 8,
            "expected collections freed, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn for_over_array_of_user_type_dispatches_methods() {
        // Iteration goes through ArrayIter[Point], so the loop variable is typed Point and its method
        // resolves. This is what the generic-iterator path buys over the old index desugar.
        let (_, out) = run_src(
            "type Point:\n    x: Int\n    y: Int\n\n    def sum(self) -> Int:\n        return self.x + self.y\n\nlet pts = [Point(1, 2), Point(3, 4)]\nlet t = 0\nfor p in pts:\n    t = t + p.sum()\nprint(t)\n",
        );
        assert_eq!(out, "10\n");
    }

    #[test]
    fn for_over_list_of_strings_keeps_element_type() {
        // The element type flows through ListIter[String].next() -> String, so string elements print
        // as strings rather than being mistyped.
        let (_, out) = run_src(
            "let words = list([\"a\", \"bb\"])\npush(words, \"ccc\")\nfor w in words:\n    print(w)\n",
        );
        assert_eq!(out, "a\nbb\nccc\n");
    }

    #[test]
    fn assign_variable_carries_type() {
        // Aliasing a list into another variable carries its type, so indexing and iteration work
        // through the alias.
        let (_, out) = run_src(
            "let xs = list([7, 8, 9])\nlet ys = xs\nlet t = 0\nfor v in ys:\n    t = t + v\nprint(t)\nprint(ys[1])\n",
        );
        assert_eq!(out, "24\n8\n");
    }

    #[test]
    fn if_on_bare_bool_variable() {
        // A bare boolean condition (variable or parameter) must branch on its own value, not on an
        // unassigned temporary.
        let (_, out) = run_src(
            "let flag = 1 < 2\nif flag:\n    print(1)\nlet f2 = 2 < 1\nif f2:\n    print(2)\nprint(3)\n",
        );
        assert_eq!(out, "1\n3\n");
    }

    #[test]
    fn if_on_bool_parameter() {
        let (_, out) = run_src(
            "def pick(flag: Bool) -> Int:\n    if flag:\n        return 1\n    return 0\n\nprint(pick(1 < 2))\nprint(pick(2 < 1))\n",
        );
        assert_eq!(out, "1\n0\n");
    }

    #[test]
    fn generic_identity_over_two_types() {
        // One template, two monomorphized instances inferred from the argument types.
        let (_, out) = run_src(
            "def id[T](x: T) -> T:\n    return x\n\nprint(id(5))\nprint(id(1 < 2))\n",
        );
        assert_eq!(out, "5\ntrue\n");
    }

    #[test]
    fn generic_selects_second_argument() {
        let (_, out) = run_src(
            "def second[T](a: T, b: T) -> T:\n    return b\n\nprint(second(10, 20))\n",
        );
        assert_eq!(out, "20\n");
    }

    #[test]
    fn generic_bounded_calls_protocol_method() {
        let (_, out) = run_src(
            "protocol Named:\n    def name(self) -> String\n\ntype Dog(Named):\n    id: Int\n\n    def name(self) -> String:\n        return \"dog\"\n\ndef announce[T: Named](x: T) -> String:\n    return x.name()\n\nprint(announce(Dog(7)))\n",
        );
        assert_eq!(out, "dog\n");
    }

    #[test]
    fn generic_over_struct_does_not_leak() {
        // The Box instance of `ignore` drops its reference parameter on return (it is not returned),
        // balancing the call-site retain, so the boxes are freed.
        let (vm, _) = run_src(
            "type Box:\n    v: Int\n\ndef ignore[T](x: T) -> Int:\n    return 0\n\nlet i = 0\nwhile i < 50:\n    let r = ignore(Box(i))\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 4,
            "expected no leak, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn generic_type_two_instances_with_method() {
        // One `type Box[T]` template, two monomorphized instances inferred from construction, each
        // dispatching its own `get`.
        let (_, out) = run_src(
            "type Box[T]:\n    value: T\n\n    def get(self) -> T:\n        return self.value\n\nprint(Box(42).get())\nprint(Box(\"hi\").get())\n",
        );
        assert_eq!(out, "42\nhi\n");
    }

    #[test]
    fn generic_type_field_access() {
        let (_, out) = run_src(
            "type Box[T]:\n    value: T\n\nlet b = Box(7)\nprint(b.value)\n",
        );
        assert_eq!(out, "7\n");
    }

    #[test]
    fn generic_type_with_reference_element_does_not_leak() {
        // A Box holding a string must free it when the box is dropped, so repeating keeps the heap
        // bounded.
        let (vm, _) = run_src(
            "type Box[T]:\n    value: T\n\nlet n = 0\nwhile n < 40:\n    let b = Box(\"payload\")\n    n = n + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 4,
            "expected boxes freed, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn delete_finalizer_runs_on_free() {
        // Each resource is dropped at the loop body's scope end. Conforming to Delete runs
        // `delete` as the finalizer before the object is reclaimed, and the heap still returns to
        // baseline.
        let (vm, out) = run_src(
            "type Res(Delete):\n    id: Int\n\n    def delete(self):\n        print(\"closing\")\n\nlet i = 0\nwhile i < 3:\n    let f = Res(i)\n    i = i + 1\n",
        );
        assert_eq!(out, "closing\nclosing\nclosing\n");
        assert!(
            vm.heap_section_count() <= 4,
            "expected no leak, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn protocol_conformance_and_method_call() {
        let (_, out) = run_src(
            "protocol Shape:\n    def area(self) -> Int\n\ntype Circle(Shape):\n    r: Int\n\n    def area(self) -> Int:\n        return self.r * self.r\n\nlet c = Circle(3)\nprint(c.area())\n",
        );
        assert_eq!(out, "9\n");
    }

    #[test]
    fn extend_adds_inherent_method() {
        let (_, out) = run_src(
            "type Point:\n    x: Int\n    y: Int\n\nextend Point:\n    def sum(self) -> Int:\n        return self.x + self.y\n\nlet p = Point(3, 4)\nprint(p.sum())\n",
        );
        assert_eq!(out, "7\n");
    }

    #[test]
    fn extend_adds_protocol_conformance() {
        let (_, out) = run_src(
            "protocol Summable:\n    def total(self) -> Int\n\ntype Pair:\n    a: Int\n    b: Int\n\nextend Pair(Summable):\n    def total(self) -> Int:\n        return self.a + self.b\n\nlet p = Pair(10, 5)\nprint(p.total())\n",
        );
        assert_eq!(out, "15\n");
    }

    #[test]
    fn method_overload_by_arity() {
        let (_, out) = run_src(
            "type Calc:\n    base: Int\n\n    def add(self, x: Int) -> Int:\n        return self.base + x\n\n    def add(self, x: Int, y: Int) -> Int:\n        return self.base + x + y\n\nlet c = Calc(100)\nprint(c.add(5))\nprint(c.add(5, 10))\n",
        );
        assert_eq!(out, "105\n115\n");
    }

    #[test]
    fn method_overload_by_argument_type() {
        let (_, out) = run_src(
            "type Tag:\n    n: Int\n\n    def of(self, x: Int) -> String:\n        return \"int\"\n\n    def of(self, x: Bool) -> String:\n        return \"bool\"\n\nlet t = Tag(0)\nprint(t.of(1))\nprint(t.of(1 < 2))\n",
        );
        assert_eq!(out, "int\nbool\n");
    }

    #[test]
    fn method_reads_self_field() {
        let (_, out) = run_src(
            "type Circle:\n    r: Int\n\n    def area(self) -> Int:\n        return self.r * self.r\n\nlet c = Circle(3)\nprint(c.area())\n",
        );
        assert_eq!(out, "9\n");
    }

    #[test]
    fn method_calls_do_not_leak_self() {
        // Calling a method passes the receiver as `self`; the call-site retain must be balanced by
        // the callee dropping its `self` parameter, so the boxes are freed and the heap stays small.
        let (vm, _) = run_src(
            "type Box:\n    v: Int\n\n    def get(self) -> Int:\n        return self.v\n\nlet i = 0\nwhile i < 50:\n    let b = Box(i)\n    let x = b.get()\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 4,
            "expected no leak, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn reference_parameter_is_released_by_callee() {
        // A free function taking a struct must release it on the return path, balancing the
        // call-site retain, so passing boxes in a loop does not leak.
        let (vm, _) = run_src(
            "type Box:\n    v: Int\n\ndef first(b: Box) -> Int:\n    return b.v\n\nlet i = 0\nwhile i < 50:\n    let b = Box(i)\n    let x = first(b)\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 4,
            "expected no leak, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn method_takes_extra_argument() {
        let (_, out) = run_src(
            "type Counter:\n    n: Int\n\n    def add(self, k: Int) -> Int:\n        return self.n + k\n\nlet c = Counter(10)\nprint(c.add(5))\n",
        );
        assert_eq!(out, "15\n");
    }

    #[test]
    fn struct_holds_and_prints_string_field() {
        // A string lives behind the object header now, so it can be a struct field, retained on
        // construction and read back through the same PrintStr path.
        let (_, out) = run_src("type Box:\n    s: String\n\nlet b = Box(\"hi\")\nprint(b.s)\n");
        assert_eq!(out, "hi\n");
    }

    #[test]
    fn rc_frees_strings_in_loop() {
        // Each iteration allocates a string and lets it drop at the loop body's scope end. Under
        // RC the section is freed and reused, so the heap stays tiny rather than growing to 50.
        let (vm, _) = run_src("let i = 0\nwhile i < 50:\n    let s = \"x\"\n    i = i + 1\n");
        assert!(
            vm.heap_section_count() <= 4,
            "expected reuse, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn rc_recursively_frees_struct_string_field() {
        // Each iteration builds a Box holding a string, then drops it. Recursive release must free
        // the string field too, so the heap stays small instead of leaking 50 strings.
        let (vm, _) = run_src(
            "type Box:\n    s: String\n\nlet i = 0\nwhile i < 50:\n    let b = Box(\"hi\")\n    i = i + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 6,
            "expected recursive free, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn early_return_ref_params_do_not_leak() {
        // The early-return path must still release both reference params. Each iteration builds a
        // fresh string and passes it to a function that returns early, so a missing release on the
        // taken path would grow the heap with iteration count. A correct release keeps it flat.
        let (vm, _) = run_src(
            "def choose(s: String, p: String, n: Int) -> Int:\n    if n > 0:\n        return len(s)\n    return len(s) + len(p)\n\nlet k = 0\nwhile k < 60:\n    let a = \"row\" + str(k)\n    let r = choose(a, a, k)\n    k = k + 1\n",
        );
        assert!(
            vm.heap_section_count() <= 8,
            "early-return path leaked, heap grew to {} sections",
            vm.heap_section_count()
        );
    }

    #[test]
    fn prints_concatenated_string() {
        // Concatenation folds to a single constant string here, sharing the headered, reference
        // counted layout with literals, so it prints correctly through the same PrintStr path.
        let (_, out) = run_src("let s = \"foo\" + \"bar\"\nprint(s)\n");
        assert_eq!(out, "foobar\n");
    }
}
