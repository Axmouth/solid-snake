use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    usize,
};

use solid_snake_vm::executor::interpreted::implimentation::Descriptor;

use crate::{
    ast::{
        ASTNode, ASTNodeContainer, BinaryOp, ConformanceRef, Decorator, DecoratorArg, EnumVariant,
        Expr, ExprKind, IntermediateType, MatchArm, MatchArmBody, Param, ProcessedType, Span,
        StructField, TypeParam, UnaryOp, VarName,
    },
    error_reporting::{CompileError, CompileErrorList},
    layout::{
        variant_field_name, variant_struct_name, EnumLayout, EnumVariantLayout, LayoutRegistry,
        StructFieldLayout, StructLayout,
    },
    type_system::{
        mangle_instance, mangle_overload, method_fn_name, substitute_type, unify_type_params,
        ProtocolMethod, ProtocolRegistry, VarTypeMap, DELETE_PROTOCOL,
    },
};

/// Object header size in bytes: the descriptor id at offset 0 and the reference count at offset
/// 8 (one u64 each). Fields start after it. The refcount offset must match the VM's
/// `REFCOUNT_OFFSET`.
pub const OBJECT_HEADER_SIZE: usize = 16;
/// Byte offset of the reference count within the object header.
pub const REFCOUNT_OFFSET: usize = 8;


pub struct Register(u8);

#[derive(Debug, Clone, Eq, PartialEq, PartialOrd, Ord)]
pub struct Label(String);

impl std::fmt::Display for Label {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Label(txt) = self;
        write!(f, "{txt}:")
    }
}

#[derive(Debug, Default, Clone)]
struct LabelAllocator {
    counters: HashMap<LabelKind, usize>,
}

impl LabelAllocator {
    fn new() -> Self {
        Self {
            counters: HashMap::new(),
        }
    }

    fn fresh_label(&mut self, kind: LabelKind) -> Label {
        let prefix = match kind {
            LabelKind::If => "if",
            LabelKind::Loop => "loop",
            LabelKind::Else => "else",
            LabelKind::Elif => "elif",
            LabelKind::End => "end",
        };
        let count = self.counters.entry(kind).or_default();
        let label = Label(format!("{}_{}", prefix, *count));
        *count += 1;
        label
    }
}

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Hash, Eq, Ord)]
enum LabelKind {
    If,
    Loop,
    Else,
    Elif,
    End,
}

/// One IR level, generic over the type representation. The lenient instantiation
/// (`Ty = IntermediateType`) is where checking and inference happen and vague types are
/// representable. The strict instantiation (`Ty = ProcessedType`) is built only for programs
/// that pass checking, so codegen statically cannot meet a vague or mistyped node.
#[derive(Debug, Clone)]
pub struct IrInstruction<Ty> {
    pub kind: IrStmt<Ty>,
    pub span: Span,
    pub statement_id: usize,
    pub scope_id: usize,
}

pub type IRInstruction = IrInstruction<IntermediateType>;
pub type TypedIRInstruction = IrInstruction<ProcessedType>;

impl<Ty: std::fmt::Display> std::fmt::Display for IrInstruction<Ty> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.kind)
    }
}

impl IrInstruction<IntermediateType> {
    pub fn drop(var: IRVar, span: Span, statement_id: usize, scope_id: usize) -> Self {
        Self {
            kind: IRStmt::Drop { target: var, scope_end: false },
            span,
            statement_id,
            scope_id,
        }
    }

    /// A drop that releases a scope-scoped binding at the end of its scope or function. It carries no
    /// owning source statement, so `statement_id` is the `usize::MAX` sentinel; the deferral decision
    /// keys off the `scope_end` flag, not that sentinel.
    pub fn drop_scope_end(var: IRVar, span: Span, scope_id: usize) -> Self {
        Self {
            kind: IRStmt::Drop { target: var, scope_end: true },
            span,
            statement_id: usize::MAX,
            scope_id,
        }
    }

    pub fn label(label: Label, span: Span, statement_id: usize, scope_id: usize) -> Self {
        Self {
            kind: IRStmt::Label(label),
            span,
            statement_id,
            scope_id,
        }
    }

    pub fn jump(target: Label, span: Span, statement_id: usize, scope_id: usize) -> Self {
        Self {
            kind: IRStmt::Jump { target },
            span,
            statement_id,
            scope_id,
        }
    }

    pub fn jump_if(
        target: Label,
        condition: IRVar,
        span: Span,
        statement_id: usize,
        scope_id: usize,
    ) -> Self {
        Self {
            kind: IRStmt::JumpIf { condition, target },
            span,
            statement_id,
            scope_id,
        }
    }

    pub fn jump_if_not(
        target: Label,
        condition: IRVar,
        span: Span,
        statement_id: usize,
        scope_id: usize,
    ) -> Self {
        Self {
            kind: IRStmt::JumpIfNot { condition, target },
            span,
            statement_id,
            scope_id,
        }
    }

    pub fn to_typed_ir_instruction(
        &self,
        ctx: &mut AnalysisContext,
    ) -> Result<TypedIRInstruction, CompileError> {
        Ok(TypedIRInstruction {
            kind: self
                .kind
                .try_to_typed_ir_stmt(ctx, self.statement_id, self.scope_id)?,
            span: self.span,
            statement_id: self.statement_id,
            scope_id: self.scope_id,
        })
    }
}

/// A compiler-known builtin operation that lowers to specific bytecode rather than a `CallFn`
/// into a user function. See `plans/BUILTINS.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    Print,
    ReadLine,
    ReadInt,
    /// `len(x)`, the element count of an array or list (later strings and other sequences).
    Len,
    /// Array indexing `a[i]`. Not callable by name; produced by lowering an index expression. Its
    /// result type is the element type, set at the lowering site rather than by `ret_type`.
    ArrayGet,
    /// List indexing `xs[i]`, like `ArrayGet` but reading a growable list's backing array.
    ListGet,
    /// `push(xs, x)`, appending to a growable list. Effect-only.
    Push,
    /// `pop(xs)`, removing and returning a growable list's last element. Its result type is the
    /// element type, set at the lowering site rather than by `ret_type`.
    Pop,
    /// `set(xs, i, x)`, overwriting a growable list element. Effect-only.
    Set,
    /// `int_to_str(x)`, `float_to_str(x)`, `bool_to_str(x)`: low-level number-to-string conversions
    /// returning a fresh string. The `str` overloads in the prelude call these.
    IntToStr,
    FloatToStr,
    BoolToStr,
    /// Map operations, dispatched by receiver type rather than `from_name`. `MapNew` builds an empty
    /// map (its args are the value-reference flag and the map descriptor id); `MapGet`'s result type
    /// is the map's value type, set at the lowering site.
    MapNew,
    MapSet,
    MapGet,
    MapHas,
    MapLen,
    /// The raw output primitives: `write_str(s)` writes a string's bytes, `write_byte(b)` writes one
    /// byte. `print` desugars to these over `str`, so the typed writers are no longer needed.
    WriteStr,
    WriteByte,
    /// String primitives: `byte_at(s, i)` returns the byte at an index, `substring(s, a, b)` returns
    /// an allocated slice. Higher string operations are built on these in the prelude.
    ByteAt,
    /// String buffer operations (the stride-1 growable, `plans/GROWABLE_BUFFER.md`). `BufNew`
    /// builds an empty buffer (its args are the buffer and backing descriptor ids, injected at
    /// the lowering site like `MapNew`'s); the rest are fixed-signature intrinsics declared in
    /// the prelude.
    BufNew,
    BufPush,
    BufPushByte,
    BufToStr,
    BufLen,
    ArrayClone,
    /// The two-operand fast path for string `+`: concatenate two strings into a fresh string in one
    /// allocation, rather than a full buffer build. Compiler-internal, emitted by the concatenation
    /// desugar for a run of exactly two operands.
    StrConcat2,
    Substring,
    /// The fallible-builtin convention (see `plans/BUILTINS.md`). A fallible builtin sets a status
    /// (0 = ok, nonzero = an error code) and returns a value; a prelude wrapper reads the status with
    /// `__status()` and builds a `Result`. `__parse_int(s)` is the first: it parses a decimal integer,
    /// setting a nonzero status when `s` is not a valid integer.
    ParseInt,
    Status,
    /// File primitives over the host handle table and filesystem capability, and the one waiting
    /// primitive `poll` (see `plans/FILE_IO.md` and `plans/IO_DESIGN.md`). Open, read, and write
    /// are fallible via the status convention. Read and write follow the Ready/Pending contract.
    FileOpen,
    FileRead,
    FileWrite,
    FileClose,
    FileExists,
    Poll,
    /// The op-completion trio: `__last_op` reads the op handle a Pending call materialized,
    /// and the typed fetches consume a completed op's buffered result.
    LastOp,
    OpResultStr,
    OpResultInt,
    /// TCP primitives over the network capability, socket siblings of the file set. Accept, recv,
    /// and send follow the op-completion contract (see `plans/TCP_NETWORKING.md`).
    TcpListen,
    TcpAccept,
    TcpRecv,
    TcpSend,
    TcpClose,
    /// Coroutine primitives and global cells (see `plans/COROUTINES.md`). `CtxNew` is produced
    /// only by the `spawn` lowering (its first argument is the resolved function id), never bound
    /// by name.
    CtxNew,
    CtxSwitch,
    CtxLive,
    GlobalSet,
    GlobalGet,
    GlobalGetList,
    GlobalSetList,
}

impl Builtin {
    /// The compiler-dispatched intrinsics: names whose meaning needs compiler analysis (variadic
    /// `print`, receiver-typed `len`/`set`, element-typed list operations) rather than a fixed
    /// signature. Everything with a fixed signature is declared in the prelude with
    /// `@intrinsic.builtin` and resolved through `from_symbol`, not here.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "print" => Some(Builtin::Print),
            "len" => Some(Builtin::Len),
            "push" => Some(Builtin::Push),
            "pop" => Some(Builtin::Pop),
            "set" => Some(Builtin::Set),
            _ => None,
        }
    }

    /// The one symbol-to-implementation map: resolves an `@intrinsic.builtin` symbol declared in
    /// the prelude to the native builtin it binds. The symbol is the ABI a compile target
    /// implements (this interpreter maps it to a `BuiltinFn`; a native backend would map the same
    /// symbol to its own function), so it is target-neutral where `BuiltinFn` ids are not.
    /// Compiler-dispatched intrinsics (`print`, `len`, indexing, list and map operations) are not
    /// symbols; they stay in `from_name`.
    pub fn from_symbol(symbol: &str) -> Option<Self> {
        match symbol {
            "read_line" => Some(Builtin::ReadLine),
            "int_to_str" => Some(Builtin::IntToStr),
            "float_to_str" => Some(Builtin::FloatToStr),
            "bool_to_str" => Some(Builtin::BoolToStr),
            "write_str" => Some(Builtin::WriteStr),
            "write_byte" => Some(Builtin::WriteByte),
            "byte_at" => Some(Builtin::ByteAt),
            "buf_push" => Some(Builtin::BufPush),
            "buf_push_byte" => Some(Builtin::BufPushByte),
            "buf_to_str" => Some(Builtin::BufToStr),
            "buf_len" => Some(Builtin::BufLen),
            "substring" => Some(Builtin::Substring),
            "parse_int" => Some(Builtin::ParseInt),
            "status" => Some(Builtin::Status),
            "file_open" => Some(Builtin::FileOpen),
            "file_read" => Some(Builtin::FileRead),
            "file_write" => Some(Builtin::FileWrite),
            "file_close" => Some(Builtin::FileClose),
            "file_exists" => Some(Builtin::FileExists),
            "poll" => Some(Builtin::Poll),
            "last_op" => Some(Builtin::LastOp),
            "op_result_str" => Some(Builtin::OpResultStr),
            "op_result_int" => Some(Builtin::OpResultInt),
            "tcp_listen" => Some(Builtin::TcpListen),
            "tcp_accept" => Some(Builtin::TcpAccept),
            "tcp_recv" => Some(Builtin::TcpRecv),
            "tcp_send" => Some(Builtin::TcpSend),
            "tcp_close" => Some(Builtin::TcpClose),
            "ctx_switch" => Some(Builtin::CtxSwitch),
            "ctx_live" => Some(Builtin::CtxLive),
            "global_set" => Some(Builtin::GlobalSet),
            "global_get" => Some(Builtin::GlobalGet),
            "global_get_list" => Some(Builtin::GlobalGetList),
            "global_set_list" => Some(Builtin::GlobalSetList),
            _ => None,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Builtin::Print => "print",
            Builtin::ReadLine => "read_line",
            Builtin::ReadInt => "read_int",
            Builtin::Len => "len",
            Builtin::ArrayGet => "<index>",
            Builtin::ListGet => "<index>",
            Builtin::Push => "push",
            Builtin::Pop => "pop",
            Builtin::Set => "set",
            Builtin::IntToStr => "int_to_str",
            Builtin::FloatToStr => "float_to_str",
            Builtin::BoolToStr => "bool_to_str",
            Builtin::MapNew => "map",
            Builtin::MapSet => "set",
            Builtin::MapGet => "<index>",
            Builtin::MapHas => "has",
            Builtin::MapLen => "len",
            Builtin::WriteStr => "write_str",
            Builtin::WriteByte => "write_byte",
            Builtin::ByteAt => "byte_at",
            Builtin::BufNew => "str_buf",
            Builtin::BufPush => "buf_push",
            Builtin::BufPushByte => "buf_push_byte",
            Builtin::BufToStr => "buf_to_str",
            Builtin::BufLen => "buf_len",
            Builtin::ArrayClone => "<array_clone>",
            Builtin::StrConcat2 => "<str_concat2>",
            Builtin::Substring => "substring",
            Builtin::ParseInt => "__parse_int",
            Builtin::Status => "__status",
            Builtin::FileOpen => "__file_open",
            Builtin::FileRead => "__file_read",
            Builtin::FileWrite => "__file_write",
            Builtin::FileClose => "__file_close",
            Builtin::FileExists => "file_exists",
            Builtin::Poll => "__poll",
            Builtin::LastOp => "__last_op",
            Builtin::OpResultStr => "__op_result_str",
            Builtin::OpResultInt => "__op_result_int",
            Builtin::TcpListen => "__tcp_listen",
            Builtin::TcpAccept => "__tcp_accept",
            Builtin::TcpRecv => "__tcp_recv",
            Builtin::TcpSend => "__tcp_send",
            Builtin::TcpClose => "__tcp_close",
            Builtin::CtxNew => "<spawn>",
            Builtin::CtxSwitch => "__ctx_switch",
            Builtin::CtxLive => "__ctx_live",
            Builtin::GlobalSet => "__global_set",
            Builtin::GlobalGet => "__global_get",
            Builtin::GlobalGetList => "__global_get_list",
            Builtin::GlobalSetList => "__global_set_list",
        }
    }

    /// Fixed argument count, or `None` if the builtin is variadic. `print` is variadic even
    /// though the language has no general varargs, because it is a compiler intrinsic.
    pub fn arity(&self) -> Option<usize> {
        match self {
            Builtin::Print => None,
            Builtin::ReadLine | Builtin::ReadInt => Some(0),
            Builtin::Len => Some(1),
            Builtin::ArrayGet | Builtin::ListGet => Some(2),
            Builtin::Push => Some(2),
            Builtin::Pop => Some(1),
            Builtin::Set => Some(3),
            Builtin::IntToStr | Builtin::FloatToStr | Builtin::BoolToStr => Some(1),
            Builtin::MapNew => Some(2),
            Builtin::MapSet => Some(3),
            Builtin::MapGet | Builtin::MapHas => Some(2),
            Builtin::MapLen => Some(1),
            Builtin::WriteStr | Builtin::WriteByte => Some(1),
            Builtin::ByteAt => Some(2),
            Builtin::BufNew => Some(0),
            Builtin::BufPush => Some(2),
            Builtin::BufPushByte => Some(2),
            Builtin::BufToStr => Some(1),
            Builtin::BufLen => Some(1),
            Builtin::ArrayClone => Some(1),
            Builtin::StrConcat2 => Some(2),
            Builtin::Substring => Some(3),
            Builtin::ParseInt => Some(1),
            Builtin::Status => Some(0),
            Builtin::FileOpen => Some(2),
            Builtin::FileRead => Some(2),
            Builtin::FileWrite => Some(2),
            Builtin::FileClose => Some(1),
            Builtin::FileExists => Some(1),
            Builtin::Poll => Some(2),
            Builtin::LastOp => Some(0),
            Builtin::OpResultStr => Some(1),
            Builtin::OpResultInt => Some(1),
            Builtin::TcpListen => Some(1),
            Builtin::TcpAccept => Some(1),
            Builtin::TcpRecv => Some(2),
            Builtin::TcpSend => Some(2),
            Builtin::TcpClose => Some(1),
            Builtin::CtxNew => None,
            Builtin::CtxSwitch => Some(1),
            Builtin::CtxLive => Some(1),
            Builtin::GlobalSet => Some(2),
            Builtin::GlobalGet => Some(1),
            Builtin::GlobalGetList => Some(1),
            Builtin::GlobalSetList => Some(2),
        }
    }

    /// The value a builtin returns, or `None` if it is effect-only. A returning builtin can appear
    /// in expression position (`let x = read_int()`), an effect-only one only as a statement.
    /// `ArrayGet`'s result type is the element type, set where the index is lowered.
    pub fn ret_type(&self) -> Option<IntermediateType> {
        match self {
            Builtin::Print => None,
            Builtin::ReadLine => Some(IntermediateType::String),
            Builtin::ReadInt => Some(IntermediateType::Int),
            Builtin::Len => Some(IntermediateType::Int),
            Builtin::ArrayGet | Builtin::ListGet => None,
            // `pop`'s result type is the list's element type, set where the call is lowered.
            Builtin::Push | Builtin::Pop | Builtin::Set => None,
            Builtin::IntToStr | Builtin::FloatToStr | Builtin::BoolToStr => {
                Some(IntermediateType::String)
            }
            // MapNew and MapGet return types depend on the map and are set at the lowering site.
            Builtin::MapNew | Builtin::MapGet | Builtin::MapSet => None,
            Builtin::MapHas => Some(IntermediateType::Boolean),
            Builtin::MapLen => Some(IntermediateType::Int),
            Builtin::WriteStr | Builtin::WriteByte => None,
            Builtin::ByteAt => Some(IntermediateType::Int),
            Builtin::BufNew => Some(IntermediateType::StrBuf),
            Builtin::BufPush => None,
            Builtin::BufPushByte => None,
            Builtin::BufToStr => Some(IntermediateType::String),
            Builtin::BufLen => Some(IntermediateType::Int),
            Builtin::ArrayClone => None,
            Builtin::StrConcat2 => Some(IntermediateType::String),
            Builtin::Substring => Some(IntermediateType::String),
            Builtin::ParseInt | Builtin::Status => Some(IntermediateType::Int),
            Builtin::FileOpen | Builtin::FileWrite | Builtin::Poll => Some(IntermediateType::Int),
            Builtin::LastOp | Builtin::OpResultInt => Some(IntermediateType::Int),
            Builtin::TcpListen | Builtin::TcpAccept | Builtin::TcpSend => {
                Some(IntermediateType::Int)
            }
            Builtin::FileRead | Builtin::TcpRecv => Some(IntermediateType::String),
            Builtin::OpResultStr => Some(IntermediateType::String),
            Builtin::TcpClose => None,
            Builtin::CtxNew | Builtin::GlobalGet => Some(IntermediateType::Int),
            Builtin::CtxLive => Some(IntermediateType::Boolean),
            Builtin::CtxSwitch | Builtin::GlobalSet | Builtin::GlobalSetList => None,
            Builtin::GlobalGetList => Some(IntermediateType::List {
                inner: Box::new(IntermediateType::Int),
            }),
            Builtin::FileClose => None,
            Builtin::FileExists => Some(IntermediateType::Boolean),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FuncId {
    id: usize,
}

impl FuncId {
    pub fn new(id: usize) -> Self {
        Self { id }
    }

    pub fn raw(&self) -> usize {
        self.id
    }
}

impl std::fmt::Display for FuncId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "fn#{}", self.id)
    }
}

/// A function as a lowering unit, including top-level `main`. The body is the one flat
/// canonical IR level (straight-line statements plus labels and jumps); a CFG is derived on
/// demand, not stored. Each unit lowers and emits on its own, so codegen needs no special
/// placement for functions.
#[derive(Debug, Clone)]
pub struct IrFunction<Ty> {
    pub id: FuncId,
    pub name: String,
    pub params: Vec<IrParam<Ty>>,
    pub ret: Option<Ty>,
    pub body: Vec<IrInstruction<Ty>>,
    /// Distinct variable ids in this unit, sizing the register/spill space.
    pub var_count: usize,
}

pub type TypedIrFunction = IrFunction<ProcessedType>;

#[derive(Debug, Clone)]
pub struct IrParam<Ty> {
    pub name: String,
    pub id: usize,
    pub typ: Ty,
    pub span: Span,
}

/// `main` is modelled as an `IrFunction` with this reserved id and no parameters.
pub const MAIN_FUNC_ID: FuncId = FuncId { id: 0 };

#[derive(Debug, Clone)]
pub enum IrStmt<Ty> {
    Assign {
        target: IrVar<Ty>,
        value: IrExpr<Ty>,
    },
    Drop {
        target: IrVar<Ty>,
        /// True when this releases a scope-scoped binding at the end of its scope or function,
        /// rather than a temporary of a specific statement. Such drops are appended after a block's
        /// statements, so when the block is a value-position match arm they must be deferred past the
        /// trailing value expression that still reads those bindings (see `lower_match`).
        scope_end: bool,
    },
    Jump {
        target: Label,
    },
    JumpIf {
        condition: IrVar<Ty>,
        target: Label,
    },
    JumpIfNot {
        condition: IrVar<Ty>,
        target: Label,
    },
    Label(Label),
    Call {
        // Resolved to a FuncId during call lowering, kept as a name until then.
        function_name: String,
        args: Vec<IrVar<Ty>>,
        dest: IrVar<Ty>,
    },
    CallBuiltin {
        builtin: Builtin,
        args: Vec<IrVar<Ty>>,
        /// Where the builtin's return value goes, for a value-returning builtin in expression
        /// position. `None` for effect-only builtins like `print` and for discarded results.
        dest: Option<IrVar<Ty>>,
    },
    // Allocate a struct object and store its fields. Offsets and size are baked in at lowering so
    // codegen needs no type context.
    StructNew {
        dest: IrVar<Ty>,
        descriptor: usize,
        size: usize,
        offsets: Vec<usize>,
        args: Vec<IrVar<Ty>>,
    },
    // Allocate an array object and store its inline elements (length then elements). `elem_is_ref`
    // tells codegen to retain reference elements.
    ArrayNew {
        dest: IrVar<Ty>,
        descriptor: usize,
        elem_is_ref: bool,
        elements: Vec<IrVar<Ty>>,
    },
    // Load a field from an object into `dest`.
    FieldGet {
        dest: IrVar<Ty>,
        base: IrVar<Ty>,
        offset: usize,
    },
    // Store `value` into an object's field.
    FieldSet {
        base: IrVar<Ty>,
        offset: usize,
        value: IrVar<Ty>,
    },
    Return {
        value: Option<IrVar<Ty>>,
    },
}

pub type IRStmt = IrStmt<IntermediateType>;
pub type TypedIRStmt = IrStmt<ProcessedType>;

impl<Ty: std::fmt::Display> std::fmt::Display for IrStmt<Ty> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IrStmt::Assign { target, value } => write!(f, "{} = {}", target, value),
            IrStmt::Drop { target, .. } => write!(f, "(x) {}", target),
            IrStmt::Jump { target } => write!(f, "jump {}", target),
            IrStmt::JumpIf { condition, target } => write!(f, "jump {} if {}", target, condition),
            IrStmt::JumpIfNot { condition, target } => {
                write!(f, "jump {} if not {}", target, condition)
            }
            IrStmt::Label(label) => write!(f, "{}", label),
            IrStmt::Call {
                function_name,
                args,
                dest,
            } => {
                write!(f, "{} = call {}(", dest, function_name)?;
                for (i, arg) in args.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", arg)?;
                }
                write!(f, ")")
            }
            IrStmt::CallBuiltin { builtin, args, dest } => {
                if let Some(dest) = dest {
                    write!(f, "{} = ", dest)?;
                }
                write!(f, "{}(", builtin.name())?;
                for (i, arg) in args.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", arg)?;
                }
                write!(f, ")")
            }
            IrStmt::StructNew {
                dest,
                descriptor,
                args,
                ..
            } => {
                write!(f, "{} = new #{}(", dest, descriptor)?;
                for (i, arg) in args.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", arg)?;
                }
                write!(f, ")")
            }
            IrStmt::ArrayNew { dest, descriptor, elements, .. } => {
                write!(f, "{} = new #{}[", dest, descriptor)?;
                for (i, elem) in elements.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", elem)?;
                }
                write!(f, "]")
            }
            IrStmt::FieldGet { dest, base, offset } => write!(f, "{} = {}@{}", dest, base, offset),
            IrStmt::FieldSet {
                base,
                offset,
                value,
            } => write!(f, "{}@{} = {}", base, offset, value),
            IrStmt::Return { value } => match value {
                Some(v) => write!(f, "return {}", v),
                None => write!(f, "return"),
            },
        }
    }
}

impl IrStmt<IntermediateType> {
    pub fn try_to_typed_ir_stmt(
        &self,
        ctx: &mut AnalysisContext,
        statement_id: usize,
        scope_id: usize,
    ) -> Result<TypedIRStmt, CompileError> {
        match self {
            IRStmt::Assign { target, value } => Ok(TypedIRStmt::Assign {
                target: target.try_to_typed_ir_var(ctx)?,
                value: value.try_to_typed_ir_expr(
                    target,
                    target.span(),
                    ctx,
                    statement_id,
                    scope_id,
                )?,
            }),
            IRStmt::Drop { target, scope_end } => Ok(TypedIRStmt::Drop {
                target: target.try_to_typed_ir_var(ctx)?,
                scope_end: *scope_end,
            }),
            IRStmt::Jump { target } => Ok(TypedIRStmt::Jump {
                target: target.clone(),
            }),
            IRStmt::JumpIf { condition, target } => Ok(TypedIRStmt::JumpIf {
                condition: condition.try_to_typed_ir_var(ctx)?,
                target: target.clone(),
            }),
            IRStmt::JumpIfNot { condition, target } => Ok(TypedIRStmt::JumpIfNot {
                condition: condition.try_to_typed_ir_var(ctx)?,
                target: target.clone(),
            }),
            IRStmt::Label(label) => {
                // A label is a control-flow merge point, and this fold walks the flattened IR
                // linearly with no branch awareness. Any constant tracked across a merge may
                // describe a path that was not taken, so all of them die here. Folding within
                // straight-line stretches is untouched, which is where it earns its keep.
                ctx.var_const_map().clear();
                Ok(TypedIRStmt::Label(label.clone()))
            }
            IRStmt::Call {
                function_name,
                args,
                dest,
            } => Ok(TypedIRStmt::Call {
                function_name: function_name.clone(),
                args: args
                    .iter()
                    .map(|a| a.try_to_typed_ir_var(ctx))
                    .collect::<Result<Vec<_>, _>>()?,
                dest: dest.try_to_typed_ir_var(ctx)?,
            }),
            IRStmt::CallBuiltin { builtin, args, dest } => Ok(TypedIRStmt::CallBuiltin {
                builtin: *builtin,
                args: args
                    .iter()
                    .map(|a| a.try_to_typed_ir_var(ctx))
                    .collect::<Result<Vec<_>, _>>()?,
                dest: dest.as_ref().map(|d| d.try_to_typed_ir_var(ctx)).transpose()?,
            }),
            IRStmt::StructNew {
                dest,
                descriptor,
                size,
                offsets,
                args,
            } => Ok(TypedIRStmt::StructNew {
                dest: dest.try_to_typed_ir_var(ctx)?,
                descriptor: *descriptor,
                size: *size,
                offsets: offsets.clone(),
                args: args
                    .iter()
                    .map(|a| a.try_to_typed_ir_var(ctx))
                    .collect::<Result<Vec<_>, _>>()?,
            }),
            IRStmt::ArrayNew {
                dest,
                descriptor,
                elem_is_ref,
                elements,
            } => Ok(TypedIRStmt::ArrayNew {
                dest: dest.try_to_typed_ir_var(ctx)?,
                descriptor: *descriptor,
                elem_is_ref: *elem_is_ref,
                elements: elements
                    .iter()
                    .map(|a| a.try_to_typed_ir_var(ctx))
                    .collect::<Result<Vec<_>, _>>()?,
            }),
            IRStmt::FieldGet { dest, base, offset } => Ok(TypedIRStmt::FieldGet {
                dest: dest.try_to_typed_ir_var(ctx)?,
                base: base.try_to_typed_ir_var(ctx)?,
                offset: *offset,
            }),
            IRStmt::FieldSet {
                base,
                offset,
                value,
            } => Ok(TypedIRStmt::FieldSet {
                base: base.try_to_typed_ir_var(ctx)?,
                offset: *offset,
                value: value.try_to_typed_ir_var(ctx)?,
            }),
            IRStmt::Return { value } => Ok(TypedIRStmt::Return {
                value: value
                    .as_ref()
                    .map(|v| v.try_to_typed_ir_var(ctx))
                    .transpose()?,
            }),
        }
    }
}

/// `VagueValue` is a lenient-only state (an unresolved value reference). The strict
/// instantiation is built by the converter, which rejects it, so a resolved program's
/// `IrExpr<ProcessedType>` never carries one.
#[derive(Debug, Clone)]
pub enum IrExpr<Ty> {
    VagueValue(String),
    Var(IrVar<Ty>),
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    String(Box<str>),
    Binary {
        op: BinaryOp,
        left: IrVar<Ty>,
        right: IrVar<Ty>,
    },
    Unary {
        op: UnaryOp,
        expr: IrVar<Ty>,
    },
}

pub type IRExpr = IrExpr<IntermediateType>;
pub type TypedIRExpr = IrExpr<ProcessedType>;

impl<Ty> IrExpr<Ty> {
    pub fn read_vars(&self) -> Vec<usize> {
        match self {
            IrExpr::Var(irvar) => vec![irvar.id()],
            IrExpr::Binary { op: _, left, right } => vec![left.id(), right.id()],
            IrExpr::Unary { op: _, expr } => vec![expr.id()],
            _ => Vec::new(),
        }
    }

    pub fn is_comparison(&self) -> bool {
        match self {
            IrExpr::Binary { op, .. } => op.is_comparison(),
            _ => false,
        }
    }
}

impl<Ty: std::fmt::Display> std::fmt::Display for IrExpr<Ty> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IrExpr::VagueValue(v) => write!(f, "{}", v),
            IrExpr::Var(irvar) => write!(f, "{}", irvar),
            IrExpr::Bool(v) => write!(f, "{}", v),
            IrExpr::UInt(v) => write!(f, "{}", v),
            IrExpr::Int(v) => write!(f, "{}", v),
            IrExpr::Float(v) => write!(f, "{}", v),
            IrExpr::String(v) => write!(f, "{}", v),
            IrExpr::Binary { op, left, right } => write!(f, "{} {} {}", left, op, right),
            IrExpr::Unary { op, expr } => write!(f, "{:?} {}", op, expr),
        }
    }
}

impl IrExpr<IntermediateType> {
    pub fn try_to_typed_ir_expr(
        &self,
        ir_var: &IRVar,
        span: Span,
        ctx: &mut AnalysisContext,
        statement_id: usize,
        scope_id: usize,
    ) -> Result<TypedIRExpr, CompileError> {
        // Folding
        // println!("{self}");
        // dbg!(statement_id);
        // dbg!(scope_id);
        // dbg!(ctx.get_repeat_entered_at(ir_var.id()));
        // dbg!(ctx.get_var_scope_id(ir_var.id()));

        let folded = if ctx.fold_constants {
            TypedConstVal::from_ir_expr(self, ctx, statement_id, scope_id)?
        } else {
            None
        };
        let expression = match folded {
            Some(const_val) => {
                ctx.var_const_map()
                    .set(ir_var.id(), Some(const_val.clone()));
                const_val.to_ir_expr()
            }
            _ => {
                // The destination now holds a runtime value: any constant it carried is stale.
                if ctx.fold_constants {
                    ctx.var_const_map().set(ir_var.id(), None);
                }
                self.clone()
            }
        };

        match expression {
            IRExpr::VagueValue(var) => Err(CompileError::untyped_variable(var, span)),
            IRExpr::Var(irvar) => Ok(TypedIRExpr::Var(irvar.try_to_typed_ir_var(ctx)?)),
            IRExpr::Bool(val) => Ok(TypedIRExpr::Bool(val)),
            IRExpr::Int(val) => Ok(TypedIRExpr::Int(val)),
            IRExpr::UInt(val) => Ok(TypedIRExpr::UInt(val)),
            IRExpr::Float(val) => Ok(TypedIRExpr::Float(val)),
            IRExpr::String(val) => Ok(TypedIRExpr::String(val.clone())),
            IRExpr::Binary { op, left, right } => {
                let left = left.try_to_typed_ir_var(ctx)?;
                let right = right.try_to_typed_ir_var(ctx)?;

                Ok(TypedIRExpr::Binary { op, left, right })
            }
            IRExpr::Unary { op, expr } => Ok(TypedIRExpr::Unary {
                op,
                expr: expr.try_to_typed_ir_var(ctx)?,
            }),
        }
    }

    pub fn typ(&self, span: Span) -> Result<IntermediateType, CompileError> {
        match self {
            IRExpr::VagueValue(_) => Ok(IntermediateType::Indeterminate),
            IRExpr::Var(irvar) => Ok(irvar.typ().clone()),
            IRExpr::Bool(_) => Ok(IntermediateType::Boolean),
            IRExpr::Int(_) => Ok(IntermediateType::Int),
            IRExpr::UInt(_) => Ok(IntermediateType::UInt),
            IRExpr::Float(_) => Ok(IntermediateType::Float),
            IRExpr::String(_) => Ok(IntermediateType::String),
            IRExpr::Binary { op: _, left, right } => {
                left.typ().try_apply_type_hint(right.typ(), span)
            }
            IRExpr::Unary { op: _, expr } => Ok(expr.typ().clone()),
        }
    }
}

macro_rules! impl_numeric_bin_ops {
    ($op:expr, $a:expr, $b:expr, $type_variant:ident, $wrap:ident) => {
        match $op {
            BinaryOp::Add => Ok(Some(TypedConstVal::$wrap($a + $b))),
            BinaryOp::Subtract => Ok(Some(TypedConstVal::$wrap($a - $b))),
            BinaryOp::Multiply => Ok(Some(TypedConstVal::$wrap($a * $b))),
            BinaryOp::Divide => Ok(Some(TypedConstVal::$wrap($a / $b))),
            BinaryOp::Modulo => Ok(Some(TypedConstVal::$wrap($a % $b))),
            BinaryOp::Equal => Ok(Some(TypedConstVal::Bool($a == $b))),
            BinaryOp::NotEqual => Ok(Some(TypedConstVal::Bool($a != $b))),
            BinaryOp::LessThan => Ok(Some(TypedConstVal::Bool($a < $b))),
            BinaryOp::GreaterThan => Ok(Some(TypedConstVal::Bool($a > $b))),
            BinaryOp::LessThanOrEqual => Ok(Some(TypedConstVal::Bool($a <= $b))),
            BinaryOp::GreaterThanOrEqual => Ok(Some(TypedConstVal::Bool($a >= $b))),
            _ => Err(CompileError::internal_compiler_error(concat!(
                "Invalid binary op for ",
                stringify!($type_variant)
            ))),
        }
    };
}

pub fn eval_binary_op(
    op: BinaryOp,
    lhs: &TypedConstVal,
    rhs: &TypedConstVal,
) -> Result<Option<TypedConstVal>, CompileError> {
    use TypedConstVal::*;
    match (lhs, rhs) {
        (Int(a), Int(b)) => {
            let (a, b) = (*a, *b);
            impl_numeric_bin_ops!(op, a, b, Int, Int)
        }
        (Float(a), Float(b)) => {
            let (a, b) = (*a, *b);
            impl_numeric_bin_ops!(op, a, b, Float, Float)
        }
        (Bool(a), Bool(b)) => match op {
            BinaryOp::LogicalAnd => Ok(Some(Bool(*a && *b))),
            BinaryOp::LogicalOr => Ok(Some(Bool(*a || *b))),
            BinaryOp::Equal => Ok(Some(Bool(*a == *b))),
            BinaryOp::NotEqual => Ok(Some(Bool(*a != *b))),
            _ => Err(CompileError::internal_compiler_error(
                "Invalid binary op for Bool",
            )),
        },
        (String(a), String(b)) => match op {
            BinaryOp::Add => {
                let mut s = a.to_string();
                s.push_str(b);
                Ok(Some(String(s.into())))
            }
            BinaryOp::Equal => Ok(Some(Bool(*a == *b))),
            BinaryOp::NotEqual => Ok(Some(Bool(*a != *b))),
            _ => Err(CompileError::internal_compiler_error(
                "Invalid binary op for String",
            )),
        },
        _ => Err(CompileError::internal_compiler_error(
            "Type mismatch in binary operation",
        )),
    }
}

macro_rules! impl_numeric_unary_ops {
    ($op:expr, $val:expr, $type_variant:ident, $wrap:ident) => {
        match $op {
            UnaryOp::Neg => Ok(Some(TypedConstVal::$wrap(-$val))),
            _ => Err(CompileError::internal_compiler_error(concat!(
                "Invalid unary op for ",
                stringify!($type_variant)
            ))),
        }
    };
}

pub fn eval_unary_op(
    op: UnaryOp,
    val: &TypedConstVal,
) -> Result<Option<TypedConstVal>, CompileError> {
    use TypedConstVal::*;
    match val {
        Int(v) => {
            let val = *v;
            impl_numeric_unary_ops!(op, val, Int, Int)
        }
        Float(v) => {
            let val = *v;
            impl_numeric_unary_ops!(op, val, Float, Float)
        }
        Bool(v) => match op {
            UnaryOp::Not => Ok(Some(Bool(!v))),
            _ => Err(CompileError::internal_compiler_error(
                "Invalid unary op for Bool",
            )),
        },
        _ => Err(CompileError::internal_compiler_error(
            "Invalid unary op for type",
        )),
    }
}

#[derive(Debug, Clone, PartialEq, PartialOrd)]
pub enum TypedConstVal {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    String(Box<str>),
    // TODO expand to arrays, objects and more
}

impl TypedConstVal {
    pub fn to_ir_expr(&self) -> IRExpr {
        match self {
            TypedConstVal::Bool(val) => IRExpr::Bool(*val),
            TypedConstVal::Int(val) => IRExpr::Int(*val),
            TypedConstVal::UInt(val) => IRExpr::UInt(*val),
            TypedConstVal::Float(val) => IRExpr::Float(*val),
            TypedConstVal::String(val) => IRExpr::String(val.clone()),
        }
    }

    pub fn from_ir_expr(
        irxpr: &IRExpr,
        ctx: &mut AnalysisContext,
        statement_id: usize,
        scope_id: usize,
    ) -> Result<Option<Self>, CompileError> {
        match irxpr {
            IRExpr::VagueValue(_) => Err(CompileError::internal_compiler_error(
                "Derp, should not be vague by now",
            )),
            IRExpr::Var(irvar) => {
                if ctx.can_fold_var(irvar.id(), statement_id) {
                    Ok(ctx.var_const_map().get(irvar.id()))
                } else {
                    Ok(None)
                }
            }
            IRExpr::Bool(val) => Ok(Some(TypedConstVal::Bool(*val))),
            IRExpr::Int(val) => Ok(Some(TypedConstVal::Int(*val))),
            IRExpr::UInt(val) => Ok(Some(TypedConstVal::UInt(*val))),
            IRExpr::Float(val) => Ok(Some(TypedConstVal::Float(*val))),
            IRExpr::String(val) => Ok(Some(TypedConstVal::String(val.clone()))),
            IRExpr::Binary { op, left, right } => {
                let lhs = match ctx.var_const_map().get(left.id()) {
                    Some(v) if ctx.can_fold_var(left.id(), statement_id) => v,
                    _ => return Ok(None),
                };
                let rhs = match ctx.var_const_map().get(right.id()) {
                    Some(v) if ctx.can_fold_var(right.id(), statement_id) => v,
                    _ => return Ok(None),
                };
                let result = eval_binary_op(*op, &lhs, &rhs)?;
                Ok(result)
            }
            IRExpr::Unary { op, expr } => {
                let val = match ctx.var_const_map().get(expr.id()) {
                    Some(v) if ctx.can_fold_var(expr.id(), statement_id) => v,
                    _ => return Ok(None),
                };
                eval_unary_op(*op, &val)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, PartialOrd)]
pub enum IrVar<Ty> {
    Var { metadata: VarMeta<Ty> },
    Temp { metadata: TempMeta<Ty> },
}

pub type IRVar = IrVar<IntermediateType>;
pub type TypedIRVar = IrVar<ProcessedType>;

impl<Ty> IrVar<Ty> {
    pub fn span(&self) -> Span {
        match self {
            IrVar::Var { metadata } => metadata.span,
            IrVar::Temp { metadata } => metadata.span,
        }
    }

    pub fn typ(&self) -> &Ty {
        match self {
            IrVar::Var { metadata } => &metadata.typ,
            IrVar::Temp { metadata } => &metadata.typ,
        }
    }

    pub fn id(&self) -> usize {
        match self {
            IrVar::Var { metadata } => metadata.id,
            IrVar::Temp { metadata } => metadata.id,
        }
    }

    pub fn name(&self) -> Option<&str> {
        match self {
            IrVar::Var { metadata } => Some(&metadata.name),
            IrVar::Temp { .. } => None,
        }
    }

    pub fn set_type(&mut self, new_type: Ty) {
        match self {
            IrVar::Var { metadata } => metadata.typ = new_type,
            IrVar::Temp { metadata } => metadata.typ = new_type,
        }
    }

    pub fn is_temp(&self) -> bool {
        matches!(self, IrVar::Temp { .. })
    }
}

impl IrVar<IntermediateType> {
    pub fn try_to_typed_ir_var(&self, ctx: &AnalysisContext) -> Result<TypedIRVar, CompileError> {
        let typ = ctx.get_type(self.id()).try_to_processed(self.span())?;
        Ok(match self {
            IRVar::Var { metadata } => TypedIRVar::Var {
                metadata: VarMeta {
                    name: metadata.name.clone(),
                    scope_id: metadata.scope_id,
                    span: metadata.span,
                    id: metadata.id,
                    declared_at: metadata.declared_at,
                    typ,
                },
            },
            IRVar::Temp { metadata } => TypedIRVar::Temp {
                metadata: TempMeta {
                    scope_id: metadata.scope_id,
                    span: metadata.span,
                    id: metadata.id,
                    declared_at: metadata.declared_at,
                    typ,
                },
            },
        })
    }

    pub fn resolved_typ(&self, ctx: &AnalysisContext) -> IntermediateType {
        ctx.get_type(self.id())
    }
}

impl<Ty: std::fmt::Display> std::fmt::Display for IrVar<Ty> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IrVar::Var { metadata } => write!(f, ":{}:{}", metadata.name, metadata.typ),
            IrVar::Temp { metadata } => write!(f, "::temp{}:{}", metadata.id, metadata.typ),
        }
    }
}

// TODO property of a sort of usage score, based on number of usages, existing in loops, especially ones with few statements, etc. To use during register allocation, prioritize what to push out
#[derive(Debug, Clone)]
pub struct VariableInfo {
    pub name: String,
    pub id: usize,
    pub declared_span: Span,
    pub declared_at: usize, // statement id
    pub last_used: Option<usize>,
    pub last_mutated: Option<usize>,
    // pub typ: IntermediateType,
    pub moved: bool,
    pub scope_id: usize,
    pub is_init_scope: bool,
    pub shadowed: bool,
}

impl VariableInfo {
    pub fn last_access(&self) -> usize {
        match (self.last_used, self.last_mutated) {
            (None, None) => 0,
            (None, Some(mutated)) => mutated,
            (Some(used), None) => used,
            (Some(used), Some(mutated)) => std::cmp::max(used, mutated),
        }
    }

    pub fn metadata(&self, typ: IntermediateType, span: Span) -> VariableMetadata {
        VariableMetadata {
            name: self.name.clone(),
            span,
            scope_id: self.scope_id,
            id: self.id,
            declared_at: self.declared_at,
            typ,
        }
    }
}

#[derive(Debug, Clone, PartialEq, PartialOrd)]
pub struct VarMeta<Ty> {
    pub name: String,
    pub scope_id: usize,
    pub span: Span,
    pub id: usize,
    pub declared_at: usize,
    pub typ: Ty,
}

pub type VariableMetadata = VarMeta<IntermediateType>;

#[derive(Debug, Clone, PartialEq, PartialOrd)]
pub struct TempMeta<Ty> {
    pub scope_id: usize,
    pub span: Span,
    pub id: usize,
    pub declared_at: usize,
    pub typ: Ty,
}

pub type TempVariableMetadata = TempMeta<IntermediateType>;

#[derive(Debug, Clone, PartialEq)]
pub struct VarConstValMap {
    map: BTreeMap<usize, Option<TypedConstVal>>,
}

impl VarConstValMap {
    pub fn new() -> Self {
        Self {
            map: BTreeMap::new(),
        }
    }

    pub fn get(&self, id: usize) -> Option<TypedConstVal> {
        self.map.get(&id).cloned().flatten()
    }

    /// Forget every tracked constant, used at control-flow merge points where the linear fold
    /// cannot know which path's assignments happened.
    pub fn clear(&mut self) {
        self.map.clear();
    }

    pub fn set(&mut self, id: usize, val: Option<TypedConstVal>) {
        self.map.insert(id, val);
    }
}

#[derive(Debug, Clone, Default)]
pub struct ScopeTree {
    pub scopes: Vec<Scope>,
    pub root_index: usize,
}

impl ScopeTree {
    pub fn new() -> Self {
        Self {
            scopes: vec![Scope::new()],
            root_index: 0,
        }
    }

    // Checks if the var name exists in the
    // Return the scope where it was declared or none
    pub fn var_access_from_scope(&self, vname: &str, scope_idx: usize) -> Option<usize> {
        if let Some(scope) = self.scopes.get(scope_idx) {
            if scope.vars.contains_key(vname) {
                Some(scope_idx)
            } else if let Some(parent_index) = scope.parent_index {
                self.var_access_from_scope(vname, parent_index)
            } else {
                None
            }
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Scope {
    pub id: usize,
    pub parent_index: Option<usize>,
    pub vars: HashMap<String, VariableInfo>,
    pub children: Vec<usize>,
    pub repeated: bool,
}

impl Scope {
    pub fn new() -> Self {
        Self {
            id: 0,
            parent_index: None,
            vars: HashMap::new(),
            children: Vec::new(),
            repeated: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UseKind {
    Declare,
    Init,
    Read,
    Write,
    Shadowed,
}

#[derive(Debug, Clone, Default)]
pub struct UseMap {
    pub uses: HashMap<String, Vec<BTreeSet<UseSite>>>,
}

impl UseMap {
    pub fn new() -> Self {
        Self {
            uses: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UseSite {
    pub span: Span,
    pub statement_id: usize,
    pub kind: UseKind, // Read / Write / Shadow
}

impl PartialOrd for UseSite {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some((self.span.line, self.span.column).cmp(&(other.span.line, other.span.column)))
    }
}

impl Ord for UseSite {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.span.line, self.span.column).cmp(&(other.span.line, other.span.column))
    }
}

fn var_not_found_err(name: String, span: Span, use_kind: UseKind) -> CompileError {
    if UseKind::Write == use_kind {
        CompileError::assign_undefined_variable(name, span)
    } else {
        CompileError::read_undefined_variable(name, span)
    }
}

impl UseMap {
    pub fn record_use(
        &mut self,
        name: String,
        statement_id: usize,
        span: Span,
        kind: UseKind,
    ) -> Result<(), CompileError> {
        let entry: &mut Vec<BTreeSet<UseSite>> = self.uses.entry(name.clone()).or_default();
        let use_site = UseSite {
            kind,
            statement_id,
            span,
        };
        if UseKind::Declare == kind || UseKind::Init == kind {
            entry.push(BTreeSet::from([use_site]));
        } else {
            entry
                .last_mut()
                .ok_or(var_not_found_err(name, span, kind))?
                .insert(use_site);
        }

        Ok(())
    }

    pub fn merge(&mut self, other: UseMap) {
        for (name, sites) in other.uses {
            self.uses.entry(name).or_default().extend(sites);
        }
    }
}

/// An `@intrinsic.builtin` binding: the builtin it resolves to and the declared parameter types the
/// prelude gave it. The parameter types are the source of truth for checking call arguments, so an
/// ill-typed intrinsic call is caught at compile time rather than reaching the VM. Intrinsics are
/// never generic, so these types are concrete.
#[derive(Debug, Clone)]
struct IntrinsicBinding {
    builtin: Builtin,
    param_types: Vec<IntermediateType>,
}

#[derive(Debug, Clone)]
pub struct AnalysisContext {
    scopes: ScopeTree,
    current_scope: usize,
    stmt_counter: usize,
    var_counter: usize,
    /// Whether constant folding runs. Disabled by `--no-opt` so the runtime paths that folding would
    /// otherwise evaluate away (notably runtime string concatenation) are exercised.
    fold_constants: bool,
    var_type_map: VarTypeMap,
    var_const_map: VarConstValMap,
    errors: CompileErrorList,
    ir_output: Vec<IRInstruction>,
    typed_ir_output: Vec<TypedIRInstruction>,
    label_allocator: LabelAllocator,
    loop_break_labels: Vec<Label>,
    loop_continue_labels: Vec<Label>,
    /// The innermost enclosing loop's body scope, pushed with the loop labels. `break` and
    /// `continue` walk the scope chain up to it (inclusive) to release the iteration's live
    /// references before jumping, the loop-exit counterpart of the early-return drops.
    loop_body_scopes: Vec<usize>,
    var_reads: HashSet<usize>,
    var_assigns: HashMap<usize, usize>,
    /// Signatures of all functions, keyed by name, populated before lowering so calls can
    /// resolve forward references.
    function_table: HashMap<String, FuncSig>,
    /// Lenient function bodies, one per `fn`, filled during lowering and resolved into
    /// `functions` by `resolve_types`.
    functions_lenient: Vec<IrFunction<IntermediateType>>,
    /// Strict function units, the codegen-ready output.
    functions: Vec<TypedIrFunction>,
    /// Return type of the function currently being lowered, used as a hint for `return`.
    current_fn_ret: Option<IntermediateType>,
    /// Scope id of the function currently being lowered, whose parameters must be released on every
    /// `return` path (the scope-end drops land after the return and never run). `None` at top level.
    current_fn_scope: Option<usize>,
    /// Whether the function currently being lowered is a `Delete` finalizer. Its `self` must not be
    /// released on return: the runtime calls it on an already-dying object without retaining it, so a
    /// drop would underflow the count.
    current_fn_is_finalizer: bool,
    /// Nominal struct layouts and descriptor-id allocation for structs, arrays, and the list.
    layout: LayoutRegistry,
    /// Protocols in scope and which types conform to them.
    protocols: ProtocolRegistry,
    /// Overload resolution: each function name maps to its concrete overloads, used to pick the
    /// link name to call from the argument types. A non-overloaded name has a single entry whose
    /// link name is the name itself.
    overloads: HashMap<String, Vec<OverloadEntry>>,
    /// The statement id of the innermost enclosing loop during scope mapping, mirrored from the
    /// `repeated` parameter of `create_scopes_map_ast` so lowering paths that cannot receive that
    /// parameter (match arms reached through expression flattening) still see it. An assignment
    /// inside a loop must register as a loop write wherever it syntactically sits, or constant
    /// folding treats the loop condition as fixed and can fold an infinite loop.
    current_repeat: Option<usize>,
    /// Prelude-declared builtin bindings (`@intrinsic.builtin` on a `...`-stubbed declaration):
    /// the declared surface name maps to the native builtin it lowers to. Consulted before
    /// `Builtin::from_name`, which keeps only the compiler-dispatched intrinsics.
    intrinsic_bindings: HashMap<String, IntrinsicBinding>,
    /// Generic function templates, keyed by name. Instantiated per concrete type at call sites.
    generic_templates: HashMap<String, GenericTemplate>,
    /// Generic type templates, keyed by name. Instantiated per concrete type argument on use.
    generic_type_templates: HashMap<String, GenericTypeTemplate>,
    /// Generic enum templates, keyed by name. Instantiated per concrete argument set on use.
    enum_templates: HashMap<String, EnumTemplate>,
    /// Bare variant name to its generic enum template name (`Ok` -> `Result`), for resolving a
    /// variant constructor of a generic enum before the concrete instance exists.
    generic_variant_owner: HashMap<String, String>,
    /// Mangled names of generic instances already registered, so each is monomorphized once.
    instantiated: HashSet<String>,
    /// Instances awaiting body lowering, drained after the main pass (and refilled if an instance
    /// body calls further generics).
    pending_instances: Vec<PendingInstance>,
}

/// One concrete overload of a function name: the parameter types to match a call against, and the
/// unique link name (function-table key) the call lowers to.
#[derive(Debug, Clone)]
struct OverloadEntry {
    params: Vec<IntermediateType>,
    link: String,
}

/// A generic function awaiting instantiation: its type parameters, signature, and body.
#[derive(Debug, Clone)]
struct GenericTemplate {
    type_params: Vec<TypeParam>,
    params: Vec<Param>,
    ret: Option<IntermediateType>,
    body: Vec<ASTNodeContainer>,
    statement_id: usize,
}

/// A generic type declaration (`type Box[T]:`), instantiated per concrete type argument. Fields and
/// methods reference the type parameters, substituted at instantiation. Methods are kept here rather
/// than hoisted up front, since they are templates too.
#[derive(Debug, Clone)]
struct GenericTypeTemplate {
    type_params: Vec<TypeParam>,
    fields: Vec<StructField>,
    conformances: Vec<ConformanceRef>,
    methods: Vec<ASTNodeContainer>,
    statement_id: usize,
}

/// A generic enum declaration (`enum Result[T, E]:`), instantiated per concrete argument set on use.
/// Variant payloads reference the type parameters, substituted at instantiation. Stored now; read by
/// the instantiation path added with variant construction (Phase 2).
#[derive(Debug, Clone)]
#[allow(dead_code)]
struct EnumTemplate {
    type_params: Vec<TypeParam>,
    variants: Vec<EnumVariant>,
    conformances: Vec<ConformanceRef>,
    methods: Vec<ASTNodeContainer>,
    statement_id: usize,
}

/// A concrete instance of a generic function, with type parameters substituted, queued for lowering.
#[derive(Debug, Clone)]
struct PendingInstance {
    mangled: String,
    params: Vec<Param>,
    ret: Option<IntermediateType>,
    body: Vec<ASTNodeContainer>,
    statement_id: usize,
}

/// A function's resolved-enough signature for call sites and codegen registry order.
#[derive(Debug, Clone)]
pub struct FuncSig {
    pub id: FuncId,
    pub params: Vec<IntermediateType>,
    pub ret: Option<IntermediateType>,
}

impl AnalysisContext {
    pub fn new() -> Self {
        Self {
            scopes: ScopeTree::new(),
            current_scope: 0,
            stmt_counter: 0,
            var_counter: 0,
            fold_constants: true,
            var_type_map: VarTypeMap::new(),
            var_const_map: VarConstValMap::new(),
            errors: CompileErrorList::new(),
            ir_output: Vec::new(),
            typed_ir_output: Vec::new(),
            label_allocator: LabelAllocator::new(),
            loop_break_labels: Vec::new(),
            loop_continue_labels: Vec::new(),
            loop_body_scopes: Vec::new(),
            var_reads: HashSet::new(),
            var_assigns: HashMap::new(),
            function_table: HashMap::new(),
            functions_lenient: Vec::new(),
            functions: Vec::new(),
            current_fn_ret: None,
            current_fn_scope: None,
            current_fn_is_finalizer: false,
            protocols: ProtocolRegistry::new(),
            overloads: HashMap::new(),
            current_repeat: None,
            intrinsic_bindings: HashMap::new(),
            generic_templates: HashMap::new(),
            generic_type_templates: HashMap::new(),
            enum_templates: HashMap::new(),
            generic_variant_owner: HashMap::new(),
            instantiated: HashSet::new(),
            pending_instances: Vec::new(),
            layout: LayoutRegistry::new(),
        }
    }

    /// Layout of a nominal struct by name, if declared.
    pub fn struct_layout(&self, name: &str) -> Option<&StructLayout> {
        self.layout.struct_layout(name)
    }

    pub fn enum_layout(&self, name: &str) -> Option<&EnumLayout> {
        self.layout.enum_layout(name)
    }

    /// The runtime descriptor table, indexed by descriptor id, for the VM to manage objects
    /// (recursive release on free, finalizers, and element tracing). A type conforming to the
    /// `Delete` protocol has its `delete` method run as the finalizer, resolved here since it needs
    /// the protocol and function registries.
    pub fn descriptors(&self) -> Vec<Descriptor> {
        self.layout.descriptors(|name| {
            if self.protocols.conforms(name, DELETE_PROTOCOL) {
                self.function_table
                    .get(&method_fn_name(name, "delete"))
                    .map(|sig| sig.id.raw() as u64)
            } else {
                None
            }
        })
    }

    /// The strict function units (user `fn`s), in `FuncId` order after `MAIN_FUNC_ID`.
    pub fn functions(&self) -> &[TypedIrFunction] {
        &self.functions
    }

    pub fn ir(&self) -> &[IRInstruction] {
        &self.ir_output
    }

    pub fn protocols(&self) -> &ProtocolRegistry {
        &self.protocols
    }

    pub fn errors(&self) -> &CompileErrorList {
        &self.errors
    }

    pub fn errors_mut(&mut self) -> &mut CompileErrorList {
        &mut self.errors
    }

    pub fn typed_ir(&self) -> &[TypedIRInstruction] {
        &self.typed_ir_output
    }

    /// Wrap the resolved top-level IR as the `main` function unit. Once user functions are
    /// lowered (step 4) this returns the full set rather than just main.
    pub fn main_function(&self) -> TypedIrFunction {
        let var_count = function_var_count(&self.typed_ir_output, &[]);
        IrFunction {
            id: MAIN_FUNC_ID,
            name: "main".to_string(),
            params: Vec::new(),
            ret: None,
            body: self.typed_ir_output.clone(),
            var_count,
        }
    }

    pub fn var_type_map(&self) -> &VarTypeMap {
        &self.var_type_map
    }

    pub fn var_const_map(&mut self) -> &mut VarConstValMap {
        &mut self.var_const_map
    }

    pub fn var_count(&self) -> usize {
        self.var_counter
    }

    pub fn can_fold_var(&self, id: usize, statement_id: usize) -> bool {
        let repeat_entered_at = self.get_repeat_entered_at(id);

        if let Some(repeat_entered_at) = repeat_entered_at {
            statement_id < repeat_entered_at
        } else {
            true
        }
    }

    pub fn get_type(&self, id: usize) -> IntermediateType {
        self.var_type_map.get_type(id)
    }

    pub fn set_type(&mut self, id: usize, typ: IntermediateType, span: Span) {
        if let Err(error) = self.var_type_map.set_type(id, typ, span) {
            self.errors.push_error(error);
        }
    }

    pub fn set_last_accessed(&mut self, id: usize, accessed: usize) {
        self.var_type_map.set_last_accessed(id, accessed);
    }

    pub fn get_var_scope_id(&self, id: usize) -> Option<usize> {
        self.var_type_map.get_var_scope_id(id)
    }

    pub fn get_repeat_entered_at(&self, id: usize) -> Option<usize> {
        self.var_type_map.get_repeat_entered_at(id)
    }

    pub fn get_repeat_write_at(&self, id: usize) -> Option<usize> {
        self.var_type_map.get_repeat_write_at(id)
    }

    pub fn set_repeat_entered_at(&mut self, id: usize, entered: usize) {
        self.var_type_map.set_repeat_entered_at(id, entered);
    }

    pub fn set_repeat_write_at(&mut self, id: usize, written: usize) {
        self.var_type_map.set_repeat_write_at(id, written);
    }

    pub fn set_scope_id(&mut self, id: usize, scope_id: usize) {
        self.var_type_map.set_scope_id(id, scope_id);
    }
}

fn sync_irvar_type(ir_var: &mut IRVar, ctx: &AnalysisContext) {
    let id = ir_var.id();
    let correct_type = ctx.get_type(id);

    if ir_var.typ() != &correct_type {
        ir_var.set_type(correct_type);
    }
}

macro_rules! unwrap_or_push {
    ($result:expr, $ctx:expr, $span:expr) => {
        match $result {
            Ok(val) => val,
            Err(err) => {
                $ctx.errors.push_error(err);
                continue;
            }
        }
    };
}

/// Type-check, resolve, convert, and dead-code-eliminate one flat IR buffer (the body of a
/// function or of main). Diagnostics land on `ctx`; the result is the strict, codegen-ready IR.
fn resolve_ir_buffer(ctx: &mut AnalysisContext, ir: &[IRInstruction]) -> Vec<TypedIRInstruction> {
    let mut new_ir_output = Vec::with_capacity(ir.len());

    for instr in ir.iter() {
        let mut updated_instr = instr.clone();

        match &mut updated_instr.kind {
            IRStmt::Assign { target, value } => {
                // TODO handle unwraps
                let assign_type: IntermediateType =
                    unwrap_or_push!(value.typ(target.span()), ctx, target.span());
                let init_type: IntermediateType = ctx.get_type(target.id());
                let new_type: IntermediateType = if value.is_comparison() {
                    assign_type.clone()
                } else {
                    unwrap_or_push!(
                        init_type.try_apply_type_hint(&assign_type, target.span()),
                        ctx,
                        target.span()
                    )
                };
                if value.is_comparison() {
                    ctx.set_type(target.id(), IntermediateType::Boolean, target.span());
                } else {
                    ctx.set_type(target.id(), new_type, target.span());
                }
                sync_irvar_type(target, ctx);

                if let IRExpr::Var(var) = value {
                    sync_irvar_type(var, ctx);
                } else if let IRExpr::Binary { left, right, .. } = value {
                    sync_irvar_type(left, ctx);
                    sync_irvar_type(right, ctx);
                } else if let IRExpr::Unary { expr, .. } = value {
                    sync_irvar_type(expr, ctx);
                }

                if matches!(target.typ(), IntermediateType::Indeterminate) {
                    ctx.errors.push_error(CompileError::untyped_variable(
                        format!("{target}"),
                        instr.span,
                    ));
                }
            }

            IRStmt::Drop { target, .. } => {
                sync_irvar_type(target, ctx);
            }

            IRStmt::JumpIf { condition, .. } | IRStmt::JumpIfNot { condition, .. } => {
                sync_irvar_type(condition, ctx);
                require_boolean(ctx, &condition.typ().clone(), instr.span);
            }

            IRStmt::Call { args, dest, .. } => {
                for arg in args {
                    sync_irvar_type(arg, ctx);
                }
                sync_irvar_type(dest, ctx);
            }

            IRStmt::CallBuiltin { args, dest, .. } => {
                for arg in args {
                    sync_irvar_type(arg, ctx);
                }
                if let Some(dest) = dest {
                    sync_irvar_type(dest, ctx);
                }
            }

            IRStmt::StructNew { dest, args, .. } => {
                sync_irvar_type(dest, ctx);
                for arg in args {
                    sync_irvar_type(arg, ctx);
                }
            }

            IRStmt::ArrayNew { dest, elements, .. } => {
                sync_irvar_type(dest, ctx);
                for elem in elements {
                    sync_irvar_type(elem, ctx);
                }
            }

            IRStmt::FieldGet { dest, base, .. } => {
                sync_irvar_type(dest, ctx);
                sync_irvar_type(base, ctx);
            }

            IRStmt::FieldSet { base, value, .. } => {
                sync_irvar_type(base, ctx);
                sync_irvar_type(value, ctx);
            }

            IRStmt::Return { value } => {
                if let Some(var) = value {
                    sync_irvar_type(var, ctx);
                }
            }

            IRStmt::Label(_) | IRStmt::Jump { .. } => {}
        }

        new_ir_output.push(updated_instr);
    }

    let typed_ir = match new_ir_output
        .iter()
        .map(|v: &IRInstruction| v.to_typed_ir_instruction(ctx))
        .collect::<Result<Vec<_>, CompileError>>()
    {
        Ok(v) => v,
        Err(error) => {
            ctx.errors.push_error(error);
            Vec::new()
        }
    };

    perform_dead_code_elimination(&typed_ir)
}

fn resolve_types(ctx: &mut AnalysisContext) {
    let main_ir = ctx.ir_output.clone();
    ctx.typed_ir_output = resolve_ir_buffer(ctx, &main_ir);

    // Each user function resolves over the same global type and const maps (var ids are unique
    // across the program), so a function body resolves exactly like main.
    let lenient = std::mem::take(&mut ctx.functions_lenient);
    let mut typed_funcs = Vec::with_capacity(lenient.len());
    for lf in &lenient {
        let body = resolve_ir_buffer(ctx, &lf.body);

        let mut params = Vec::with_capacity(lf.params.len());
        for p in &lf.params {
            match p.typ.try_to_processed(p.span) {
                Ok(typ) => params.push(IrParam {
                    name: p.name.clone(),
                    id: p.id,
                    typ,
                    span: p.span,
                }),
                Err(e) => ctx.errors.push_error(e),
            }
        }

        let ret = match &lf.ret {
            Some(r) => match r.try_to_processed(Span::default()) {
                Ok(r) => Some(r),
                Err(e) => {
                    ctx.errors.push_error(e);
                    None
                }
            },
            None => None,
        };

        let var_count = function_var_count(&body, &params);
        typed_funcs.push(TypedIrFunction {
            id: lf.id,
            name: lf.name.clone(),
            params,
            ret,
            body,
            var_count,
        });
    }
    ctx.functions = typed_funcs;
}

/// Liveness for dead-code elimination: the set of variable ids read by a real instruction. A
/// `Drop` is deliberately not treated as a use, so a value that nothing else reads stays dead even
/// though it is dropped, and its definition and its drop are removed together. An assign only
/// propagates liveness to its inputs when the assign itself survives, so a chain feeding only a
/// dead temp dies as a unit (this matters once constant folding rewrites `t = a + b` into a single
/// constant, leaving the operand temps with no readers).
fn compute_live_set(typed_ir: &[TypedIRInstruction]) -> HashSet<usize> {
    let mut live = HashSet::new();
    for instr in typed_ir.iter().rev() {
        match &instr.kind {
            TypedIRStmt::Assign { target, value } => {
                if !target.is_temp() || live.contains(&target.id()) {
                    live.extend(value.read_vars());
                }
            }
            TypedIRStmt::JumpIf { condition, .. } | TypedIRStmt::JumpIfNot { condition, .. } => {
                live.insert(condition.id());
            }
            TypedIRStmt::Drop { .. } => {}
            TypedIRStmt::Call { args, dest, .. } => {
                for arg in args {
                    live.insert(arg.id());
                }
                live.insert(dest.id()); // assume the return is used
            }
            TypedIRStmt::CallBuiltin { args, .. } => {
                for arg in args {
                    live.insert(arg.id());
                }
            }
            TypedIRStmt::StructNew { dest, args, .. } => {
                live.insert(dest.id());
                for arg in args {
                    live.insert(arg.id());
                }
            }
            TypedIRStmt::ArrayNew { dest, elements, .. } => {
                live.insert(dest.id());
                for elem in elements {
                    live.insert(elem.id());
                }
            }
            TypedIRStmt::FieldGet { dest, base, .. } => {
                live.insert(dest.id());
                live.insert(base.id());
            }
            TypedIRStmt::FieldSet { base, value, .. } => {
                live.insert(base.id());
                live.insert(value.id());
            }
            TypedIRStmt::Return { value: Some(var) } => {
                live.insert(var.id());
            }
            _ => {}
        }
    }
    live
}

/// The number of distinct variables a function actually references, over its body and parameters.
/// This is the register pressure the spill decision cares about, and it must be per function: using
/// the whole program's variable count made every function look large enough to need a spill table,
/// which (allocated per call and not freed on return) leaked on every call.
fn function_var_count(body: &[TypedIRInstruction], params: &[IrParam<ProcessedType>]) -> usize {
    let mut vars: HashSet<usize> = HashSet::new();
    for p in params {
        vars.insert(p.id);
    }
    for instr in body {
        match &instr.kind {
            TypedIRStmt::Assign { target, value } => {
                vars.insert(target.id());
                vars.extend(value.read_vars());
            }
            TypedIRStmt::Drop { target, .. } => {
                vars.insert(target.id());
            }
            TypedIRStmt::JumpIf { condition, .. } | TypedIRStmt::JumpIfNot { condition, .. } => {
                vars.insert(condition.id());
            }
            TypedIRStmt::Call { args, dest, .. } => {
                vars.insert(dest.id());
                vars.extend(args.iter().map(|a| a.id()));
            }
            TypedIRStmt::CallBuiltin { args, dest, .. } => {
                if let Some(d) = dest {
                    vars.insert(d.id());
                }
                vars.extend(args.iter().map(|a| a.id()));
            }
            TypedIRStmt::StructNew { dest, args, .. } => {
                vars.insert(dest.id());
                vars.extend(args.iter().map(|a| a.id()));
            }
            TypedIRStmt::ArrayNew { dest, elements, .. } => {
                vars.insert(dest.id());
                vars.extend(elements.iter().map(|e| e.id()));
            }
            TypedIRStmt::FieldGet { dest, base, .. } => {
                vars.insert(dest.id());
                vars.insert(base.id());
            }
            TypedIRStmt::FieldSet { base, value, .. } => {
                vars.insert(base.id());
                vars.insert(value.id());
            }
            TypedIRStmt::Return { value: Some(var) } => {
                vars.insert(var.id());
            }
            _ => {}
        }
    }
    vars.len()
}

fn perform_dead_code_elimination(typed_ir: &[TypedIRInstruction]) -> Vec<TypedIRInstruction> {
    // Liveness is computed up front so a drop's fate mirrors its definition's: a dead temp's assign
    // and its drop are both removed. Deciding the drop during the same reverse walk that computes
    // liveness cannot work, because a temp's later real uses are seen only after its drop, which
    // would keep the drop (a DecRef) of a value whose allocation was elided.
    let live = compute_live_set(typed_ir);

    let mut result = Vec::with_capacity(typed_ir.len());
    for instr in typed_ir {
        let keep = match &instr.kind {
            TypedIRStmt::Assign { target, .. } | TypedIRStmt::Drop { target, .. } => {
                !target.is_temp() || live.contains(&target.id())
            }
            _ => true,
        };
        if keep {
            result.push(instr.clone());
        }
    }
    result
}

/// Hoist methods written in a type body out to top-level functions, so they reuse the whole
/// function pipeline (registry, `CallFn`, lowering, codegen). Each method becomes a `FunctionDef`
/// named `Type.method` whose `self` parameter is typed as the owning type. Per the design, a method
/// is a function whose first parameter is `self`.
fn hoist_methods(ast: &[ASTNodeContainer], ctx: &mut AnalysisContext) -> Vec<ASTNodeContainer> {
    let mut out: Vec<ASTNodeContainer> = Vec::with_capacity(ast.len());
    let mut hoisted: Vec<ASTNodeContainer> = Vec::new();

    for node_c in ast {
        match &node_c.node {
            // A generic type's methods are templates too, hoisted per instance during
            // monomorphization, so they are not hoisted here.
            ASTNode::StructDef { type_params, .. } if !type_params.is_empty() => {}
            ASTNode::StructDef { name, methods, .. } | ASTNode::ExtendDef { type_name: name, methods, .. } => {
                for m in methods {
                    if let Some(hoisted_fn) = hoist_one_method(name, m, ctx) {
                        hoisted.push(hoisted_fn);
                    }
                }
            }
            _ => {}
        }
        out.push(node_c.clone());
    }

    out.extend(hoisted);
    out
}

/// Turn one method node into a top-level `FunctionDef` named `Type.method`, typing its `self`.
fn hoist_one_method(
    type_name: &str,
    m: &ASTNodeContainer,
    ctx: &mut AnalysisContext,
) -> Option<ASTNodeContainer> {
    let ASTNode::FunctionDef {
        name: method_name,
        params,
        ret,
        body,
        decorators,
        is_stub,
        ..
    } = &m.node
    else {
        return None;
    };

    let mut params = params.clone();
    match params.first_mut() {
        Some(p) if p.name == "self" => {
            p.ty = IntermediateType::Custom {
                name: type_name.to_string(),
            };
        }
        _ => {
            ctx.errors.push_error(CompileError::unexpected_error(
                format!(
                    "method '{method_name}' on type '{type_name}' must take 'self' as its first parameter"
                ),
                m.span,
            ));
        }
    }

    Some(ASTNodeContainer {
        node: ASTNode::FunctionDef {
            name: method_fn_name(type_name, method_name),
            type_params: Vec::new(),
            params,
            ret: ret.clone(),
            body: body.clone(),
            decorators: decorators.clone(),
            is_stub: *is_stub,
        },
        span: m.span,
        statement_id: m.statement_id,
    })
}

/// Record protocol declarations: each protocol's required methods, with the explicit parameter
/// types (dropping `self`) and the return type. A conforming type must provide a matching method. The
/// built-in `Delete` protocol is already seeded in the registry.
fn collect_protocol_decls(ast: &[ASTNodeContainer], ctx: &mut AnalysisContext) {
    for node_c in ast {
        if let ASTNode::ProtocolDef { name, type_params, methods } = &node_c.node {
            let methods = methods
                .iter()
                .map(|m| ProtocolMethod {
                    name: m.name.clone(),
                    params: m
                        .params
                        .iter()
                        .filter(|p| p.name != "self")
                        .map(|p| p.ty.clone())
                        .collect(),
                    ret: m.ret.clone(),
                    span: m.span,
                })
                .collect();
            if !ctx.protocols.register_protocol(name.clone(), type_params.clone(), methods) {
                ctx.errors.push_error(CompileError::unexpected_error(
                    format!("protocol '{name}' is already defined"),
                    node_c.span,
                ));
            }
        }
    }
}

/// Check declared conformances (from `type` headers and `extend` blocks): every protocol must
/// exist, every required method must be provided by the type with a matching signature, and the
/// conformance is recorded. Nominal, by name. The ownership gate (a conformance requires local
/// ownership of the type or the protocol) is trivially satisfied in a single program where
/// everything is local, and is enforced once modules exist.
fn check_conformances(ast: &[ASTNodeContainer], ctx: &mut AnalysisContext) {
    let mut requests: Vec<(String, ConformanceRef, Span)> = Vec::new();
    for node_c in ast {
        match &node_c.node {
            // A generic template's conformances reference its own type parameters
            // (`ArrayIter[T](Iterator[T])`) and are checked per instance at instantiation, where
            // the parameters are bound.
            ASTNode::StructDef { name, type_params, conformances, .. }
                if type_params.is_empty() =>
            {
                for p in conformances {
                    requests.push((name.clone(), p.clone(), node_c.span));
                }
            }
            ASTNode::EnumDef { name, type_params, conformances, .. }
                if type_params.is_empty() =>
            {
                for p in conformances {
                    requests.push((name.clone(), p.clone(), node_c.span));
                }
            }
            ASTNode::ExtendDef { type_name, conformances, .. } => {
                // The extend target must be a known type. The full ownership gate (inherent methods
                // require owning the type, conformance requires owning the type or the protocol) is
                // trivial in a single program where everything is local, and is enforced once
                // modules give types a qualified identity.
                if !ctx.layout.contains(type_name) {
                    ctx.errors.push_error(CompileError::unexpected_error(
                        format!("cannot extend unknown type '{type_name}'"),
                        node_c.span,
                    ));
                }
                for p in conformances {
                    requests.push((type_name.clone(), p.clone(), node_c.span));
                }
            }
            _ => {}
        }
    }

    for (type_name, cref, span) in requests {
        if !ctx.layout.contains(&type_name) {
            ctx.errors.push_error(CompileError::unexpected_error(
                format!("unknown type '{type_name}'"),
                span,
            ));
            continue;
        }
        verify_conformance(ctx, &type_name, &cref, span);
    }
}

/// Check one type against one protocol reference, substituting the reference's type arguments into
/// the protocol's method signatures, and record the conformance when it holds. The recorded name is
/// the bare protocol (what `T: Bound` checks consult) plus the mangled instance
/// (`Iterator$Int`) when the reference carries arguments. Shared by concrete-type checking and by
/// generic instantiation, which calls it with the template's bindings already substituted into the
/// reference.
fn verify_conformance(
    ctx: &mut AnalysisContext,
    type_name: &str,
    cref: &ConformanceRef,
    span: Span,
) {
    let Some(decl) = ctx.protocols.protocol_decl(&cref.name).cloned() else {
        ctx.errors.push_error(CompileError::unexpected_error(
            format!("unknown protocol '{}'", cref.name),
            span,
        ));
        return;
    };

    if decl.type_params.len() != cref.args.len() {
        ctx.errors.push_error(CompileError::unexpected_error(
            format!(
                "protocol '{}' takes {} type argument(s), but the reference '{}' supplies {}",
                cref.name,
                decl.type_params.len(),
                cref.pretty(),
                cref.args.len()
            ),
            span,
        ));
        return;
    }

    // Bind the protocol's parameters to the reference's arguments, normalized so a generic
    // argument (`Box[Int]`) matches the mangled form method signatures use.
    let mut bindings: HashMap<String, IntermediateType> = HashMap::new();
    for (tp, arg) in decl.type_params.iter().zip(cref.args.iter()) {
        bindings.insert(tp.name.clone(), mangle_declared_type(ctx, arg));
    }

    for m in &decl.methods {
        // Normalize like method registration does: a concrete generic instance in a protocol
        // signature (`Result[Response, Error]`) must compare in its mangled form, since that is
        // how the conforming type's methods record it. Without this, only type-parameter
        // positions matched and any protocol naming a generic instance directly was
        // unsatisfiable.
        let expected_params: Vec<IntermediateType> = m
            .params
            .iter()
            .map(|t| mangle_declared_type(ctx, &substitute_type(t, &bindings)))
            .collect();
        let expected_ret = m
            .ret
            .as_ref()
            .map(|t| mangle_declared_type(ctx, &substitute_type(t, &bindings)));

        // Some overload of `Type.method` must match: same explicit parameter types (after `self`)
        // and the same return type.
        let base = method_fn_name(type_name, &m.name);
        let entries = ctx.overloads.get(&base).cloned().unwrap_or_default();
        let satisfied = entries.iter().any(|e| {
            let explicit: Vec<IntermediateType> = e.params.iter().skip(1).cloned().collect();
            explicit == expected_params
                && ctx
                    .function_table
                    .get(&e.link)
                    .is_some_and(|s| s.ret == expected_ret)
        });
        if !satisfied {
            let params_text = expected_params
                .iter()
                .map(|t| t.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let ret_text = expected_ret
                .as_ref()
                .map(|t| format!(" -> {t}"))
                .unwrap_or_default();
            ctx.errors.push_error(CompileError::unexpected_error(
                format!(
                    "type '{type_name}' does not conform to protocol '{}': missing method '{}(self{}{params_text}){ret_text}'",
                    cref.pretty(),
                    m.name,
                    if params_text.is_empty() { "" } else { ", " },
                ),
                span,
            ));
        }
    }

    ctx.protocols.record_conformance(type_name, &cref.name);
    if !cref.args.is_empty() {
        let mangled = mangle_instance(&cref.name, &decl.type_params, &bindings);
        ctx.protocols.record_conformance(type_name, &mangled);
    }
}

/// Options controlling analysis. `fold_constants` is off under `--no-opt`, so runtime paths that
/// folding would otherwise evaluate away (notably runtime string concatenation) run instead.
#[derive(Debug, Clone, Copy)]
pub struct AnalysisOptions {
    pub fold_constants: bool,
}

impl Default for AnalysisOptions {
    fn default() -> Self {
        Self {
            fold_constants: true,
        }
    }
}

pub fn analyze_ast(ast: &[ASTNodeContainer]) -> AnalysisContext {
    analyze_ast_with_opts(ast, AnalysisOptions::default())
}

pub fn analyze_ast_with_opts(ast: &[ASTNodeContainer], opts: AnalysisOptions) -> AnalysisContext {
    let mut ctx = AnalysisContext::new();
    ctx.fold_constants = opts.fold_constants;

    // Prepend the prelude (library types and functions, such as `Range`/`range`) so it is analyzed
    // and compiled with the program. Iteration syntax desugars to calls into it. A prelude that
    // fails to parse is a compiler build defect: one loud internal error, never partial inclusion
    // (partial prelude nodes once cascaded into dozens of nonsense diagnostics).
    let mut combined = match crate::prelude::prelude_ast() {
        Ok(nodes) => nodes,
        Err(msg) => {
            ctx.errors.push_error(CompileError::internal_compiler_error(msg));
            Vec::new()
        }
    };
    combined.extend_from_slice(ast);

    // Methods in type bodies and `extend` blocks become mangled top-level functions before any pass
    // runs, so the rest of the pipeline treats them as ordinary functions taking `self`.
    let expanded = hoist_methods(&combined, &mut ctx);
    let ast = &expanded;

    collect_struct_decls(ast, &mut ctx);
    // Enum variants register as struct-like layouts too, so they must take their dense descriptor
    // ids before the boundary is frozen.
    collect_enum_decls(ast, &mut ctx);
    // Dynamically discovered descriptors (arrays, the list, generic type instances) take ids after
    // the up-front struct descriptors.
    ctx.layout.seed_dynamic_ids();
    collect_protocol_decls(ast, &mut ctx);
    collect_function_decls(ast, &mut ctx);
    check_conformances(ast, &mut ctx);

    create_scopes_map_ast(ast, &mut ctx, None);

    // Lower the generic instances discovered during the main pass. Lowering an instance can call
    // further generics, which queue more instances, so drain until the worklist is empty.
    while let Some(inst) = ctx.pending_instances.pop() {
        lower_function_unit(
            &mut ctx,
            &inst.mangled,
            &inst.params,
            &inst.ret,
            &inst.body,
            inst.statement_id,
        );
    }

    resolve_types(&mut ctx);

    ctx
}

/// Record every nominal struct layout before lowering, so construction and field access resolve
/// forward references. Each struct gets a descriptor id and per-field byte offsets.
fn collect_struct_decls(ast: &[ASTNodeContainer], ctx: &mut AnalysisContext) {
    for node_c in ast {
        if let ASTNode::StructDef { name, type_params, fields, conformances, methods } = &node_c.node {
            // A generic type is a template, instantiated per concrete argument on use, not a concrete
            // layout.
            if !type_params.is_empty() {
                if ctx.generic_type_templates.contains_key(name) {
                    ctx.errors.push_error(CompileError::unexpected_error(
                        format!("generic type '{name}' is already defined"),
                        node_c.span,
                    ));
                    continue;
                }
                ctx.generic_type_templates.insert(
                    name.clone(),
                    GenericTypeTemplate {
                        type_params: type_params.clone(),
                        fields: fields.clone(),
                        conformances: conformances.clone(),
                        methods: methods.clone(),
                        statement_id: node_c.statement_id,
                    },
                );
                continue;
            }
            if ctx.layout.contains(name) {
                ctx.errors.push_error(CompileError::unexpected_error(
                    format!("type '{name}' is already defined"),
                    node_c.span,
                ));
                continue;
            }

            let layout_fields = fields
                .iter()
                .enumerate()
                .map(|(i, f): (usize, &StructField)| StructFieldLayout {
                    name: f.name.clone(),
                    typ: f.ty.clone(),
                    offset: OBJECT_HEADER_SIZE + i * std::mem::size_of::<u64>(),
                })
                .collect();

            let id = ctx.layout.struct_count();
            ctx.layout.insert_struct(
                name.clone(),
                StructLayout {
                    id,
                    fields: layout_fields,
                },
            );
        }
    }
}

/// Record every enum before lowering. A non-generic enum registers each variant as a struct-like
/// layout (keyed `Enum.Variant`) with its own dense descriptor id, plus an enum layout listing the
/// variants and a bare-name index for resolving `Ok(..)`. A generic enum is stored as a template,
/// instantiated per concrete argument set on use (Phase 2).
fn collect_enum_decls(ast: &[ASTNodeContainer], ctx: &mut AnalysisContext) {
    for node_c in ast {
        if let ASTNode::EnumDef { name, type_params, variants, conformances, methods } = &node_c.node
        {
            if !type_params.is_empty() {
                if ctx.enum_templates.contains_key(name) {
                    ctx.errors.push_error(CompileError::unexpected_error(
                        format!("generic enum '{name}' is already defined"),
                        node_c.span,
                    ));
                    continue;
                }
                for variant in variants {
                    if let Some(owner) = ctx.generic_variant_owner.get(&variant.name) {
                        ctx.errors.push_error(CompileError::unexpected_error(
                            format!(
                                "variant '{}' is already defined by enum '{}'",
                                variant.name, owner
                            ),
                            node_c.span,
                        ));
                        continue;
                    }
                    ctx.generic_variant_owner
                        .insert(variant.name.clone(), name.clone());
                }
                ctx.enum_templates.insert(
                    name.clone(),
                    EnumTemplate {
                        type_params: type_params.clone(),
                        variants: variants.clone(),
                        conformances: conformances.clone(),
                        methods: methods.clone(),
                        statement_id: node_c.statement_id,
                    },
                );
                continue;
            }
            if ctx.layout.contains_enum(name) || ctx.layout.contains(name) {
                ctx.errors.push_error(CompileError::unexpected_error(
                    format!("type '{name}' is already defined"),
                    node_c.span,
                ));
                continue;
            }
            register_concrete_enum(ctx, name, variants, node_c.span);
        }
    }
}

/// Register a non-generic (or already-substituted) enum: one struct-like layout per variant plus the
/// enum layout. Reports a clear error if a variant name is already used by another enum.
fn register_concrete_enum(
    ctx: &mut AnalysisContext,
    name: &str,
    variants: &[EnumVariant],
    span: Span,
) {
    let mut variant_layouts = Vec::with_capacity(variants.len());
    for variant in variants {
        if let Some((owner, _)) = ctx.layout.variant_owner(&variant.name) {
            ctx.errors.push_error(CompileError::unexpected_error(
                format!(
                    "variant '{}' is already defined by enum '{}'",
                    variant.name, owner
                ),
                span,
            ));
            continue;
        }
        let struct_name = variant_struct_name(name, &variant.name);
        let fields = variant
            .payload
            .iter()
            .enumerate()
            .map(|(i, ty)| StructFieldLayout {
                name: variant_field_name(i),
                typ: ty.clone(),
                offset: OBJECT_HEADER_SIZE + i * std::mem::size_of::<u64>(),
            })
            .collect();
        let id = ctx.layout.struct_count();
        ctx.layout
            .insert_struct(struct_name.clone(), StructLayout { id, fields });
        variant_layouts.push(EnumVariantLayout {
            name: variant.name.clone(),
            struct_name,
        });
    }
    ctx.layout.insert_enum(EnumLayout {
        name: name.to_string(),
        variants: variant_layouts,
    });
}

/// Process a declaration's metadata decorators during declaration collection. Returns true when
/// the declaration was consumed here (an intrinsic binding, or invalid enough that no function
/// should be registered), false when it is an ordinary function the caller registers as usual.
///
/// The pairing rules are two halves of one statement: a `...` stub body requires an
/// `@intrinsic.builtin` decorator (nothing else says where the implementation lives), and the
/// decorator requires the stub (a real body under it would contradict it).
fn process_declaration_decorators(
    name: &str,
    type_params: &[TypeParam],
    params: &[Param],
    ret: &Option<IntermediateType>,
    decorators: &[Decorator],
    is_stub: bool,
    span: Span,
    ctx: &mut AnalysisContext,
) -> bool {
    // Every decorator is compiler-reserved for now; the only member is the intrinsic binding.
    let mut intrinsic: Option<&Decorator> = None;
    for d in decorators {
        if d.name == "intrinsic.builtin" {
            if intrinsic.is_some() {
                ctx.errors.push_error(CompileError::unexpected_error(
                    format!("'{name}' has more than one @intrinsic.builtin decorator"),
                    d.span,
                ));
                return true;
            }
            intrinsic = Some(d);
        } else {
            ctx.errors.push_error(CompileError::unexpected_error(
                format!(
                    "unknown decorator '@{}'; the only decorator currently supported is @intrinsic.builtin",
                    d.name
                ),
                d.span,
            ));
        }
    }

    let Some(dec) = intrinsic else {
        if is_stub {
            ctx.errors.push_error(CompileError::unexpected_error(
                format!(
                    "'{name}' has a '...' stub body but no @intrinsic.builtin decorator saying where the implementation lives"
                ),
                span,
            ));
            return true;
        }
        return false;
    };

    if !is_stub {
        ctx.errors.push_error(CompileError::unexpected_error(
            format!(
                "'{name}' is declared @intrinsic.builtin, so its body must be the '...' stub; the implementation lives in the compile target, not here"
            ),
            span,
        ));
        return true;
    }
    if !type_params.is_empty() {
        ctx.errors.push_error(CompileError::unexpected_error(
            format!("intrinsic '{name}' cannot be generic; intrinsics bind one concrete signature"),
            span,
        ));
        return true;
    }

    // The bound symbol: the optional positional string, defaulting to the declared name.
    let symbol = match dec.args.as_slice() {
        [] => name.to_string(),
        [DecoratorArg::Str(s)] => s.clone(),
        _ => {
            ctx.errors.push_error(CompileError::unexpected_error(
                "@intrinsic.builtin takes at most one positional string, the symbol to bind"
                    .to_string(),
                dec.span,
            ));
            return true;
        }
    };
    let Some(builtin) = Builtin::from_symbol(&symbol) else {
        ctx.errors.push_error(CompileError::unexpected_error(
            format!("no intrinsic named '{symbol}' exists in this compile target"),
            dec.span,
        ));
        return true;
    };

    // The declared signature must agree with the intrinsic it binds, so the prelude declaration
    // stays the single visible truth and cannot silently drift from the implementation.
    if let Some(expected) = builtin.arity() {
        if params.len() != expected {
            ctx.errors.push_error(CompileError::unexpected_error(
                format!(
                    "intrinsic '{symbol}' takes {expected} argument(s), but '{name}' declares {}",
                    params.len()
                ),
                span,
            ));
            return true;
        }
    }
    let declared_ret = ret.as_ref().map(|t| resolve_declared_type(ctx, t, span));
    if declared_ret != builtin.ret_type() {
        ctx.errors.push_error(CompileError::unexpected_error(
            format!(
                "the declared return type of '{name}' does not match intrinsic '{symbol}'"
            ),
            span,
        ));
        return true;
    }

    // Record the declared parameter types so an ill-typed call to this intrinsic is caught against
    // the prelude signature. Intrinsics are never generic, so each resolves to a concrete type.
    let param_types = params
        .iter()
        .map(|p| resolve_declared_type(ctx, &p.ty, p.span))
        .collect();
    ctx.intrinsic_bindings.insert(
        name.to_string(),
        IntrinsicBinding {
            builtin,
            param_types,
        },
    );
    true
}

/// Record every function signature before lowering so calls can resolve forward references.
/// `FuncId` 0 is reserved for main, so user functions are numbered from 1 in source order.
fn collect_function_decls(ast: &[ASTNodeContainer], ctx: &mut AnalysisContext) {
    for node_c in ast {
        if let ASTNode::FunctionDef {
            name,
            type_params,
            params,
            ret,
            body,
            decorators,
            is_stub,
        } = &node_c.node
        {
            // An intrinsic binding registers no user function: calls to it lower directly to the
            // bound builtin. Invalid decorator pairings are also consumed here, already reported.
            if process_declaration_decorators(
                name,
                type_params,
                params,
                ret,
                decorators,
                *is_stub,
                node_c.span,
                ctx,
            ) {
                continue;
            }
            // Generic functions are templates, not concrete signatures: store them for
            // instantiation rather than registering and lowering them directly. A name may have both
            // a generic template and concrete overloads (the specialization case), so this only
            // rejects a duplicate generic.
            if !type_params.is_empty() {
                if ctx.generic_templates.contains_key(name) {
                    ctx.errors.push_error(CompileError::unexpected_error(
                        format!("generic function '{name}' is already defined"),
                        node_c.span,
                    ));
                    continue;
                }
                ctx.generic_templates.insert(
                    name.clone(),
                    GenericTemplate {
                        type_params: type_params.clone(),
                        params: params.clone(),
                        ret: ret.clone(),
                        body: body.clone(),
                        statement_id: node_c.statement_id,
                    },
                );
                continue;
            }

            // A concrete function or method (methods arrive here mangled as `Type.method`). Both may
            // be overloaded by parameter types; a duplicate is one with the exact same types. A
            // generic parameter type (`o: Option[Int]`) is monomorphized so it matches the concrete
            // argument type at call sites.
            let param_types: Vec<IntermediateType> = params
                .iter()
                .map(|p| resolve_declared_type(ctx, &p.ty, p.span))
                .collect();

            if let Some(existing) = ctx.overloads.get(name) {
                if existing.iter().any(|e| e.params == param_types) {
                    ctx.errors.push_error(CompileError::unexpected_error(
                        format!("function '{name}' is already defined with these parameter types"),
                        node_c.span,
                    ));
                    continue;
                }
            }

            // The first occurrence of a name keeps the name itself as its link name; later overloads
            // mangle in their parameter types so each has a distinct function-table entry.
            let link = if ctx.function_table.contains_key(name) {
                mangle_overload(name, &param_types)
            } else {
                name.clone()
            };
            // Resolve the return type before assigning this function's id: a generic return
            // (`-> Result[Int, E]`) instantiates the type and may register its methods, which take
            // the next function ids. Computing the id first would collide this function with one of
            // those methods.
            let ret_ty = ret
                .as_ref()
                .map(|t| resolve_declared_type(ctx, t, node_c.span));
            let id = FuncId::new(ctx.function_table.len() + 1);
            ctx.function_table.insert(
                link.clone(),
                FuncSig {
                    id,
                    params: param_types.clone(),
                    ret: ret_ty,
                },
            );
            ctx.overloads.entry(name.clone()).or_default().push(OverloadEntry {
                params: param_types,
                link,
            });
        }
    }
}

/// The link name a function definition lowers to, resolved from its parameter types through the
/// overload table (the name itself when it is not overloaded). Parameter types are mangled the same
/// way the overload table stored them, so a generic parameter (`o: Option[Int]`) matches.
fn def_link_name(ctx: &AnalysisContext, name: &str, params: &[Param]) -> String {
    let param_types: Vec<IntermediateType> =
        params.iter().map(|p| mangle_declared_type(ctx, &p.ty)).collect();
    ctx.overloads
        .get(name)
        .and_then(|es| es.iter().find(|e| e.params == param_types))
        .map(|e| e.link.clone())
        .unwrap_or_else(|| name.to_string())
}

/// The concrete type a generic instance name denotes, without instantiating (read-only mirror of
/// `resolve_declared_type`). The instance is expected to already be registered, so this only mangles
/// `Generic { name, args }` to `Custom { name$args }`. Non-generic types pass through.
fn mangle_declared_type(ctx: &AnalysisContext, typ: &IntermediateType) -> IntermediateType {
    let IntermediateType::Generic { name, args } = typ else {
        return typ.clone();
    };
    let type_params = if let Some(t) = ctx.generic_type_templates.get(name) {
        &t.type_params
    } else if let Some(t) = ctx.enum_templates.get(name) {
        &t.type_params
    } else {
        return typ.clone();
    };
    if type_params.len() != args.len() {
        return typ.clone();
    }
    let bindings: HashMap<String, IntermediateType> = type_params
        .iter()
        .zip(args.iter())
        .map(|(tp, arg)| (tp.name.clone(), mangle_declared_type(ctx, arg)))
        .collect();
    IntermediateType::Custom {
        name: mangle_instance(name, type_params, &bindings),
    }
}

/// Register a concrete signature for a monomorphized instance and queue its body for lowering, once
/// per instance. Returns the mangled instance name to call.
fn instantiate_generic(
    ctx: &mut AnalysisContext,
    template_name: &str,
    bindings: &HashMap<String, IntermediateType>,
    span: Span,
) -> Option<String> {
    let template = ctx.generic_templates.get(template_name)?.clone();

    // Check each type parameter satisfies its bounds against the concrete type.
    for tp in &template.type_params {
        let Some(concrete) = bindings.get(&tp.name) else {
            continue;
        };
        for bound in &tp.bounds {
            let conforms = match concrete {
                IntermediateType::Custom { name } => ctx.protocols.conforms(name, bound),
                _ => false,
            };
            if !conforms {
                ctx.errors.push_error(CompileError::unexpected_error(
                    format!(
                        "type '{concrete}' does not satisfy bound '{bound}' on '{}'",
                        tp.name
                    ),
                    span,
                ));
            }
        }
    }

    let mangled = mangle_instance(template_name, &template.type_params, bindings);
    if ctx.instantiated.contains(&mangled) {
        return Some(mangled);
    }
    ctx.instantiated.insert(mangled.clone());

    let params: Vec<Param> = template
        .params
        .iter()
        .map(|p| Param {
            name: p.name.clone(),
            ty: substitute_type(&p.ty, bindings),
            span: p.span,
        })
        .collect();
    let ret = template.ret.as_ref().map(|t| substitute_type(t, bindings));

    let id = FuncId::new(ctx.function_table.len() + 1);
    ctx.function_table.insert(
        mangled.clone(),
        FuncSig {
            id,
            params: params.iter().map(|p| p.ty.clone()).collect(),
            ret: ret.clone(),
        },
    );

    ctx.pending_instances.push(PendingInstance {
        mangled: mangled.clone(),
        params,
        ret,
        body: template.body.clone(),
        statement_id: template.statement_id,
    });

    Some(mangled)
}

/// Instantiate a generic function for a call (or spawn) with the given concrete argument types:
/// infer each type parameter from the parameter positions that name it directly, require every
/// parameter inferred, and queue the instance. Returns the mangled instance name to link against.
fn instantiate_generic_for_args(
    ctx: &mut AnalysisContext,
    fn_name: &str,
    arg_types: &[IntermediateType],
    span: Span,
) -> Result<String, CompileError> {
    let Some(template) = ctx.generic_templates.get(fn_name).cloned() else {
        return Err(CompileError::internal_compiler_error(
            "generic template vanished during instantiation",
        ));
    };
    if arg_types.len() != template.params.len() {
        return Err(CompileError::unexpected_error(
            format!(
                "function '{fn_name}' expects {} argument(s), got {}",
                template.params.len(),
                arg_types.len()
            ),
            span,
        ));
    }
    let type_param_names: HashSet<String> =
        template.type_params.iter().map(|tp| tp.name.clone()).collect();
    let mut bindings: HashMap<String, IntermediateType> = HashMap::new();
    for (param, arg_ty) in template.params.iter().zip(arg_types.iter()) {
        if let IntermediateType::Custom { name } = &param.ty {
            if type_param_names.contains(name) {
                match bindings.get(name) {
                    Some(existing) if existing != arg_ty => {
                        return Err(CompileError::unexpected_error(
                            format!("conflicting types for '{name}': {existing} and {arg_ty}"),
                            span,
                        ));
                    }
                    _ => {
                        bindings.insert(name.clone(), arg_ty.clone());
                    }
                }
            }
        }
    }
    for tp in &template.type_params {
        if !bindings.contains_key(&tp.name) {
            return Err(CompileError::unexpected_error(
                format!("could not infer type parameter '{}' of '{fn_name}'", tp.name),
                span,
            ));
        }
    }
    match instantiate_generic(ctx, fn_name, &bindings, span) {
        Some(m) => Ok(m),
        None => Err(CompileError::internal_compiler_error(
            "generic template vanished during instantiation",
        )),
    }
}

/// Instantiate a generic type for a concrete set of arguments, returning the mangled instance name.
/// Registers the instance layout and descriptor, its conformances, and queues each method for
/// lowering with the type parameters substituted. Idempotent: a repeated instantiation returns the
/// existing name.
fn instantiate_generic_type(
    ctx: &mut AnalysisContext,
    template_name: &str,
    bindings: &HashMap<String, IntermediateType>,
    span: Span,
) -> Option<String> {
    let template = ctx.generic_type_templates.get(template_name)?.clone();

    // Each type parameter must satisfy its bounds against the concrete argument.
    for tp in &template.type_params {
        let Some(concrete) = bindings.get(&tp.name) else {
            continue;
        };
        for bound in &tp.bounds {
            let conforms = match concrete {
                IntermediateType::Custom { name } => ctx.protocols.conforms(name, bound),
                _ => false,
            };
            if !conforms {
                ctx.errors.push_error(CompileError::unexpected_error(
                    format!(
                        "type '{concrete}' does not satisfy bound '{bound}' on '{}'",
                        tp.name
                    ),
                    span,
                ));
            }
        }
    }

    let mangled = mangle_instance(template_name, &template.type_params, bindings);
    if ctx.layout.contains(&mangled) {
        return Some(mangled);
    }

    // Register the instance layout with a fresh descriptor id, its fields substituted.
    let layout_fields: Vec<StructFieldLayout> = template
        .fields
        .iter()
        .enumerate()
        .map(|(i, f)| StructFieldLayout {
            name: f.name.clone(),
            typ: substitute_type(&f.ty, bindings),
            offset: OBJECT_HEADER_SIZE + i * std::mem::size_of::<u64>(),
        })
        .collect();
    let descriptor_id = ctx.layout.alloc_descriptor_id();
    ctx.layout.insert_struct(
        mangled.clone(),
        StructLayout {
            id: descriptor_id,
            fields: layout_fields,
        },
    );

    // Conformance is checked for the instance after its methods are registered below, with the
    // template's parameters substituted into each reference (`Iterator[T]` at `T = Int` becomes
    // `Iterator[Int]`).
    let inst_conformances: Vec<ConformanceRef> = template
        .conformances
        .iter()
        .map(|c| ConformanceRef {
            name: c.name.clone(),
            args: c.args.iter().map(|a| substitute_type(a, bindings)).collect(),
            span: c.span,
        })
        .collect();

    // Hoist each method for this instance: substitute the type parameters, type `self` as the
    // instance, register the function, and queue its body for lowering.
    for m in &template.methods {
        let ASTNode::FunctionDef {
            name: method_name,
            params,
            ret,
            body,
            ..
        } = &m.node
        else {
            continue;
        };
        let mut inst_params: Vec<Param> = params
            .iter()
            .map(|p| Param {
                name: p.name.clone(),
                ty: substitute_type(&p.ty, bindings),
                span: p.span,
            })
            .collect();
        match inst_params.first_mut() {
            Some(p) if p.name == "self" => {
                p.ty = IntermediateType::Custom { name: mangled.clone() };
            }
            _ => {
                ctx.errors.push_error(CompileError::unexpected_error(
                    format!(
                        "method '{method_name}' on type '{template_name}' must take 'self' as its first parameter"
                    ),
                    m.span,
                ));
            }
        }
        let inst_ret = ret.as_ref().map(|t| substitute_type(t, bindings));
        let link = method_fn_name(&mangled, method_name);
        let param_types: Vec<IntermediateType> = inst_params.iter().map(|p| p.ty.clone()).collect();
        let id = FuncId::new(ctx.function_table.len() + 1);
        ctx.function_table.insert(
            link.clone(),
            FuncSig {
                id,
                params: param_types.clone(),
                ret: inst_ret.clone(),
            },
        );
        ctx.overloads.entry(link.clone()).or_default().push(OverloadEntry {
            params: param_types,
            link: link.clone(),
        });
        ctx.pending_instances.push(PendingInstance {
            mangled: link,
            params: inst_params,
            ret: inst_ret,
            body: body.clone(),
            statement_id: m.statement_id,
        });
    }

    for cref in &inst_conformances {
        verify_conformance(ctx, &mangled, cref, span);
    }

    Some(mangled)
}

/// Collapse a declared type that names a generic instance (`Box[Int]`, `Result[Int, Error]`) to its
/// monomorphized `Custom` type, instantiating the generic type or enum so the instance exists. A
/// non-generic type is returned unchanged. This lets an annotation match the mangled type its
/// initializer produces, and drives construction from the annotation.
fn resolve_declared_type(
    ctx: &mut AnalysisContext,
    typ: &IntermediateType,
    span: Span,
) -> IntermediateType {
    let IntermediateType::Generic { name, args } = typ else {
        return typ.clone();
    };

    // Bindings are positional: the template's type parameters to the annotation's arguments.
    let type_params = if let Some(t) = ctx.generic_type_templates.get(name) {
        t.type_params.clone()
    } else if let Some(t) = ctx.enum_templates.get(name) {
        t.type_params.clone()
    } else {
        return typ.clone();
    };
    if type_params.len() != args.len() {
        return typ.clone();
    }
    let bindings: HashMap<String, IntermediateType> = type_params
        .iter()
        .zip(args.iter())
        .map(|(tp, arg)| (tp.name.clone(), resolve_declared_type(ctx, arg, span)))
        .collect();

    let mangled = if ctx.generic_type_templates.contains_key(name) {
        instantiate_generic_type(ctx, name, &bindings, span)
    } else {
        instantiate_generic_enum(ctx, name, &bindings, span)
    };
    match mangled {
        Some(m) => IntermediateType::Custom { name: m },
        None => typ.clone(),
    }
}

/// Resolve a generic enum's type-parameter bindings for a variant constructor. Bindings come from an
/// explicit annotation hint (`let x: Result[Int, Error] = ...`) first, then are filled and checked by
/// unifying the variant's payload types against the argument types. Every type parameter must end up
/// bound (a variant like `Ok(5)` fixes `T` but not `E`, so `E` must come from the hint).
fn enum_bindings_from_args_and_hint(
    enum_name: &str,
    template: &EnumTemplate,
    payload: &[IntermediateType],
    arg_types: &[IntermediateType],
    hint: Option<&IntermediateType>,
    variant_name: &str,
    span: Span,
) -> Result<HashMap<String, IntermediateType>, CompileError> {
    let mut bindings: HashMap<String, IntermediateType> = HashMap::new();

    // An annotation hint `Result[Int, Error]` binds every parameter positionally.
    if let Some(IntermediateType::Generic { name, args }) = hint {
        if name == enum_name && args.len() == template.type_params.len() {
            for (tp, arg) in template.type_params.iter().zip(args.iter()) {
                bindings.insert(tp.name.clone(), arg.clone());
            }
        }
    }

    // The arguments fill or must agree with the hint.
    let type_param_names: HashSet<String> =
        template.type_params.iter().map(|tp| tp.name.clone()).collect();
    for (payload_ty, arg_ty) in payload.iter().zip(arg_types.iter()) {
        if let Err((name, existing, got)) =
            unify_type_params(payload_ty, arg_ty, &type_param_names, &mut bindings)
        {
            return Err(CompileError::unexpected_error(
                format!("conflicting types for '{name}': {existing} and {got}"),
                span,
            ));
        }
    }

    for tp in &template.type_params {
        if !bindings.contains_key(&tp.name) {
            return Err(CompileError::unexpected_error(
                format!(
                    "cannot infer type parameter '{}' of variant '{variant_name}'; annotate the binding, e.g. `let x: {enum_name}[...] = ...`",
                    tp.name
                ),
                span,
            ));
        }
    }

    Ok(bindings)
}

/// Instantiate a generic enum (`Result[Int, Error]`): register a backing struct layout for each
/// variant with its payload substituted and a fresh descriptor id, plus the enum instance layout,
/// and hoist its methods. Returns the mangled enum instance name. Mirrors `instantiate_generic_type`.
fn instantiate_generic_enum(
    ctx: &mut AnalysisContext,
    template_name: &str,
    bindings: &HashMap<String, IntermediateType>,
    span: Span,
) -> Option<String> {
    let template = ctx.enum_templates.get(template_name)?.clone();

    for tp in &template.type_params {
        let Some(concrete) = bindings.get(&tp.name) else {
            continue;
        };
        for bound in &tp.bounds {
            let conforms = match concrete {
                IntermediateType::Custom { name } => ctx.protocols.conforms(name, bound),
                _ => false,
            };
            if !conforms {
                ctx.errors.push_error(CompileError::unexpected_error(
                    format!(
                        "type '{concrete}' does not satisfy bound '{bound}' on '{}'",
                        tp.name
                    ),
                    span,
                ));
            }
        }
    }

    let mangled = mangle_instance(template_name, &template.type_params, bindings);
    if ctx.layout.contains_enum(&mangled) {
        return Some(mangled);
    }

    // A backing struct layout per variant, payload substituted, each with its own descriptor id.
    let mut variant_layouts = Vec::with_capacity(template.variants.len());
    for variant in &template.variants {
        let struct_name = variant_struct_name(&mangled, &variant.name);
        let fields = variant
            .payload
            .iter()
            .enumerate()
            .map(|(i, ty)| StructFieldLayout {
                name: variant_field_name(i),
                typ: substitute_type(ty, bindings),
                offset: OBJECT_HEADER_SIZE + i * std::mem::size_of::<u64>(),
            })
            .collect();
        let id = ctx.layout.alloc_descriptor_id();
        ctx.layout
            .insert_struct(struct_name.clone(), StructLayout { id, fields });
        variant_layouts.push(EnumVariantLayout {
            name: variant.name.clone(),
            struct_name,
        });
    }
    ctx.layout.insert_enum_instance(EnumLayout {
        name: mangled.clone(),
        variants: variant_layouts,
    });

    // Conformance is checked for the instance after its methods are registered below, with the
    // template's parameters substituted into each reference (`Iterator[T]` at `T = Int` becomes
    // `Iterator[Int]`).
    let inst_conformances: Vec<ConformanceRef> = template
        .conformances
        .iter()
        .map(|c| ConformanceRef {
            name: c.name.clone(),
            args: c.args.iter().map(|a| substitute_type(a, bindings)).collect(),
            span: c.span,
        })
        .collect();

    // Hoist each method for this instance, typing `self` as the enum instance (mirrors the generic
    // type path). No enum has methods until the prelude Result/Option (Phase 4), but this makes them
    // work when they arrive.
    for m in &template.methods {
        let ASTNode::FunctionDef {
            name: method_name,
            params,
            ret,
            body,
            ..
        } = &m.node
        else {
            continue;
        };
        let mut inst_params: Vec<Param> = params
            .iter()
            .map(|p| Param {
                name: p.name.clone(),
                ty: substitute_type(&p.ty, bindings),
                span: p.span,
            })
            .collect();
        match inst_params.first_mut() {
            Some(p) if p.name == "self" => {
                p.ty = IntermediateType::Custom { name: mangled.clone() };
            }
            _ => {
                ctx.errors.push_error(CompileError::unexpected_error(
                    format!(
                        "method '{method_name}' on enum '{template_name}' must take 'self' as its first parameter"
                    ),
                    m.span,
                ));
            }
        }
        let inst_ret = ret.as_ref().map(|t| substitute_type(t, bindings));
        let link = method_fn_name(&mangled, method_name);
        let param_types: Vec<IntermediateType> = inst_params.iter().map(|p| p.ty.clone()).collect();
        let id = FuncId::new(ctx.function_table.len() + 1);
        ctx.function_table.insert(
            link.clone(),
            FuncSig {
                id,
                params: param_types.clone(),
                ret: inst_ret.clone(),
            },
        );
        ctx.overloads.entry(link.clone()).or_default().push(OverloadEntry {
            params: param_types,
            link: link.clone(),
        });
        ctx.pending_instances.push(PendingInstance {
            mangled: link,
            params: inst_params,
            ret: inst_ret,
            body: body.clone(),
            statement_id: m.statement_id,
        });
    }

    for cref in &inst_conformances {
        verify_conformance(ctx, &mangled, cref, span);
    }

    Some(mangled)
}

/// A fresh temporary of an exact type, for synthesized values (such as a list's length field) that
/// have no source expression to infer from.
fn fresh_temp_of_type(ctx: &mut AnalysisContext, typ: IntermediateType, span: Span) -> IRVar {
    let id = ctx.var_counter;
    ctx.var_counter += 1;
    let metadata = TempVariableMetadata {
        declared_at: ctx.stmt_counter,
        span,
        id,
        scope_id: ctx.current_scope,
        typ: typ.clone(),
    };
    ctx.set_type(id, typ, span);
    ctx.set_scope_id(id, ctx.current_scope);
    IRVar::Temp { metadata }
}

fn fresh_temp_var(
    expr: &Expr,
    ctx: &mut AnalysisContext,
    hint: Option<&IntermediateType>,
) -> (IRVar, usize) {
    let id = ctx.var_counter;
    ctx.var_counter += 1;

    // The temp's type comes from the syntactic `type_from_expr` when that resolves it (so its binary
    // operand type checks still fire), falling back to the structural inference engine for the cases
    // it leaves open (variables, calls, indexing, field access), so a temp carries its real type up
    // front rather than waiting on lowering to back-patch it.
    let base_typ = match IntermediateType::type_from_expr(expr) {
        Ok(IntermediateType::Indeterminate) => infer_expr_type(expr, ctx),
        Ok(t) => t,
        Err(error) => {
            ctx.errors.push_error(error);
            IntermediateType::Indeterminate
        }
    };
    let typ = match hint {
        Some(h) => match h.try_apply_type_hint(&base_typ, expr.span) {
            Ok(new_t) => new_t,
            Err(e) => {
                ctx.errors.push_error(e);
                base_typ
            }
        },
        None => base_typ,
    };

    let metadata = TempVariableMetadata {
        declared_at: ctx.stmt_counter,
        span: expr.span,
        id,
        scope_id: ctx.current_scope,
        typ,
    };

    ctx.set_type(metadata.id, metadata.typ.clone(), expr.span);

    (IRVar::Temp { metadata }, id)
}

/// Whether a `+` is string concatenation. It is when one operand is known to be a string and the
/// other is a string or not yet inferable (a match value, say, whose type the inference pass leaves
/// open). It is not when either side is a known non-string type, so numeric `+` falls through to the
/// general binary lowering. A `+` with a known non-string operand (`"a" + 5`, a call or index that
/// resolves to a non-string) is caught: the buffer build coerces each operand to `String`, so the
/// mismatch is reported. This does not cover an operand whose type stays indeterminate through
/// lowering, such as an unannotated function's return: that is coerced to a string and read as one,
/// the same loose-typing behavior the dedicated concat path had before this desugar. It is not
/// widened here, and closing it is the argument-typing work tracked separately.
fn is_string_concat(left: &Expr, right: &Expr, ctx: &AnalysisContext) -> bool {
    use IntermediateType::{Indeterminate, String};
    matches!(
        (infer_expr_type(left, ctx), infer_expr_type(right, ctx)),
        (String, String) | (String, Indeterminate) | (Indeterminate, String)
    )
}

/// Collect the operands of a left-associative run of string `+`, flattening nested string
/// concatenations so `a + b + c` yields `[a, b, c]`. Recursion stops at any node that is not a
/// string-typed `+`, which becomes one operand of the run.
fn collect_string_concat_operands<'a>(
    expr: &'a Expr,
    ctx: &AnalysisContext,
    out: &mut Vec<&'a Expr>,
) {
    if let ExprKind::BinaryOp {
        left,
        op: BinaryOp::Add,
        right,
    } = &expr.kind
    {
        if is_string_concat(left, right, ctx) {
            collect_string_concat_operands(left, ctx, out);
            collect_string_concat_operands(right, ctx, out);
            return;
        }
    }
    out.push(expr);
}

/// Lower a run of string concatenation `a + b + c ...` to a single `StrBuf` build: create one
/// buffer, append each operand's bytes, and finish it into a string. Concatenation is thus ordinary
/// library-style lowering over the buffer rather than a dedicated machine path, and a whole run
/// builds in one buffer, so it is linear rather than a chain of pairwise allocations. See
/// plans/GROWABLE_BUFFER.md.
/// Emit `str_buf()`: an empty string buffer built by the `BufNew` builtin into `dest`, which is set
/// to `StrBuf`. The buffer object's and its byte backing's descriptor ids are compiler knowledge
/// injected as arguments. Shared by the `str_buf()` builtin lowering and the string-concatenation
/// desugar so the descriptor-injection shape lives in one place.
fn emit_buf_new(
    ctx: &mut AnalysisContext,
    dest: &IRVar,
    statement_id: usize,
    span: Span,
) -> Vec<IRInstruction> {
    let buf_desc = ctx.layout.strbuf_descriptor_id();
    let backing_desc = ctx.layout.strbuf_backing_descriptor_id();
    let buf_desc_arg = fresh_temp_of_type(ctx, IntermediateType::Int, span);
    let backing_desc_arg = fresh_temp_of_type(ctx, IntermediateType::Int, span);
    ctx.set_type(dest.id(), IntermediateType::StrBuf, span);
    vec![
        IRInstruction {
            kind: IRStmt::Assign {
                target: buf_desc_arg.clone(),
                value: IRExpr::Int(buf_desc as i64),
            },
            span,
            statement_id,
            scope_id: ctx.current_scope,
        },
        IRInstruction {
            kind: IRStmt::Assign {
                target: backing_desc_arg.clone(),
                value: IRExpr::Int(backing_desc as i64),
            },
            span,
            statement_id,
            scope_id: ctx.current_scope,
        },
        IRInstruction {
            kind: IRStmt::CallBuiltin {
                builtin: Builtin::BufNew,
                args: vec![buf_desc_arg, backing_desc_arg],
                dest: Some(dest.clone()),
            },
            span,
            statement_id,
            scope_id: ctx.current_scope,
        },
    ]
}

/// Lower a two-operand string concatenation `a + b` to one `str_concat2` call: the operands are
/// flattened, the builtin allocates the result and copies both, then temporary operands are released
/// (the builtin only reads them). This is the fast path for the common pairwise case, one allocation
/// rather than the buffer object, backing, and finish a general run builds.
fn lower_string_concat2(
    a: &Expr,
    b: &Expr,
    ctx: &mut AnalysisContext,
    target: IRVar,
    statement_id: usize,
    span: Span,
) -> Result<(IRVar, Vec<IRInstruction>), CompileError> {
    let mut instrs = Vec::new();

    let (a_temp, _) = fresh_temp_var(a, ctx, Some(&IntermediateType::String));
    ctx.set_scope_id(a_temp.id(), ctx.current_scope);
    let (a_var, a_instrs) =
        flatten_expr_to_var(a, ctx, a_temp, Some(&IntermediateType::String), statement_id)?;
    instrs.extend(a_instrs);

    let (b_temp, _) = fresh_temp_var(b, ctx, Some(&IntermediateType::String));
    ctx.set_scope_id(b_temp.id(), ctx.current_scope);
    let (b_var, b_instrs) =
        flatten_expr_to_var(b, ctx, b_temp, Some(&IntermediateType::String), statement_id)?;
    instrs.extend(b_instrs);

    ctx.set_type(target.id(), IntermediateType::String, span);
    instrs.push(IRInstruction {
        kind: IRStmt::CallBuiltin {
            builtin: Builtin::StrConcat2,
            args: vec![a_var.clone(), b_var.clone()],
            dest: Some(target.clone()),
        },
        span,
        statement_id,
        scope_id: ctx.current_scope,
    });

    // Both operands are read by the call and not retained, so release any temporaries after it.
    if a_var.is_temp() {
        instrs.push(IRInstruction::drop(a_var, span, statement_id, ctx.current_scope));
    }
    if b_var.is_temp() {
        instrs.push(IRInstruction::drop(b_var, span, statement_id, ctx.current_scope));
    }

    Ok((target, instrs))
}

fn lower_string_concat_run(
    operands: &[&Expr],
    ctx: &mut AnalysisContext,
    target: IRVar,
    statement_id: usize,
    span: Span,
) -> Result<(IRVar, Vec<IRInstruction>), CompileError> {
    // Two operands take the fast path: one `str_concat2` allocation, avoiding the buffer object,
    // backing, and finish allocation a longer run amortizes. Three or more build one buffer for the
    // whole run.
    if let [a, b] = operands {
        return lower_string_concat2(a, b, ctx, target, statement_id, span);
    }

    // buf = str_buf(): the buffer collects each operand's bytes and is finished into a string.
    let buf = fresh_temp_of_type(ctx, IntermediateType::StrBuf, span);
    let mut instrs = emit_buf_new(ctx, &buf, statement_id, span);

    // Append each operand's bytes. `buf_push` only reads the string, so operands are not retained;
    // a temporary operand is released once its bytes are copied.
    for operand in operands {
        let (op_temp, _) = fresh_temp_var(operand, ctx, Some(&IntermediateType::String));
        ctx.set_scope_id(op_temp.id(), ctx.current_scope);
        let (op_var, op_instrs) =
            flatten_expr_to_var(operand, ctx, op_temp, Some(&IntermediateType::String), statement_id)?;
        instrs.extend(op_instrs);
        instrs.push(IRInstruction {
            kind: IRStmt::CallBuiltin {
                builtin: Builtin::BufPush,
                args: vec![buf.clone(), op_var.clone()],
                dest: None,
            },
            span,
            statement_id,
            scope_id: ctx.current_scope,
        });
        if op_var.is_temp() {
            instrs.push(IRInstruction::drop(op_var, span, statement_id, ctx.current_scope));
        }
    }

    // target = buf_to_str(buf), then release the buffer (its backing frees with it).
    ctx.set_type(target.id(), IntermediateType::String, span);
    instrs.push(IRInstruction {
        kind: IRStmt::CallBuiltin {
            builtin: Builtin::BufToStr,
            args: vec![buf.clone()],
            dest: Some(target.clone()),
        },
        span,
        statement_id,
        scope_id: ctx.current_scope,
    });
    instrs.push(IRInstruction::drop(buf, span, statement_id, ctx.current_scope));

    Ok((target, instrs))
}

pub fn flatten_expr_to_var(
    expr: &Expr,
    ctx: &mut AnalysisContext,
    target: IRVar,
    hint: Option<&IntermediateType>,
    statement_id: usize,
) -> Result<(IRVar, Vec<IRInstruction>), CompileError> {
    match &expr.kind {
        ExprKind::Bool(bool) => {
            let instr = IRInstruction {
                span: expr.span,
                kind: IRStmt::Assign {
                    target: target.clone(),
                    value: IRExpr::Bool(*bool),
                },
                statement_id,
                scope_id: ctx.current_scope,
            };

            Ok((target, vec![instr]))
        }
        ExprKind::Number(num) => {
            let parsed_expr = match hint {
                Some(IntermediateType::Int) if expr.is_numeric_literal() => {
                    num.parse::<i64>().ok().map(IRExpr::Int)
                }
                Some(IntermediateType::UInt) if expr.is_numeric_literal() => {
                    num.parse::<u64>().ok().map(IRExpr::UInt)
                }
                Some(IntermediateType::Float) if expr.is_numeric_literal() => {
                    num.parse::<f64>().ok().map(IRExpr::Float)
                }
                _ => {
                    // try all
                    if let Ok(i) = num.parse::<i64>() {
                        Some(IRExpr::Int(i))
                    } else if let Ok(i) = num.parse::<u64>() {
                        Some(IRExpr::UInt(i))
                    } else if let Ok(f) = num.parse::<f64>() {
                        Some(IRExpr::Float(f))
                    } else {
                        None
                    }
                }
            };

            let value =
                parsed_expr.ok_or_else(|| CompileError::invalid_numeric(num.clone(), expr.span))?;

            let instr = IRInstruction {
                span: expr.span,
                kind: IRStmt::Assign {
                    target: target.clone(),
                    value,
                },
                statement_id,
                scope_id: ctx.current_scope,
            };

            Ok((target, vec![instr]))
        }
        ExprKind::Float(num) => {
            let instr = IRInstruction {
                span: expr.span,
                kind: IRStmt::Assign {
                    target: target.clone(),
                    value: IRExpr::Float(*num),
                },
                statement_id,
                scope_id: ctx.current_scope,
            };

            Ok((target, vec![instr]))
        }
        ExprKind::Int(num) => {
            let instr = IRInstruction {
                span: expr.span,
                kind: IRStmt::Assign {
                    target: target.clone(),
                    value: IRExpr::Int(*num),
                },
                statement_id,
                scope_id: ctx.current_scope,
            };

            Ok((target, vec![instr]))
        }
        ExprKind::UInt(num) => {
            let instr = IRInstruction {
                span: expr.span,
                kind: IRStmt::Assign {
                    target: target.clone(),
                    value: IRExpr::UInt(*num),
                },
                statement_id,
                scope_id: ctx.current_scope,
            };

            Ok((target, vec![instr]))
        }
        ExprKind::String(string) => {
            let instr = IRInstruction {
                span: expr.span,
                kind: IRStmt::Assign {
                    target: target.clone(),
                    value: IRExpr::String(string.clone().into_boxed_str()),
                },
                statement_id,
                scope_id: ctx.current_scope,
            };

            Ok((target, vec![instr]))
        }
        ExprKind::Variable(varname) => {
            let scope_idx = if let Some(idx) = ctx
                .scopes
                .var_access_from_scope(varname.name(), ctx.current_scope)
            {
                idx
            } else {
                // A bare identifier that names a unit variant of a non-generic enum constructs that
                // variant (a zero-payload object), typed as the enum.
                if let Some((enum_name, variant_struct)) =
                    ctx.layout.variant_owner(varname.name()).cloned()
                {
                    let layout = ctx
                        .struct_layout(&variant_struct)
                        .cloned()
                        .expect("variant of a concrete enum has a backing layout");
                    if !layout.fields.is_empty() {
                        return Err(CompileError::unexpected_error(
                            format!(
                                "variant '{}' takes {} value(s); construct it with arguments",
                                varname.name(),
                                layout.fields.len()
                            ),
                            varname.span(),
                        ));
                    }
                    ctx.set_type(
                        target.id(),
                        IntermediateType::Custom { name: enum_name },
                        expr.span,
                    );
                    let instr = IRInstruction {
                        kind: IRStmt::StructNew {
                            dest: target.clone(),
                            descriptor: layout.id,
                            size: layout.size(),
                            offsets: vec![],
                            args: vec![],
                        },
                        span: expr.span,
                        statement_id,
                        scope_id: ctx.current_scope,
                    };
                    return Ok((target, vec![instr]));
                }
                // A bare identifier naming a unit variant of a generic enum (`None`). With no payload
                // to infer from, the concrete instance must come from an annotation hint.
                if ctx.generic_variant_owner.contains_key(varname.name()) {
                    if let Some(IntermediateType::Custom { name: instance }) = hint {
                        if let Some(variant) = ctx
                            .layout
                            .enum_layout(instance)
                            .and_then(|e| e.variant(varname.name()))
                        {
                            let variant_struct = variant.struct_name.clone();
                            let layout = ctx
                                .struct_layout(&variant_struct)
                                .cloned()
                                .expect("instantiated enum variant has a layout");
                            if !layout.fields.is_empty() {
                                return Err(CompileError::unexpected_error(
                                    format!(
                                        "variant '{}' takes {} value(s); construct it with arguments",
                                        varname.name(),
                                        layout.fields.len()
                                    ),
                                    varname.span(),
                                ));
                            }
                            ctx.set_type(
                                target.id(),
                                IntermediateType::Custom { name: instance.clone() },
                                expr.span,
                            );
                            let instr = IRInstruction {
                                kind: IRStmt::StructNew {
                                    dest: target.clone(),
                                    descriptor: layout.id,
                                    size: layout.size(),
                                    offsets: vec![],
                                    args: vec![],
                                },
                                span: expr.span,
                                statement_id,
                                scope_id: ctx.current_scope,
                            };
                            return Ok((target, vec![instr]));
                        }
                    }
                    return Err(CompileError::unexpected_error(
                        format!(
                            "cannot infer the type of variant '{}'; annotate the binding, e.g. `let x: Option[...] = {}`",
                            varname.name(),
                            varname.name()
                        ),
                        varname.span(),
                    ));
                }
                return Err(CompileError::read_undefined_variable(
                    varname.name(),
                    varname.span(),
                ));
            };

            let vinfo = &ctx.scopes.scopes[scope_idx].vars[varname.name()];
            let typ = ctx.get_type(vinfo.id);
            let var = IRVar::Var {
                metadata: vinfo.metadata(typ, varname.span()),
            };
            Ok((var, vec![]))
        }
        ExprKind::UnaryOp { op, expr: inner } => {
            let (operand_var, mut inner_instrs) =
                flatten_expr_to_var(inner, ctx, target.clone(), hint, statement_id)?;

            let ir_expr = IRExpr::Unary {
                op: *op,
                expr: operand_var,
            };

            let assign_instr = IRInstruction {
                span: expr.span,
                kind: IRStmt::Assign {
                    target: target.clone(),
                    value: ir_expr,
                },
                statement_id,
                scope_id: ctx.current_scope,
            };

            inner_instrs.push(assign_instr);
            Ok((target, inner_instrs))
        }
        ExprKind::BinaryOp { left, op, right } => {
            // String `+` desugars to a `StrBuf` build over the whole run of concatenations, so
            // concatenation is library-style lowering rather than a dedicated machine path and a run
            // builds in one buffer. Non-string `+` and every other operator fall through to the
            // general binary lowering below.
            if *op == BinaryOp::Add && is_string_concat(left, right, ctx) {
                let mut operands = Vec::new();
                collect_string_concat_operands(expr, ctx, &mut operands);

                // With folding on, a run of only string literals folds to one literal at compile
                // time. This preserves the literal-concatenation folding the general constant folder
                // did before this desugar existed, since the desugar preempts the folder by lowering
                // string `+` before it becomes a foldable binary node. A non-literal operand falls to
                // the buffer build, and with folding off every run builds through the buffer.
                if ctx.fold_constants {
                    let literals: Option<Vec<&str>> = operands
                        .iter()
                        .map(|e| match &e.kind {
                            ExprKind::String(s) => Some(s.as_str()),
                            _ => None,
                        })
                        .collect();
                    if let Some(parts) = literals {
                        let joined = parts.concat();
                        ctx.set_type(target.id(), IntermediateType::String, expr.span);
                        let instr = IRInstruction {
                            span: expr.span,
                            kind: IRStmt::Assign {
                                target: target.clone(),
                                value: IRExpr::String(joined.into_boxed_str()),
                            },
                            statement_id,
                            scope_id: ctx.current_scope,
                        };
                        return Ok((target, vec![instr]));
                    }
                }

                return lower_string_concat_run(&operands, ctx, target, statement_id, expr.span);
            }

            let type_hint_left =
                IntermediateType::type_from_expr(left).unwrap_or(IntermediateType::Indeterminate);
            let type_hint_right =
                IntermediateType::type_from_expr(right).unwrap_or(IntermediateType::Indeterminate);
            let common_hint = type_hint_left
                .try_apply_type_hint(&type_hint_right, expr.span)
                .or_else(|_| type_hint_right.try_apply_type_hint(&type_hint_left, expr.span))
                .unwrap_or(IntermediateType::Indeterminate);
            let (temp_left, _temp_left_id) = fresh_temp_var(left, ctx, Some(&common_hint));
            let (temp_right, _temp_right_id) = fresh_temp_var(right, ctx, Some(&common_hint));
            ctx.set_scope_id(temp_left.id(), ctx.current_scope);
            ctx.set_scope_id(temp_right.id(), ctx.current_scope);
            let (left_var, mut left_instrs) =
                flatten_expr_to_var(left, ctx, temp_left.clone(), hint, statement_id)?;
            let (right_var, right_instrs) =
                flatten_expr_to_var(right, ctx, temp_right.clone(), hint, statement_id)?;

            let ir_expr = IRExpr::Binary {
                op: *op,
                left: left_var.clone(),
                right: right_var.clone(),
            };

            let assign_instr = IRInstruction {
                span: expr.span,
                kind: IRStmt::Assign {
                    target: target.clone(),
                    value: ir_expr,
                },
                statement_id,
                scope_id: ctx.current_scope,
            };

            left_instrs.extend(right_instrs);
            left_instrs.push(assign_instr);
            if left_var.is_temp() {
                let drop_temp_left =
                    IRInstruction::drop(left_var, expr.span, statement_id, ctx.current_scope);
                left_instrs.push(drop_temp_left);
            }
            if right_var.is_temp() {
                let drop_temp_right =
                    IRInstruction::drop(right_var, expr.span, statement_id, ctx.current_scope);
                left_instrs.push(drop_temp_right);
            }
            Ok((target, left_instrs))
        }
        ExprKind::Call { callee, args } => {
            // A call whose callee is a field access is a method call: `receiver.method(args)`.
            // Resolve it to the receiver type's mangled function and pass the receiver as `self`.
            if let ExprKind::FieldAccess { base, field } = &callee.kind {
                let (recv_temp, _) = fresh_temp_var(base, ctx, None);
                ctx.set_scope_id(recv_temp.id(), ctx.current_scope);
                let (recv_var, mut all_instrs) =
                    flatten_expr_to_var(base, ctx, recv_temp, None, statement_id)?;

                let type_name = match ctx.get_type(recv_var.id()) {
                    IntermediateType::Custom { name } => name,
                    other => {
                        return Err(CompileError::unexpected_error(
                            format!("cannot call method '{field}' on non-object value of type {other}"),
                            callee.span,
                        ));
                    }
                };

                let base = method_fn_name(&type_name, field);
                if !ctx.overloads.contains_key(&base) {
                    return Err(CompileError::unexpected_error(
                        format!("type '{type_name}' has no method '{field}'"),
                        callee.span,
                    ));
                }

                // `self` is the first argument; flatten it then the explicit arguments, learning
                // each type so the right overload can be selected.
                let mut arg_vars = Vec::with_capacity(args.len() + 1);
                let mut temp_args = Vec::new();
                let mut arg_types = vec![IntermediateType::Custom {
                    name: type_name.clone(),
                }];
                if recv_var.is_temp() {
                    temp_args.push(recv_var.clone());
                }
                arg_vars.push(recv_var);
                for arg in args {
                    let (temp, _) = fresh_temp_var(arg, ctx, None);
                    ctx.set_scope_id(temp.id(), ctx.current_scope);
                    let (arg_var, instrs) =
                        flatten_expr_to_var(arg, ctx, temp, None, statement_id)?;
                    all_instrs.extend(instrs);
                    arg_types.push(ctx.get_type(arg_var.id()));
                    if arg_var.is_temp() {
                        temp_args.push(arg_var.clone());
                    }
                    arg_vars.push(arg_var);
                }

                let link = match ctx
                    .overloads
                    .get(&base)
                    .and_then(|es| es.iter().find(|e| e.params == arg_types))
                {
                    Some(entry) => entry.link.clone(),
                    None => {
                        return Err(CompileError::unexpected_error(
                            format!(
                                "type '{type_name}' has no method '{field}' matching the argument types"
                            ),
                            expr.span,
                        ));
                    }
                };

                if let Some(sig) = ctx.function_table.get(&link) {
                    if let Some(ret) = sig.ret.clone() {
                        ctx.set_type(target.id(), ret, expr.span);
                    }
                }

                all_instrs.push(IRInstruction {
                    kind: IRStmt::Call {
                        function_name: link,
                        args: arg_vars,
                        dest: target.clone(),
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });

                for t in temp_args {
                    all_instrs.push(IRInstruction::drop(t, expr.span, statement_id, ctx.current_scope));
                }

                return Ok((target, all_instrs));
            }

            let fn_name = match &callee.kind {
                ExprKind::Variable(v) => v.name().to_string(),
                _ => {
                    return Err(CompileError::unexpected_error(
                        "only direct calls to named functions are supported",
                        callee.span,
                    ));
                }
            };

            // `list(arr)` builds a growable list backed by the given array. The list is a small
            // object {len, cap, backing}; the backing array stores the elements and traces them.
            if fn_name == "list" {
                use solid_snake_vm::executor::interpreted::opcode_impl::memory::{
                    GROWABLE_BACKING_OFFSET, GROWABLE_CAP_OFFSET, GROWABLE_LEN_OFFSET, GROWABLE_HEADER_SIZE,
                };

                // `list()` with no argument is an empty list; its element type comes from the
                // declared type (`let xs: List[Int] = list()`), since there is nothing to infer it
                // from. It is built as an empty backing array wrapped in a zero-length list.
                if args.is_empty() {
                    let inner = match hint {
                        Some(IntermediateType::List { inner }) => (**inner).clone(),
                        _ => {
                            return Err(CompileError::unexpected_error(
                                "cannot infer the element type of an empty 'list()'; annotate it, for example 'let xs: List[Int] = list()'".to_string(),
                                expr.span,
                            ));
                        }
                    };
                    let elem_is_ref = matches!(
                        inner,
                        IntermediateType::Custom { .. }
                            | IntermediateType::String
                            | IntermediateType::Array { .. }
                            | IntermediateType::List { .. }
                            | IntermediateType::Map { .. }
                            | IntermediateType::StrBuf
                    );
                    let descriptor = ctx.layout.get_or_create_array_descriptor(&inner);
                    let mut all_instrs = Vec::new();

                    // An empty backing array of the element type. Its descriptor carries the element
                    // reference-ness, so a later push retains reference elements correctly.
                    let backing = fresh_temp_of_type(
                        ctx,
                        IntermediateType::Array {
                            inner: Box::new(inner.clone()),
                        },
                        expr.span,
                    );
                    all_instrs.push(IRInstruction {
                        kind: IRStmt::ArrayNew {
                            dest: backing.clone(),
                            descriptor,
                            elem_is_ref,
                            elements: Vec::new(),
                        },
                        span: expr.span,
                        statement_id,
                        scope_id: ctx.current_scope,
                    });

                    // Length and capacity both start at zero.
                    let zero = fresh_temp_of_type(ctx, IntermediateType::Int, expr.span);
                    all_instrs.push(IRInstruction {
                        kind: IRStmt::Assign {
                            target: zero.clone(),
                            value: IRExpr::Int(0),
                        },
                        span: expr.span,
                        statement_id,
                        scope_id: ctx.current_scope,
                    });

                    ctx.set_type(
                        target.id(),
                        IntermediateType::List {
                            inner: Box::new(inner),
                        },
                        expr.span,
                    );
                    all_instrs.push(IRInstruction {
                        kind: IRStmt::StructNew {
                            dest: target.clone(),
                            descriptor: ctx.layout.list_descriptor_id(),
                            size: GROWABLE_HEADER_SIZE,
                            offsets: vec![GROWABLE_LEN_OFFSET, GROWABLE_CAP_OFFSET, GROWABLE_BACKING_OFFSET],
                            args: vec![zero.clone(), zero.clone(), backing.clone()],
                        },
                        span: expr.span,
                        statement_id,
                        scope_id: ctx.current_scope,
                    });
                    // StructNew retained the backing array; drop the source temp to balance.
                    all_instrs.push(IRInstruction::drop(
                        backing,
                        expr.span,
                        statement_id,
                        ctx.current_scope,
                    ));
                    return Ok((target, all_instrs));
                }

                if args.len() != 1 {
                    return Err(CompileError::unexpected_error(
                        format!("'list' expects an array argument or none, got {}", args.len()),
                        expr.span,
                    ));
                }
                let (arr_temp, _) = fresh_temp_var(&args[0], ctx, None);
                ctx.set_scope_id(arr_temp.id(), ctx.current_scope);
                let (arr_var, mut all_instrs) =
                    flatten_expr_to_var(&args[0], ctx, arr_temp, None, statement_id)?;
                let inner = match ctx.get_type(arr_var.id()) {
                    IntermediateType::Array { inner } => *inner,
                    other => {
                        return Err(CompileError::unexpected_error(
                            format!("'list' expects an array, got {other}"),
                            args[0].span,
                        ));
                    }
                };

                // Initial length and capacity both equal the source array's length.
                let n = fresh_temp_of_type(ctx, IntermediateType::Int, expr.span);
                all_instrs.push(IRInstruction {
                    kind: IRStmt::CallBuiltin {
                        builtin: Builtin::Len,
                        args: vec![arr_var.clone()],
                        dest: Some(n.clone()),
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });

                // Clone the source array into a fresh, uniquely-owned backing rather than sharing
                // the array itself. A shared backing let a later grow free the still-live source
                // array out from under its binding; the clone retains reference elements
                // so both the array and the list own their references.
                let backing = fresh_temp_of_type(
                    ctx,
                    IntermediateType::Array {
                        inner: Box::new(inner.clone()),
                    },
                    expr.span,
                );
                all_instrs.push(IRInstruction {
                    kind: IRStmt::CallBuiltin {
                        builtin: Builtin::ArrayClone,
                        args: vec![arr_var.clone()],
                        dest: Some(backing.clone()),
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });

                ctx.set_type(
                    target.id(),
                    IntermediateType::List {
                        inner: Box::new(inner),
                    },
                    expr.span,
                );
                all_instrs.push(IRInstruction {
                    kind: IRStmt::StructNew {
                        dest: target.clone(),
                        descriptor: ctx.layout.list_descriptor_id(),
                        size: GROWABLE_HEADER_SIZE,
                        offsets: vec![GROWABLE_LEN_OFFSET, GROWABLE_CAP_OFFSET, GROWABLE_BACKING_OFFSET],
                        args: vec![n.clone(), n.clone(), backing.clone()],
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });

                // StructNew retained the cloned backing; drop the clone temp to balance. The source
                // array temp is dropped too when it is one (it is no longer the list's storage).
                all_instrs.push(IRInstruction::drop(backing, expr.span, statement_id, ctx.current_scope));
                if arr_var.is_temp() {
                    all_instrs.push(IRInstruction::drop(arr_var, expr.span, statement_id, ctx.current_scope));
                }
                return Ok((target, all_instrs));
            }

            // `str_buf()` builds an empty string buffer. Like `map`, its descriptor ids (the
            // buffer object's and its byte backing's) are compiler knowledge injected as
            // arguments. Not generic, so no annotation is needed.
            if fn_name == "str_buf" {
                if !args.is_empty() {
                    return Err(CompileError::unexpected_error(
                        format!("'str_buf' takes no arguments, got {}", args.len()),
                        expr.span,
                    ));
                }
                let all_instrs = emit_buf_new(ctx, &target, statement_id, expr.span);
                return Ok((target, all_instrs));
            }

            // `map()` builds an empty string-keyed hash map; its key and value types come from the
            // declared type (`let m: Map[String, Int] = map()`). The native builtin needs the value
            // reference-ness and the map descriptor id, passed as arguments.
            if fn_name == "map" {
                if !args.is_empty() {
                    return Err(CompileError::unexpected_error(
                        format!("'map' takes no arguments, got {}", args.len()),
                        expr.span,
                    ));
                }
                let (key, value) = match hint {
                    Some(IntermediateType::Map { key, value }) => {
                        ((**key).clone(), (**value).clone())
                    }
                    _ => {
                        return Err(CompileError::unexpected_error(
                            "cannot infer the type of 'map()'; annotate it, for example 'let m: Map[String, Int] = map()'".to_string(),
                            expr.span,
                        ));
                    }
                };
                if key != IntermediateType::String {
                    return Err(CompileError::unexpected_error(
                        format!("map keys must be String, got {key}"),
                        expr.span,
                    ));
                }
                let value_ref = matches!(
                    value,
                    IntermediateType::Custom { .. }
                        | IntermediateType::String
                        | IntermediateType::Array { .. }
                        | IntermediateType::List { .. }
                        | IntermediateType::Map { .. }
                        | IntermediateType::StrBuf
                );
                let desc_id = ctx.layout.map_descriptor_id();

                let mut all_instrs = Vec::new();
                let value_ref_arg = fresh_temp_of_type(ctx, IntermediateType::Int, expr.span);
                all_instrs.push(IRInstruction {
                    kind: IRStmt::Assign {
                        target: value_ref_arg.clone(),
                        value: IRExpr::Int(value_ref as i64),
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });
                let desc_arg = fresh_temp_of_type(ctx, IntermediateType::Int, expr.span);
                all_instrs.push(IRInstruction {
                    kind: IRStmt::Assign {
                        target: desc_arg.clone(),
                        value: IRExpr::Int(desc_id as i64),
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });

                ctx.set_type(
                    target.id(),
                    IntermediateType::Map {
                        key: Box::new(key),
                        value: Box::new(value),
                    },
                    expr.span,
                );
                all_instrs.push(IRInstruction {
                    kind: IRStmt::CallBuiltin {
                        builtin: Builtin::MapNew,
                        args: vec![value_ref_arg, desc_arg],
                        dest: Some(target.clone()),
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });
                return Ok((target, all_instrs));
            }

            // A call to a value-returning builtin (for example `read_int()`) lowers to a
            // `CallBuiltin` with a destination, typed from the builtin's return.
            if let Some(builtin) = builtin_for_call(&fn_name, args, ctx) {
                // `pop`'s result is the element type of its list argument, resolved here rather than
                // by a fixed `ret_type`.
                let ret = if builtin == Builtin::Pop {
                    match args.first().map(|a| infer_expr_type(a, ctx)) {
                        Some(IntermediateType::List { inner })
                        | Some(IntermediateType::Array { inner }) => *inner,
                        _ => {
                            return Err(CompileError::unexpected_error(
                                "'pop' expects a list argument".to_string(),
                                expr.span,
                            ));
                        }
                    }
                } else {
                    match builtin.ret_type() {
                        Some(r) => r,
                        None => {
                            return Err(CompileError::unexpected_error(
                                format!(
                                    "'{}' does not return a value and cannot be used in an expression",
                                    builtin.name()
                                ),
                                expr.span,
                            ));
                        }
                    }
                };
                if let Some(arity) = builtin.arity() {
                    if args.len() != arity {
                        return Err(CompileError::unexpected_error(
                            format!(
                                "'{}' expects {} argument(s), got {}",
                                builtin.name(),
                                arity,
                                args.len()
                            ),
                            expr.span,
                        ));
                    }
                }

                // An intrinsic call checks its arguments against the prelude declaration's parameter
                // types, so an ill-typed call is a compile error rather than a value the VM would read
                // as the wrong kind of object. Non-intrinsic builtins carry no declared types here.
                let param_types = intrinsic_param_types(ctx, &fn_name);

                let mut all_instrs = Vec::new();
                let mut arg_vars = Vec::with_capacity(args.len());
                let mut temp_args = Vec::new();
                for (i, arg) in args.iter().enumerate() {
                    let hint = param_types.get(i);
                    let (temp, _) = fresh_temp_var(arg, ctx, hint);
                    ctx.set_scope_id(temp.id(), ctx.current_scope);
                    let (arg_var, instrs) =
                        flatten_expr_to_var(arg, ctx, temp.clone(), hint, statement_id)?;
                    all_instrs.extend(instrs);
                    if arg_var.is_temp() {
                        temp_args.push(arg_var.clone());
                    }
                    arg_vars.push(arg_var);
                }

                ctx.set_type(target.id(), ret, expr.span);

                all_instrs.push(IRInstruction {
                    kind: IRStmt::CallBuiltin {
                        builtin,
                        args: arg_vars,
                        dest: Some(target.clone()),
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });

                for t in temp_args {
                    all_instrs.push(IRInstruction::drop(t, expr.span, statement_id, ctx.current_scope));
                }

                return Ok((target, all_instrs));
            }

            // A call whose callee names a type is struct construction, not a function call.
            if let Some(layout) = ctx.struct_layout(&fn_name).cloned() {
                if args.len() != layout.fields.len() {
                    return Err(CompileError::unexpected_error(
                        format!(
                            "type '{fn_name}' has {} field(s), got {} argument(s)",
                            layout.fields.len(),
                            args.len()
                        ),
                        expr.span,
                    ));
                }

                let mut all_instrs = Vec::new();
                let mut arg_vars = Vec::with_capacity(args.len());
                let mut temp_args = Vec::new();
                for (arg, fl) in args.iter().zip(layout.fields.iter()) {
                    let (temp, _) = fresh_temp_var(arg, ctx, Some(&fl.typ));
                    ctx.set_scope_id(temp.id(), ctx.current_scope);
                    let (arg_var, instrs) =
                        flatten_expr_to_var(arg, ctx, temp.clone(), Some(&fl.typ), statement_id)?;
                    all_instrs.extend(instrs);
                    if arg_var.is_temp() {
                        temp_args.push(arg_var.clone());
                    }
                    arg_vars.push(arg_var);
                }

                ctx.set_type(
                    target.id(),
                    IntermediateType::Custom {
                        name: fn_name.clone(),
                    },
                    expr.span,
                );

                all_instrs.push(IRInstruction {
                    kind: IRStmt::StructNew {
                        dest: target.clone(),
                        descriptor: layout.id,
                        size: layout.size(),
                        offsets: layout.fields.iter().map(|f| f.offset).collect(),
                        args: arg_vars,
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });

                for t in temp_args {
                    all_instrs.push(IRInstruction::drop(t, expr.span, statement_id, ctx.current_scope));
                }

                return Ok((target, all_instrs));
            }

            // A call whose callee names a variant of a non-generic enum is variant construction: it
            // builds the variant's backing object (its descriptor id is the tag) and is typed as the
            // enum, so it can be matched or reassigned to another variant.
            if let Some((enum_name, variant_struct)) = ctx.layout.variant_owner(&fn_name).cloned() {
                let layout = ctx
                    .struct_layout(&variant_struct)
                    .cloned()
                    .expect("variant of a concrete enum has a backing layout");
                if args.len() != layout.fields.len() {
                    return Err(CompileError::unexpected_error(
                        format!(
                            "variant '{fn_name}' takes {} value(s), got {} argument(s)",
                            layout.fields.len(),
                            args.len()
                        ),
                        expr.span,
                    ));
                }

                let mut all_instrs = Vec::new();
                let mut arg_vars = Vec::with_capacity(args.len());
                let mut temp_args = Vec::new();
                for (arg, fl) in args.iter().zip(layout.fields.iter()) {
                    let (temp, _) = fresh_temp_var(arg, ctx, Some(&fl.typ));
                    ctx.set_scope_id(temp.id(), ctx.current_scope);
                    let (arg_var, instrs) =
                        flatten_expr_to_var(arg, ctx, temp.clone(), Some(&fl.typ), statement_id)?;
                    all_instrs.extend(instrs);
                    if arg_var.is_temp() {
                        temp_args.push(arg_var.clone());
                    }
                    arg_vars.push(arg_var);
                }

                ctx.set_type(
                    target.id(),
                    IntermediateType::Custom { name: enum_name },
                    expr.span,
                );

                all_instrs.push(IRInstruction {
                    kind: IRStmt::StructNew {
                        dest: target.clone(),
                        descriptor: layout.id,
                        size: layout.size(),
                        offsets: layout.fields.iter().map(|f| f.offset).collect(),
                        args: arg_vars,
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });

                for t in temp_args {
                    all_instrs.push(IRInstruction::drop(t, expr.span, statement_id, ctx.current_scope));
                }

                return Ok((target, all_instrs));
            }

            // A call whose callee names a generic type is construction of a monomorphized instance:
            // infer the type arguments from the constructor arguments, instantiate, then build the
            // instance like an ordinary struct.
            if let Some(template) = ctx.generic_type_templates.get(&fn_name).cloned() {
                if args.len() != template.fields.len() {
                    return Err(CompileError::unexpected_error(
                        format!(
                            "type '{fn_name}' has {} field(s), got {} argument(s)",
                            template.fields.len(),
                            args.len()
                        ),
                        expr.span,
                    ));
                }

                let mut all_instrs = Vec::new();
                let mut arg_vars = Vec::with_capacity(args.len());
                let mut temp_args = Vec::new();
                let mut arg_types = Vec::with_capacity(args.len());
                for arg in args {
                    let (temp, _) = fresh_temp_var(arg, ctx, None);
                    ctx.set_scope_id(temp.id(), ctx.current_scope);
                    let (arg_var, instrs) =
                        flatten_expr_to_var(arg, ctx, temp, None, statement_id)?;
                    all_instrs.extend(instrs);
                    arg_types.push(ctx.get_type(arg_var.id()));
                    if arg_var.is_temp() {
                        temp_args.push(arg_var.clone());
                    }
                    arg_vars.push(arg_var);
                }

                let type_param_names: HashSet<String> =
                    template.type_params.iter().map(|tp| tp.name.clone()).collect();
                let mut bindings: HashMap<String, IntermediateType> = HashMap::new();
                for (field, arg_ty) in template.fields.iter().zip(arg_types.iter()) {
                    if let Err((name, existing, got)) =
                        unify_type_params(&field.ty, arg_ty, &type_param_names, &mut bindings)
                    {
                        return Err(CompileError::unexpected_error(
                            format!("conflicting types for '{name}': {existing} and {got}"),
                            expr.span,
                        ));
                    }
                }
                for tp in &template.type_params {
                    if !bindings.contains_key(&tp.name) {
                        return Err(CompileError::unexpected_error(
                            format!(
                                "could not infer type parameter '{}' of '{fn_name}'",
                                tp.name
                            ),
                            expr.span,
                        ));
                    }
                }

                let mangled = match instantiate_generic_type(ctx, &fn_name, &bindings, expr.span) {
                    Some(m) => m,
                    None => {
                        return Err(CompileError::internal_compiler_error(
                            "generic type template vanished during instantiation",
                        ));
                    }
                };
                let layout = ctx
                    .struct_layout(&mangled)
                    .cloned()
                    .expect("instantiated generic type has a layout");

                ctx.set_type(
                    target.id(),
                    IntermediateType::Custom { name: mangled },
                    expr.span,
                );

                all_instrs.push(IRInstruction {
                    kind: IRStmt::StructNew {
                        dest: target.clone(),
                        descriptor: layout.id,
                        size: layout.size(),
                        offsets: layout.fields.iter().map(|f| f.offset).collect(),
                        args: arg_vars,
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });

                for t in temp_args {
                    all_instrs.push(IRInstruction::drop(t, expr.span, statement_id, ctx.current_scope));
                }

                return Ok((target, all_instrs));
            }

            // A call whose callee names a variant of a generic enum: infer the enum's type arguments
            // from the payload (and complete any the payload does not fix from a `let x: Result[..]`
            // annotation hint), instantiate the enum, then build the concrete variant.
            if let Some(enum_tmpl_name) = ctx.generic_variant_owner.get(&fn_name).cloned() {
                let template = ctx
                    .enum_templates
                    .get(&enum_tmpl_name)
                    .cloned()
                    .expect("generic variant owner names a stored enum template");
                let variant = template
                    .variants
                    .iter()
                    .find(|v| v.name == fn_name)
                    .cloned()
                    .expect("generic variant owner names one of the template's variants");
                if args.len() != variant.payload.len() {
                    return Err(CompileError::unexpected_error(
                        format!(
                            "variant '{fn_name}' takes {} value(s), got {} argument(s)",
                            variant.payload.len(),
                            args.len()
                        ),
                        expr.span,
                    ));
                }

                let mut all_instrs = Vec::new();
                let mut arg_vars = Vec::with_capacity(args.len());
                let mut temp_args = Vec::new();
                let mut arg_types = Vec::with_capacity(args.len());
                for arg in args {
                    let (temp, _) = fresh_temp_var(arg, ctx, None);
                    ctx.set_scope_id(temp.id(), ctx.current_scope);
                    let (arg_var, instrs) =
                        flatten_expr_to_var(arg, ctx, temp, None, statement_id)?;
                    all_instrs.extend(instrs);
                    arg_types.push(ctx.get_type(arg_var.id()));
                    if arg_var.is_temp() {
                        temp_args.push(arg_var.clone());
                    }
                    arg_vars.push(arg_var);
                }

                // A resolved annotation hint (`let x: Result[Int, Error] = ...`) already names the
                // concrete enum instance, so use it directly; otherwise infer the instance from the
                // arguments (and any Generic hint).
                let resolved_instance = match hint {
                    Some(IntermediateType::Custom { name })
                        if ctx
                            .layout
                            .enum_layout(name)
                            .is_some_and(|e| e.variant(&fn_name).is_some()) =>
                    {
                        Some(name.clone())
                    }
                    _ => None,
                };
                let mangled = match resolved_instance {
                    Some(m) => m,
                    None => {
                        let bindings = enum_bindings_from_args_and_hint(
                            &enum_tmpl_name,
                            &template,
                            &variant.payload,
                            &arg_types,
                            hint,
                            &fn_name,
                            expr.span,
                        )?;
                        instantiate_generic_enum(ctx, &enum_tmpl_name, &bindings, expr.span)
                            .ok_or_else(|| {
                                CompileError::internal_compiler_error(
                                    "generic enum template vanished during instantiation",
                                )
                            })?
                    }
                };
                let variant_struct = variant_struct_name(&mangled, &fn_name);
                let layout = ctx
                    .struct_layout(&variant_struct)
                    .cloned()
                    .expect("instantiated enum variant has a layout");

                ctx.set_type(
                    target.id(),
                    IntermediateType::Custom { name: mangled },
                    expr.span,
                );

                all_instrs.push(IRInstruction {
                    kind: IRStmt::StructNew {
                        dest: target.clone(),
                        descriptor: layout.id,
                        size: layout.size(),
                        offsets: layout.fields.iter().map(|f| f.offset).collect(),
                        args: arg_vars,
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });

                for t in temp_args {
                    all_instrs.push(IRInstruction::drop(t, expr.span, statement_id, ctx.current_scope));
                }

                return Ok((target, all_instrs));
            }

            // A call to a free function or a generic. Resolve by the argument types: prefer an exact
            // concrete overload, then fall back to instantiating a generic template (so a concrete
            // overload specializes a generic of the same name).
            if !ctx.overloads.contains_key(&fn_name) && !ctx.generic_templates.contains_key(&fn_name) {
                return Err(CompileError::unexpected_error(
                    format!("call to undefined function '{fn_name}'"),
                    callee.span,
                ));
            }

            // Flatten the arguments once to learn their concrete types, used for resolution.
            let mut all_instrs = Vec::new();
            let mut arg_vars = Vec::new();
            let mut temp_args = Vec::new();
            let mut arg_types = Vec::new();
            for arg in args {
                let (temp, _) = fresh_temp_var(arg, ctx, None);
                ctx.set_scope_id(temp.id(), ctx.current_scope);
                let (arg_var, instrs) = flatten_expr_to_var(arg, ctx, temp, None, statement_id)?;
                all_instrs.extend(instrs);
                arg_types.push(ctx.get_type(arg_var.id()));
                if arg_var.is_temp() {
                    temp_args.push(arg_var.clone());
                }
                arg_vars.push(arg_var);
            }

            let concrete_link = ctx
                .overloads
                .get(&fn_name)
                .and_then(|es| es.iter().find(|e| e.params == arg_types).map(|e| e.link.clone()));

            let link = if let Some(link) = concrete_link {
                link
            } else if ctx.generic_templates.contains_key(&fn_name) {
                instantiate_generic_for_args(ctx, &fn_name, &arg_types, expr.span)?
            } else {
                let shown = arg_types
                    .iter()
                    .map(|t| t.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(CompileError::unexpected_error(
                    format!("no overload of '{fn_name}' matches argument types ({shown})"),
                    expr.span,
                ));
            };

            if let Some(sig) = ctx.function_table.get(&link) {
                if let Some(ret) = sig.ret.clone() {
                    ctx.set_type(target.id(), ret, expr.span);
                }
            }

            all_instrs.push(IRInstruction {
                kind: IRStmt::Call {
                    function_name: link,
                    args: arg_vars,
                    dest: target.clone(),
                },
                span: expr.span,
                statement_id,
                scope_id: ctx.current_scope,
            });

            for t in temp_args {
                all_instrs.push(IRInstruction::drop(t, expr.span, statement_id, ctx.current_scope));
            }

            Ok((target, all_instrs))
        }
        ExprKind::FieldAccess { base, field } => {
            // Evaluate the base object into a temp, then load the field into `target`.
            let (base_temp, _) = fresh_temp_var(base, ctx, None);
            ctx.set_scope_id(base_temp.id(), ctx.current_scope);
            let (base_var, mut instrs) =
                flatten_expr_to_var(base, ctx, base_temp.clone(), None, statement_id)?;

            // Use the resolved type from the type map, not the var's embedded type, which can be
            // stale for an intermediate temp (nested access like `a.b.c`).
            let struct_name = match ctx.get_type(base_var.id()) {
                IntermediateType::Custom { name } => name,
                other => {
                    return Err(CompileError::unexpected_error(
                        format!("type {other} has no fields"),
                        base.span,
                    ));
                }
            };
            let (offset, field_type) = match ctx
                .struct_layout(&struct_name)
                .and_then(|l| l.field(field).map(|f| (f.offset, f.typ.clone())))
            {
                Some(found) => found,
                None => {
                    return Err(CompileError::unexpected_error(
                        format!("type '{struct_name}' has no field '{field}'"),
                        expr.span,
                    ));
                }
            };

            ctx.set_type(target.id(), field_type, expr.span);
            instrs.push(IRInstruction {
                kind: IRStmt::FieldGet {
                    dest: target.clone(),
                    base: base_var.clone(),
                    offset,
                },
                span: expr.span,
                statement_id,
                scope_id: ctx.current_scope,
            });
            if base_var.is_temp() {
                instrs.push(IRInstruction::drop(
                    base_var,
                    expr.span,
                    statement_id,
                    ctx.current_scope,
                ));
            }
            Ok((target, instrs))
        }
        ExprKind::ArrayLit(elements) => {
            // Flatten each element, requiring a shared type, then allocate the array.
            let mut instrs = Vec::new();
            let mut elem_vars = Vec::with_capacity(elements.len());
            let mut temp_args = Vec::new();
            let mut inner: Option<IntermediateType> = None;
            for el in elements {
                let (temp, _) = fresh_temp_var(el, ctx, inner.as_ref());
                ctx.set_scope_id(temp.id(), ctx.current_scope);
                let (elem_var, el_instrs) =
                    flatten_expr_to_var(el, ctx, temp, inner.as_ref(), statement_id)?;
                instrs.extend(el_instrs);
                let elem_ty = ctx.get_type(elem_var.id());
                match &inner {
                    None => inner = Some(elem_ty),
                    Some(prev) if *prev != elem_ty => {
                        return Err(CompileError::unexpected_error(
                            format!("array elements must share a type: {prev} and {elem_ty}"),
                            el.span,
                        ));
                    }
                    _ => {}
                }
                if elem_var.is_temp() {
                    temp_args.push(elem_var.clone());
                }
                elem_vars.push(elem_var);
            }

            let Some(inner) = inner else {
                return Err(CompileError::unexpected_error(
                    "cannot infer the element type of an empty array literal".to_string(),
                    expr.span,
                ));
            };
            let elem_is_ref = matches!(
                inner,
                IntermediateType::Custom { .. }
                | IntermediateType::String
                | IntermediateType::Array { .. }
                | IntermediateType::List { .. }
                | IntermediateType::Map { .. }
                | IntermediateType::StrBuf
            );
            let descriptor = ctx.layout.get_or_create_array_descriptor(&inner);
            ctx.set_type(
                target.id(),
                IntermediateType::Array {
                    inner: Box::new(inner),
                },
                expr.span,
            );

            instrs.push(IRInstruction {
                kind: IRStmt::ArrayNew {
                    dest: target.clone(),
                    descriptor,
                    elem_is_ref,
                    elements: elem_vars,
                },
                span: expr.span,
                statement_id,
                scope_id: ctx.current_scope,
            });
            for t in temp_args {
                instrs.push(IRInstruction::drop(t, expr.span, statement_id, ctx.current_scope));
            }
            Ok((target, instrs))
        }
        ExprKind::Index { base, index } => {
            // Evaluate the array and the index, then read the element. The element type is the
            // array's inner type; codegen retains it if it is a reference.
            let (base_temp, _) = fresh_temp_var(base, ctx, None);
            ctx.set_scope_id(base_temp.id(), ctx.current_scope);
            let (base_var, mut instrs) =
                flatten_expr_to_var(base, ctx, base_temp, None, statement_id)?;

            // The element type and getter depend on the container. A map is indexed by its key (a
            // string); an array or list by an integer.
            let (elem_ty, getter, index_hint) = match ctx.get_type(base_var.id()) {
                IntermediateType::Array { inner } => (*inner, Builtin::ArrayGet, IntermediateType::Int),
                IntermediateType::List { inner } => (*inner, Builtin::ListGet, IntermediateType::Int),
                IntermediateType::Map { key, value } => (*value, Builtin::MapGet, *key),
                other => {
                    return Err(CompileError::unexpected_error(
                        format!("cannot index a value of type {other}"),
                        base.span,
                    ));
                }
            };

            let (idx_temp, _) = fresh_temp_var(index, ctx, Some(&index_hint));
            ctx.set_scope_id(idx_temp.id(), ctx.current_scope);
            let (idx_var, idx_instrs) =
                flatten_expr_to_var(index, ctx, idx_temp, Some(&index_hint), statement_id)?;
            instrs.extend(idx_instrs);

            ctx.set_type(target.id(), elem_ty, expr.span);
            let mut temp_args = Vec::new();
            if base_var.is_temp() {
                temp_args.push(base_var.clone());
            }
            if idx_var.is_temp() {
                temp_args.push(idx_var.clone());
            }
            instrs.push(IRInstruction {
                kind: IRStmt::CallBuiltin {
                    builtin: getter,
                    args: vec![base_var, idx_var],
                    dest: Some(target.clone()),
                },
                span: expr.span,
                statement_id,
                scope_id: ctx.current_scope,
            });
            for t in temp_args {
                instrs.push(IRInstruction::drop(t, expr.span, statement_id, ctx.current_scope));
            }
            Ok((target, instrs))
        }
        ExprKind::Match { scrutinee, arms } => {
            lower_match(scrutinee, arms, ctx, target, statement_id, true)
        }
        ExprKind::Try { inner } => lower_try(inner, ctx, target, expr.span, statement_id),
        ExprKind::Invalid => Ok((target, vec![])),
    }
}

/// Lower `e?`: yield the success payload, or return the error early from the enclosing function. `e`
/// must be a `Result` (Ok/Err) or `Option` (Some/None), and the enclosing function must return the
/// matching error kind. Reference counting is explicit here (rather than desugaring to `match`) so
/// the early return on the error path releases the scrutinee and the propagated payload correctly.
///
/// ```text
/// f()?      tag = f().descriptor         [error path]  e = f().payload
/// (Result)  if tag == Ok: goto ok        propagated = Err(e)   # of the enclosing Result
///                                        drop f(); drop e; return propagated
///           ok: target = f().payload; drop f()
/// ```
fn lower_try(
    inner: &Expr,
    ctx: &mut AnalysisContext,
    target: IRVar,
    span: Span,
    statement_id: usize,
) -> Result<(IRVar, Vec<IRInstruction>), CompileError> {
    use solid_snake_vm::executor::interpreted::opcode_impl::memory::DESCRIPTOR_OFFSET;
    let mut instrs = Vec::new();

    // The scrutinee value.
    let (res_temp, _) = fresh_temp_var(inner, ctx, None);
    ctx.set_scope_id(res_temp.id(), ctx.current_scope);
    let (res, res_instrs) = flatten_expr_to_var(inner, ctx, res_temp, None, statement_id)?;
    instrs.extend(res_instrs);

    // The scrutinee's enum, and whether it is a Result or an Option.
    let enum_name = match ctx.get_type(res.id()) {
        IntermediateType::Custom { name } if ctx.layout.enum_layout(&name).is_some() => name,
        other => {
            return Err(CompileError::unexpected_error(
                format!("`?` requires a Result or Option value, got '{other}'"),
                span,
            ));
        }
    };
    let layout = ctx.layout.enum_layout(&enum_name).expect("enum layout present");
    let is_result = layout.variant("Ok").is_some() && layout.variant("Err").is_some();
    let is_option = layout.variant("Some").is_some() && layout.variant("None").is_some();
    let (ok_name, err_name) = if is_result {
        ("Ok", "Err")
    } else if is_option {
        ("Some", "None")
    } else {
        return Err(CompileError::unexpected_error(
            format!("`?` requires a Result or Option value, got enum '{enum_name}'"),
            span,
        ));
    };

    // The success and error variant layouts of the scrutinee's enum.
    let ok_layout = ctx
        .struct_layout(&layout.variant(ok_name).expect("ok variant").struct_name)
        .cloned()
        .expect("ok variant layout");
    let err_layout = ctx
        .struct_layout(&layout.variant(err_name).expect("err variant").struct_name)
        .cloned()
        .expect("err variant layout");
    let ok_field = ok_layout.fields.first().cloned();
    let err_field = err_layout.fields.first().cloned();

    // The enclosing function must return the same error kind; find its matching error variant so the
    // propagated value has the right (enclosing) descriptor.
    let ret_enum = match &ctx.current_fn_ret {
        Some(IntermediateType::Custom { name }) => name.clone(),
        _ => String::new(),
    };
    let ret_layout = ctx.layout.enum_layout(&ret_enum).cloned();
    let ret_err_layout = ret_layout
        .as_ref()
        .and_then(|e| e.variant(err_name))
        .and_then(|v| ctx.struct_layout(&v.struct_name).cloned());
    let Some(ret_err_layout) = ret_err_layout else {
        let kind = if is_result { "Result" } else { "Option" };
        return Err(CompileError::unexpected_error(
            format!("`?` can only be used in a function that returns a {kind}"),
            span,
        ));
    };

    // Read the tag and jump to the success path when it is Ok/Some.
    let tag = fresh_temp_of_type(ctx, IntermediateType::Int, span);
    instrs.push(field_get(tag.clone(), res.clone(), DESCRIPTOR_OFFSET, span, statement_id, ctx.current_scope));
    let ok_id = fresh_temp_of_type(ctx, IntermediateType::Int, span);
    instrs.push(assign(ok_id.clone(), IRExpr::Int(ok_layout.id as i64), span, statement_id, ctx.current_scope));
    let cmp = fresh_temp_of_type(ctx, IntermediateType::Boolean, span);
    instrs.push(assign(
        cmp.clone(),
        IRExpr::Binary { op: BinaryOp::Equal, left: tag, right: ok_id },
        span,
        statement_id,
        ctx.current_scope,
    ));
    let ok_label = ctx.label_allocator.fresh_label(LabelKind::If);
    instrs.push(IRInstruction::jump_if(ok_label.clone(), cmp, span, statement_id, ctx.current_scope));

    // Error path (fall-through): rebuild the error with the enclosing enum's descriptor, release the
    // scrutinee and the extracted payload, and return.
    let mut err_args = Vec::new();
    let mut err_binding: Option<IRVar> = None;
    if let (Some(sf), Some(_)) = (err_field.as_ref(), ret_err_layout.fields.first()) {
        let e = fresh_temp_of_type(ctx, sf.typ.clone(), span);
        instrs.push(field_get(e.clone(), res.clone(), sf.offset, span, statement_id, ctx.current_scope));
        err_binding = Some(e.clone());
        err_args.push(e);
    }
    let propagated = fresh_temp_of_type(ctx, IntermediateType::Custom { name: ret_enum.clone() }, span);
    instrs.push(IRInstruction {
        kind: IRStmt::StructNew {
            dest: propagated.clone(),
            descriptor: ret_err_layout.id,
            size: ret_err_layout.size(),
            offsets: ret_err_layout.fields.iter().map(|f| f.offset).collect(),
            args: err_args,
        },
        span,
        statement_id,
        scope_id: ctx.current_scope,
    });
    if res.is_temp() {
        instrs.push(IRInstruction::drop(res.clone(), span, statement_id, ctx.current_scope));
    }
    if let Some(e) = err_binding {
        instrs.push(IRInstruction::drop(e, span, statement_id, ctx.current_scope));
    }
    instrs.extend(return_param_drops(ctx, Some(propagated.id()), span, statement_id));
    instrs.push(IRInstruction {
        kind: IRStmt::Return { value: Some(propagated) },
        span,
        statement_id,
        scope_id: ctx.current_scope,
    });

    // Success path: the payload becomes the value of the `?` expression, then the scrutinee is freed.
    instrs.push(IRInstruction::label(ok_label, span, statement_id, ctx.current_scope));
    if let Some(of) = ok_field {
        ctx.set_type(target.id(), of.typ.clone(), span);
        instrs.push(field_get(target.clone(), res.clone(), of.offset, span, statement_id, ctx.current_scope));
    }
    if res.is_temp() {
        instrs.push(IRInstruction::drop(res, span, statement_id, ctx.current_scope));
    }

    Ok((target, instrs))
}

/// A `FieldGet` IR instruction (codegen retains a reference destination).
fn field_get(
    dest: IRVar,
    base: IRVar,
    offset: usize,
    span: Span,
    statement_id: usize,
    scope_id: usize,
) -> IRInstruction {
    IRInstruction {
        kind: IRStmt::FieldGet { dest, base, offset },
        span,
        statement_id,
        scope_id,
    }
}

/// An `Assign` IR instruction.
fn assign(
    target: IRVar,
    value: IRExpr,
    span: Span,
    statement_id: usize,
    scope_id: usize,
) -> IRInstruction {
    IRInstruction {
        kind: IRStmt::Assign { target, value },
        span,
        statement_id,
        scope_id,
    }
}

/// Lower a `match`: read the scrutinee's variant tag (its descriptor id at offset 0), dispatch to the
/// matching arm, bind its payload, and run its body. A value-position arm (`case Ok(v): v`) writes its
/// value into `target`; a block arm runs for effect. Exhaustiveness is required, so the fall-through
/// after the tag checks is never taken. Mirrors the if-chain lowering, with tag equality as the
/// condition and a payload-binding prologue per arm.
fn lower_match(
    scrutinee: &Expr,
    arms: &[MatchArm],
    ctx: &mut AnalysisContext,
    target: IRVar,
    statement_id: usize,
    value_position: bool,
) -> Result<(IRVar, Vec<IRInstruction>), CompileError> {
    use solid_snake_vm::executor::interpreted::opcode_impl::memory::DESCRIPTOR_OFFSET;
    let span = scrutinee.span;
    let mut instrs = Vec::new();

    // The scrutinee, into a temp, and its enum type.
    let (s_temp, _) = fresh_temp_var(scrutinee, ctx, None);
    ctx.set_scope_id(s_temp.id(), ctx.current_scope);
    let (s_var, s_instrs) = flatten_expr_to_var(scrutinee, ctx, s_temp, None, statement_id)?;
    instrs.extend(s_instrs);

    let enum_name = match ctx.get_type(s_var.id()) {
        IntermediateType::Custom { name } if ctx.layout.enum_layout(&name).is_some() => name,
        other => {
            return Err(CompileError::unexpected_error(
                format!("`match` expects an enum value, got '{other}'"),
                span,
            ));
        }
    };
    let enum_layout = ctx
        .layout
        .enum_layout(&enum_name)
        .cloned()
        .expect("enum layout present");

    // Every arm must name a variant of this enum with the right binding arity; every variant must be
    // covered exactly once (no wildcard yet).
    let mut covered: Vec<&str> = Vec::new();
    for arm in arms {
        let Some(variant) = enum_layout.variant(&arm.pattern.variant) else {
            return Err(CompileError::unexpected_error(
                format!(
                    "'{}' is not a variant of enum '{}'",
                    arm.pattern.variant, enum_name
                ),
                arm.pattern.span,
            ));
        };
        let vlayout = ctx
            .struct_layout(&variant.struct_name)
            .expect("variant backing layout present");
        if arm.pattern.bindings.len() != vlayout.fields.len() {
            return Err(CompileError::unexpected_error(
                format!(
                    "variant '{}' binds {} value(s), the pattern has {}",
                    arm.pattern.variant,
                    vlayout.fields.len(),
                    arm.pattern.bindings.len()
                ),
                arm.pattern.span,
            ));
        }
        if covered.contains(&arm.pattern.variant.as_str()) {
            return Err(CompileError::unexpected_error(
                format!("variant '{}' is matched more than once", arm.pattern.variant),
                arm.pattern.span,
            ));
        }
        covered.push(arm.pattern.variant.as_str());
    }
    let missing: Vec<String> = enum_layout
        .variants
        .iter()
        .filter(|v| !covered.contains(&v.name.as_str()))
        .map(|v| v.name.clone())
        .collect();
    if !missing.is_empty() {
        return Err(CompileError::unexpected_error(
            format!(
                "`match` on '{enum_name}' does not cover variant(s): {}",
                missing.join(", ")
            ),
            span,
        ));
    }

    // Read the variant tag (descriptor id) into a temp. Compared as Int (small ids), since `==`
    // has an Int opcode.
    let tag_var = fresh_temp_of_type(ctx, IntermediateType::Int, span);
    instrs.push(IRInstruction {
        kind: IRStmt::FieldGet {
            dest: tag_var.clone(),
            base: s_var.clone(),
            offset: DESCRIPTOR_OFFSET,
        },
        span,
        statement_id,
        scope_id: ctx.current_scope,
    });

    let exit_label = ctx.label_allocator.fresh_label(LabelKind::End);

    // For each arm, compare the tag to the variant's descriptor id and jump to the arm on a match.
    let mut arm_labels = Vec::with_capacity(arms.len());
    for arm in arms {
        let variant = enum_layout
            .variant(&arm.pattern.variant)
            .expect("variant checked above");
        let vlayout = ctx
            .struct_layout(&variant.struct_name)
            .cloned()
            .expect("variant backing layout present");
        let desc_id = vlayout.id as i64;

        let id_var = fresh_temp_of_type(ctx, IntermediateType::Int, span);
        instrs.push(IRInstruction {
            kind: IRStmt::Assign {
                target: id_var.clone(),
                value: IRExpr::Int(desc_id),
            },
            span,
            statement_id,
            scope_id: ctx.current_scope,
        });
        let cmp_var = fresh_temp_of_type(ctx, IntermediateType::Boolean, span);
        instrs.push(IRInstruction {
            kind: IRStmt::Assign {
                target: cmp_var.clone(),
                value: IRExpr::Binary {
                    op: BinaryOp::Equal,
                    left: tag_var.clone(),
                    right: id_var,
                },
            },
            span,
            statement_id,
            scope_id: ctx.current_scope,
        });
        let arm_label = ctx.label_allocator.fresh_label(LabelKind::If);
        instrs.push(IRInstruction::jump_if(
            arm_label.clone(),
            cmp_var,
            span,
            statement_id,
            ctx.current_scope,
        ));
        arm_labels.push((arm_label, arm, vlayout));
    }
    // Exhaustive, so this is never reached; jump to the exit to keep control flow well-formed.
    instrs.push(IRInstruction::jump(exit_label.clone(), span, statement_id, ctx.current_scope));

    for (arm_label, arm, vlayout) in arm_labels {
        instrs.push(IRInstruction::label(arm_label, span, statement_id, ctx.current_scope));

        let arm_scope = create_new_scope(ctx, false);
        let parent_scope = ctx.current_scope;
        ctx.current_scope = arm_scope;

        // Bind each payload slot to its name; FieldGet retains a reference binding. Collect the
        // bindings so each is released at the end of the arm, balancing that retain. A binding that
        // escapes (`case Ok(v): v`) is not harmed: the arm value gets its own reference when assigned
        // into `target`, so dropping the binding only releases the arm-local reference.
        let mut bindings = Vec::new();
        for (i, binding) in arm.pattern.bindings.iter().enumerate() {
            let field = vlayout.fields[i].clone();
            let vinfo = VariableInfo {
                name: binding.clone(),
                id: ctx.var_counter,
                declared_span: span,
                declared_at: statement_id,
                is_init_scope: true,
                last_used: None,
                moved: false,
                last_mutated: Some(statement_id),
                scope_id: arm_scope,
                shadowed: false,
            };
            ctx.set_type(vinfo.id, field.typ.clone(), span);
            ctx.set_scope_id(vinfo.id, arm_scope);
            ctx.var_counter += 1;
            let bind_var = IRVar::Var {
                metadata: vinfo.metadata(field.typ.clone(), span),
            };
            instrs.push(IRInstruction {
                kind: IRStmt::FieldGet {
                    dest: bind_var.clone(),
                    base: s_var.clone(),
                    offset: field.offset,
                },
                span,
                statement_id,
                scope_id: arm_scope,
            });
            ctx.scopes.scopes[arm_scope]
                .vars
                .insert(binding.clone(), vinfo);
            bindings.push(bind_var);
        }

        // The body: an inline expression writes its value into `target`; a block runs for effect.
        match &arm.body {
            MatchArmBody::Expr(e) => {
                // The arm value's type (bindings are in scope) becomes the match target's type, since
                // the flatten of a computed expression writes in place without back-patching it.
                let arm_type = infer_expr_type(e, ctx);
                let (result_var, body_instrs) =
                    flatten_expr_to_var(e, ctx, target.clone(), Some(target.typ()), statement_id)?;
                instrs.extend(body_instrs);
                if !matches!(arm_type, IntermediateType::Indeterminate) {
                    ctx.set_type(target.id(), arm_type, span);
                } else if !matches!(result_var.typ(), IntermediateType::Indeterminate) {
                    ctx.set_type(target.id(), result_var.typ().clone(), span);
                }
                if result_var != target {
                    // A variable result aliases its value, so the assignment retains it (codegen
                    // retains a var-to-var assign), giving `target` its own reference.
                    instrs.push(IRInstruction {
                        kind: IRStmt::Assign {
                            target: target.clone(),
                            value: IRExpr::Var(result_var),
                        },
                        span,
                        statement_id,
                        scope_id: ctx.current_scope,
                    });
                }
            }
            MatchArmBody::Block(stmts) => {
                let body_scope = create_new_scope(ctx, false);
                ctx.current_scope = body_scope;

                // In value position, the block's trailing expression is the arm's value: lower the
                // leading statements for effect, then flatten the trailing expression into `target`.
                // A statement match runs the whole block for effect. Without this the trailing
                // expression was dropped and the match result left unassigned.
                let tail_expr = if value_position {
                    match stmts.split_last() {
                        Some((last, _)) => match &last.node {
                            ASTNode::ExprStmt(e) => Some(e.clone()),
                            _ => None,
                        },
                        None => None,
                    }
                } else {
                    None
                };
                let lead = if tail_expr.is_some() {
                    &stmts[..stmts.len() - 1]
                } else {
                    &stmts[..]
                };

                let start = ctx.ir_output.len();
                create_scopes_map_ast(lead, ctx, ctx.current_repeat);
                let block_instrs = ctx.ir_output.split_off(start);

                if let Some(e) = tail_expr {
                    // The block's own scope-end drops (which `create_scopes_map_ast` appends, each
                    // flagged `scope_end`) must fire after the trailing expression reads the block's
                    // locals, not before. Split that trailing drop batch off, emit the value
                    // expression into `target`, then the deferred drops. Without this the block's
                    // locals were freed before the value read them, so the arm produced a stale or
                    // unassigned result.
                    let mut split = block_instrs.len();
                    while split > 0
                        && matches!(
                            block_instrs[split - 1].kind,
                            IRStmt::Drop { scope_end: true, .. }
                        )
                    {
                        split -= 1;
                    }
                    let deferred_drops = block_instrs[split..].to_vec();
                    instrs.extend_from_slice(&block_instrs[..split]);

                    let arm_type = infer_expr_type(&e, ctx);
                    let (result_var, body_instrs) = flatten_expr_to_var(
                        &e,
                        ctx,
                        target.clone(),
                        Some(target.typ()),
                        statement_id,
                    )?;
                    instrs.extend(body_instrs);
                    if !matches!(arm_type, IntermediateType::Indeterminate) {
                        ctx.set_type(target.id(), arm_type, span);
                    } else if !matches!(result_var.typ(), IntermediateType::Indeterminate) {
                        ctx.set_type(target.id(), result_var.typ().clone(), span);
                    }
                    if result_var != target {
                        instrs.push(IRInstruction {
                            kind: IRStmt::Assign {
                                target: target.clone(),
                                value: IRExpr::Var(result_var),
                            },
                            span,
                            statement_id,
                            scope_id: ctx.current_scope,
                        });
                    }
                    instrs.extend(deferred_drops);
                } else {
                    instrs.extend(block_instrs);
                }
                ctx.current_scope = arm_scope;
            }
        }

        // Release each binding, balancing the FieldGet retain (a no-op for a scalar binding).
        for bind_var in bindings {
            instrs.push(IRInstruction::drop(bind_var, span, statement_id, ctx.current_scope));
        }

        ctx.current_scope = parent_scope;
        instrs.push(IRInstruction::jump(exit_label.clone(), span, statement_id, ctx.current_scope));
    }

    instrs.push(IRInstruction::label(exit_label, span, statement_id, ctx.current_scope));

    // The scrutinee is consumed by the match; release it if it was a temp built here.
    if s_var.is_temp() {
        instrs.push(IRInstruction::drop(s_var, span, statement_id, ctx.current_scope));
    }

    Ok((target, instrs))
}

/// The declared parameter types of an `@intrinsic.builtin` call, or empty when the name is not an
/// intrinsic binding (so its arguments carry no declared type to check against). Returned owned so
/// the caller can borrow `ctx` mutably while flattening the arguments. The prelude declares each
/// intrinsic under its canonical name, so a builtin's `name()` is a valid key here.
fn intrinsic_param_types(ctx: &AnalysisContext, fn_name: &str) -> Vec<IntermediateType> {
    ctx.intrinsic_bindings
        .get(fn_name)
        .map(|b| b.param_types.clone())
        .unwrap_or_default()
}

/// Resolve a call name to a builtin, dispatching the collection operations that a map shares with a
/// list (`set`, `len`) by the receiver type, and recognizing the map-only `has`. Returns `None` for
/// anything that is not a builtin (a user function call). `map()` construction is handled separately.
fn builtin_for_call(fn_name: &str, args: &[Expr], ctx: &AnalysisContext) -> Option<Builtin> {
    // Prelude-declared bindings first: an `@intrinsic.builtin` declaration is the source of truth
    // for the names it binds, and `from_name` keeps only the compiler-dispatched intrinsics.
    if let Some(b) = ctx.intrinsic_bindings.get(fn_name) {
        return Some(b.builtin);
    }
    let arg0_is_map = args
        .first()
        .map(|a| matches!(infer_expr_type(a, ctx), IntermediateType::Map { .. }))
        .unwrap_or(false);
    if let Some(b) = Builtin::from_name(fn_name) {
        return Some(match b {
            Builtin::Set if arg0_is_map => Builtin::MapSet,
            Builtin::Len if arg0_is_map => Builtin::MapLen,
            other => other,
        });
    }
    match fn_name {
        "has" if arg0_is_map => Some(Builtin::MapHas),
        _ => None,
    }
}

/// Lower a builtin call statement (for example `print(x)`) into a `CallBuiltin`, flattening its
/// arguments into temporaries and dropping those temporaries afterward.
fn lower_builtin_call(
    builtin: Builtin,
    args: &[Expr],
    call_expr: &Expr,
    ctx: &mut AnalysisContext,
    statement_id: usize,
) {
    // `print` is a desugar over the raw output primitives: each argument is converted with `str`
    // and written with `write_str`, separated by spaces, with a trailing newline. This keeps the
    // native layer to the raw writers rather than a typed writer per scalar type.
    if builtin == Builtin::Print {
        let span = call_expr.span;
        for (i, arg) in args.iter().enumerate() {
            if i > 0 {
                lower_builtin_call(
                    Builtin::WriteByte,
                    &[Expr::int(b' ' as i64, span, statement_id)],
                    call_expr,
                    ctx,
                    statement_id,
                );
            }
            let str_call = Expr::call(
                Expr::variable("str".to_string(), span, statement_id),
                vec![arg.clone()],
                span,
                statement_id,
            );
            lower_builtin_call(Builtin::WriteStr, &[str_call], call_expr, ctx, statement_id);
        }
        lower_builtin_call(
            Builtin::WriteByte,
            &[Expr::int(b'\n' as i64, span, statement_id)],
            call_expr,
            ctx,
            statement_id,
        );
        return;
    }

    if let Some(arity) = builtin.arity() {
        if args.len() != arity {
            ctx.errors.push_error(CompileError::unexpected_error(
                format!(
                    "'{}' expects {} argument(s), got {}",
                    builtin.name(),
                    arity,
                    args.len()
                ),
                call_expr.span,
            ));
            return;
        }
    }

    // Check arguments against the intrinsic's declared parameter types, so an ill-typed effect-only
    // call (for example `buf_push(b, 42)`) is a compile error rather than a value the VM would read
    // as the wrong kind of object. Non-intrinsic builtins carry no declared types here.
    let param_types = intrinsic_param_types(ctx, builtin.name());

    let mut arg_vars = Vec::with_capacity(args.len());
    let mut temp_args = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        let hint = param_types.get(i);
        let (temp, _) = fresh_temp_var(arg, ctx, hint);
        ctx.set_scope_id(temp.id(), ctx.current_scope);
        match flatten_expr_to_var(arg, ctx, temp.clone(), hint, statement_id) {
            Ok((arg_var, mut instrs)) => {
                ctx.ir_output.append(&mut instrs);
                if arg_var.is_temp() {
                    temp_args.push(arg_var.clone());
                }
                arg_vars.push(arg_var);
            }
            Err(e) => {
                ctx.errors.push_error(e);
                return;
            }
        }
    }

    ctx.ir_output.push(IRInstruction {
        kind: IRStmt::CallBuiltin {
            builtin,
            args: arg_vars,
            dest: None,
        },
        span: call_expr.span,
        statement_id,
        scope_id: ctx.current_scope,
    });

    for t in temp_args {
        ctx.ir_output
            .push(IRInstruction::drop(t, call_expr.span, statement_id, ctx.current_scope));
    }
}

fn emit_assign_var(
    var_data: VariableMetadata,
    expr: &Expr,
    ctx: &mut AnalysisContext,
    span: Span,
    statement_id: usize,
) -> Vec<IRInstruction> {
    let target_var = IRVar::Var { metadata: var_data };
    let (result_var, mut instrs) = match flatten_expr_to_var(
        expr,
        ctx,
        target_var.clone(),
        Some(target_var.typ()),
        statement_id,
    ) {
        Ok(res) => res,
        Err(err) => {
            ctx.errors.push_error(err);
            return vec![];
        }
    };

    // Only add explicit assignment if flatten_expr didn't already do it into target
    if result_var != target_var {
        // Assigning one variable to another carries the source's type to the target. Flatten only
        // back-patches the target type for expressions it builds in place (calls, literals), so a
        // plain `let b = a` would otherwise leave `b` untyped and break later indexing or iteration.
        if !matches!(result_var.typ(), IntermediateType::Indeterminate) {
            ctx.set_type(target_var.id(), result_var.typ().clone(), span);
        }
        instrs.push(IRInstruction {
            kind: IRStmt::Assign {
                target: target_var,
                value: IRExpr::Var(result_var),
            },
            span,
            statement_id,
            scope_id: ctx.current_scope,
        });
    }

    instrs
}

/// Release the current function's live reference-typed variables before a `return`: the parameters
/// (in the function scope) and every initialized local on the scope chain from the return's scope
/// up to the function scope. The scope-end drops are emitted after each block and so land textually
/// after the return, where they never run, so each return path must do its own releasing. The value
/// being returned is skipped, since returning transfers its ownership to the caller.
fn emit_return_param_drops(
    ctx: &mut AnalysisContext,
    returned_id: Option<usize>,
    span: Span,
    return_stmt: usize,
) {
    let drops = return_param_drops(ctx, returned_id, span, return_stmt);
    ctx.ir_output.extend(drops);
}

/// The drops a `return` must emit (see `emit_return_param_drops`), as a list so they can be spliced
/// into an instruction stream being built (the `?` early-return path) rather than pushed straight
/// to `ir_output`.
///
/// A local is released only when its declaration precedes the return (`declared_at` is in statement
/// order): a variable declared textually after the return is not initialized on this path, or in a
/// loop body was already released when the scope last closed, and releasing it would corrupt the
/// count. Parameters are always initialized and always released.
fn return_param_drops(
    ctx: &AnalysisContext,
    returned_id: Option<usize>,
    span: Span,
    return_stmt: usize,
) -> Vec<IRInstruction> {
    // A finalizer borrows its dying object: the runtime invokes it without a retain, so releasing
    // `self` here would underflow the count and re-enter collection.
    if ctx.current_fn_is_finalizer {
        return Vec::new();
    }
    let Some(fn_scope) = ctx.current_fn_scope else {
        return Vec::new();
    };
    let mut drops = Vec::new();
    let mut scope = ctx.current_scope;
    loop {
        let is_fn_scope = scope == fn_scope;
        for v in ctx.scopes.scopes[scope].vars.values().filter(|v| {
            !v.moved
                && Some(v.id) != returned_id
                && (is_fn_scope || v.declared_at < return_stmt)
        }) {
            let typ = ctx.get_type(v.id);
            if matches!(typ, IntermediateType::Custom { .. }
                    | IntermediateType::String
                    | IntermediateType::Array { .. }
                    | IntermediateType::List { .. }
                    | IntermediateType::Map { .. }
                    | IntermediateType::StrBuf) {
                let var = IRVar::Var {
                    metadata: v.metadata(typ, span),
                };
                drops.push(IRInstruction::drop_scope_end(var, span, scope));
            }
        }
        if is_fn_scope {
            break;
        }
        match ctx.scopes.scopes[scope].parent_index {
            Some(parent) => scope = parent,
            // The return sits outside the function scope chain (top level): nothing to release.
            None => break,
        }
    }
    drops
}

/// The drops a `break` or `continue` must emit before its jump: every reference-typed variable
/// declared before the statement in the scopes from the current one up to and including the
/// innermost loop's body scope. Without these the jump skips the body's scope-end drops, leaking
/// each continued or broken iteration's references. The loop-exit counterpart of
/// `return_param_drops`, and disjoint from the fall-through path, whose own scope-end drops the
/// jump never reaches.
fn loop_exit_drops(ctx: &AnalysisContext, span: Span, stmt_id: usize) -> Vec<IRInstruction> {
    let Some(&body_scope) = ctx.loop_body_scopes.last() else {
        return Vec::new();
    };
    let mut drops = Vec::new();
    let mut scope = ctx.current_scope;
    loop {
        for v in ctx.scopes.scopes[scope]
            .vars
            .values()
            .filter(|v| !v.moved && v.declared_at < stmt_id)
        {
            let typ = ctx.get_type(v.id);
            if matches!(typ, IntermediateType::Custom { .. }
                    | IntermediateType::String
                    | IntermediateType::Array { .. }
                    | IntermediateType::List { .. }
                    | IntermediateType::Map { .. }
                    | IntermediateType::StrBuf) {
                let var = IRVar::Var {
                    metadata: v.metadata(typ, span),
                };
                drops.push(IRInstruction::drop_scope_end(var, span, scope));
            }
        }
        if scope == body_scope {
            break;
        }
        match ctx.scopes.scopes[scope].parent_index {
            Some(parent) => scope = parent,
            // The statement sits outside the loop's scope chain, which the label stack should
            // preclude, so there is nothing further to release.
            None => break,
        }
    }
    drops
}

/// Lower one function definition into an IR function unit: bind its parameters as locals of a fresh
/// scope, lower its body, and record the unit. Shared by ordinary function lowering and by
/// monomorphized generic instances.
fn lower_function_unit(
    ctx: &mut AnalysisContext,
    name: &str,
    params: &[Param],
    ret: &Option<IntermediateType>,
    body: &[ASTNodeContainer],
    statement_id: usize,
) {
    let sig_id = match ctx.function_table.get(name) {
        Some(sig) => sig.id,
        // The signature is registered before lowering, so a missing entry is an ICE.
        None => {
            ctx.errors.push_error(CompileError::internal_compiler_error(
                "function not registered before lowering",
            ));
            return;
        }
    };

    let fn_scope = create_new_scope(ctx, false);
    let parent_scope = ctx.current_scope;
    let saved_ret = ctx.current_fn_ret.take();
    let saved_fn_scope = ctx.current_fn_scope.take();
    let saved_finalizer = ctx.current_fn_is_finalizer;
    // A `Type.delete` on a Delete-conforming type is the finalizer; its `self` is borrowed.
    ctx.current_fn_is_finalizer = name
        .strip_suffix(".delete")
        .is_some_and(|t| ctx.protocols.conforms(t, DELETE_PROTOCOL));
    ctx.current_scope = fn_scope;
    // A generic type in the return position (`-> Result[Int, E]`) is monomorphized to its concrete
    // type, so it matches values built inside the body, hints a bare `return None`, and is what the
    // typed function records (an unresolved generic here would fail type resolution).
    let resolved_ret = ret
        .as_ref()
        .map(|t| resolve_declared_type(ctx, t, Span::default()));
    ctx.current_fn_ret = resolved_ret.clone();
    ctx.current_fn_scope = Some(fn_scope);

    // Parameters are locals of the function scope, arriving in R1.. at runtime. A generic parameter
    // type (`o: Option[Int]`) is monomorphized so matching and field access resolve.
    let mut ir_params = Vec::with_capacity(params.len());
    for p in params {
        let p_ty = resolve_declared_type(ctx, &p.ty, p.span);
        let id = ctx.var_counter;
        ctx.var_counter += 1;
        let vinfo = VariableInfo {
            name: p.name.clone(),
            id,
            declared_span: p.span,
            declared_at: statement_id,
            last_used: None,
            last_mutated: Some(statement_id),
            moved: false,
            scope_id: fn_scope,
            is_init_scope: true,
            shadowed: false,
        };
        ctx.set_type(id, p_ty.clone(), p.span);
        ctx.set_scope_id(id, fn_scope);
        ctx.scopes.scopes[fn_scope].vars.insert(p.name.clone(), vinfo);
        ir_params.push(IrParam {
            name: p.name.clone(),
            id,
            typ: p_ty,
            span: p.span,
        });
    }

    let body_start = ctx.ir_output.len();
    create_scopes_map_ast(body, ctx, None);
    let body_ir = ctx.ir_output.split_off(body_start);

    ctx.current_scope = parent_scope;
    ctx.current_fn_ret = saved_ret;
    ctx.current_fn_scope = saved_fn_scope;
    ctx.current_fn_is_finalizer = saved_finalizer;

    ctx.functions_lenient.push(IrFunction {
        id: sig_id,
        name: name.to_string(),
        params: ir_params,
        ret: resolved_ret,
        body: body_ir,
        // Filled in by resolve_types once the global var count is known.
        var_count: 0,
    });
}

/// Desugar `for x in seq:` into `let it = <iter_expr>; while it.has_next(): let x = it.next();
/// body`. Iteration is ordinary method calls (`has_next`/`next`) on the iterator, so the prelude
/// `Range`, the built-in collection iterators, and any user type share one path. `iter_expr` acquires
/// the iterator: `seq.iter()` for a user iterable, or a collection iterator constructor for arrays
/// and lists.
fn for_loop_nodes(
    iter_expr: Expr,
    var: &str,
    body: &[ASTNodeContainer],
    span: Span,
    sid: usize,
) -> Vec<ASTNodeContainer> {
    let it_name = format!("$it_{sid}");

    let let_it = ASTNodeContainer {
        node: ASTNode::VarDecl(VarName::new(it_name.clone(), span), None, Some(iter_expr)),
        span,
        statement_id: sid,
    };

    let condition = Expr::call(
        Expr::field_access(
            Expr::variable(it_name.clone(), span, sid),
            "has_next".to_string(),
            span,
            sid,
        ),
        Vec::new(),
        span,
        sid,
    );
    let next_call = Expr::call(
        Expr::field_access(
            Expr::variable(it_name, span, sid),
            "next".to_string(),
            span,
            sid,
        ),
        Vec::new(),
        span,
        sid,
    );
    let mut while_body = vec![ASTNodeContainer {
        node: ASTNode::VarDecl(VarName::new(var.to_string(), span), None, Some(next_call)),
        span,
        statement_id: sid,
    }];
    while_body.extend(body.iter().cloned());

    vec![
        let_it,
        ASTNodeContainer {
            node: ASTNode::WhileStmt {
                condition,
                body: while_body,
            },
            span,
            statement_id: sid,
        },
    ]
}

/// Resolve an expression's static type without committing any IR, so a desugar can branch on it and
/// still be lowered in a single pass. This is the seed of a type-checking pass: `infer_expr_type`
/// computes the type structurally from the environment rather than by lowering, so it has no side
/// effects and needs no rollback.
fn resolve_expr_type(expr: &Expr, ctx: &AnalysisContext) -> IntermediateType {
    infer_expr_type(expr, ctx)
}

/// Infer an expression's static type from the type environment, struct layouts, and function
/// signatures, without emitting IR or mutating anything. This is the structural type-inference engine
/// the typing pass is built on. It mirrors the type decisions lowering makes, so the two agree; the
/// intent is for lowering to eventually consume these types rather than recompute them.
fn infer_expr_type(expr: &Expr, ctx: &AnalysisContext) -> IntermediateType {
    match &expr.kind {
        ExprKind::Bool(_) => IntermediateType::Boolean,
        ExprKind::Int(_) => IntermediateType::Int,
        ExprKind::UInt(_) => IntermediateType::UInt,
        ExprKind::Float(_) => IntermediateType::Float,
        ExprKind::Number(_) => IntermediateType::Number,
        ExprKind::String(_) => IntermediateType::String,
        ExprKind::Invalid => IntermediateType::Indeterminate,
        ExprKind::Variable(varname) => ctx
            .scopes
            .var_access_from_scope(varname.name(), ctx.current_scope)
            .map(|scope_idx| {
                let id = ctx.scopes.scopes[scope_idx].vars[varname.name()].id;
                ctx.get_type(id)
            })
            .unwrap_or(IntermediateType::Indeterminate),
        ExprKind::UnaryOp { op, expr: inner } => match op {
            UnaryOp::Not => IntermediateType::Boolean,
            _ => infer_expr_type(inner, ctx),
        },
        ExprKind::BinaryOp { left, op, right } => {
            if op.is_comparison() {
                return IntermediateType::Boolean;
            }
            let l = infer_expr_type(left, ctx);
            let r = infer_expr_type(right, ctx);
            l.try_apply_type_hint(&r, expr.span).unwrap_or(l)
        }
        ExprKind::ArrayLit(elements) => IntermediateType::Array {
            inner: Box::new(
                elements
                    .first()
                    .map(|e| infer_expr_type(e, ctx))
                    .unwrap_or(IntermediateType::Indeterminate),
            ),
        },
        ExprKind::Index { base, .. } => match infer_expr_type(base, ctx) {
            IntermediateType::Array { inner } | IntermediateType::List { inner } => *inner,
            IntermediateType::Map { value, .. } => *value,
            _ => IntermediateType::Indeterminate,
        },
        ExprKind::FieldAccess { base, field } => match infer_expr_type(base, ctx) {
            IntermediateType::Custom { name } => ctx
                .struct_layout(&name)
                .and_then(|l| l.field(field))
                .map(|f| f.typ.clone())
                .unwrap_or(IntermediateType::Indeterminate),
            _ => IntermediateType::Indeterminate,
        },
        ExprKind::Call { callee, args } => infer_call_type(callee, args, ctx),
        // A match's value type is the unified type of its arms, which can depend on arm bindings not
        // available to this pure inference pass; the lowering (flatten) sets the concrete type.
        ExprKind::Match { .. } => IntermediateType::Indeterminate,
        // `e?` yields the success payload: the first field of the `Ok`/`Some` variant of e's enum.
        ExprKind::Try { inner } => {
            let payload = match infer_expr_type(inner, ctx) {
                IntermediateType::Custom { name } => ctx
                    .layout
                    .enum_layout(&name)
                    .and_then(|e| e.variant("Ok").or_else(|| e.variant("Some")))
                    .and_then(|v| ctx.struct_layout(&v.struct_name))
                    .and_then(|l| l.fields.first())
                    .map(|f| f.typ.clone()),
                _ => None,
            };
            payload.unwrap_or(IntermediateType::Indeterminate)
        }
    }
}

/// Infer the type of a call expression: a method call, a builtin, a struct or generic-type
/// construction, or a free or generic function call.
fn infer_call_type(callee: &Expr, args: &[Expr], ctx: &AnalysisContext) -> IntermediateType {
    // A method call `receiver.method(args)` resolves on the receiver type.
    if let ExprKind::FieldAccess { base, field } = &callee.kind {
        let IntermediateType::Custom { name } = infer_expr_type(base, ctx) else {
            return IntermediateType::Indeterminate;
        };
        let mut arg_types = vec![IntermediateType::Custom { name: name.clone() }];
        arg_types.extend(args.iter().map(|a| infer_expr_type(a, ctx)));
        return resolve_overload_ret(ctx, &method_fn_name(&name, field), &arg_types);
    }

    let ExprKind::Variable(varname) = &callee.kind else {
        return IntermediateType::Indeterminate;
    };
    let name = varname.name();

    // `list(array)` builds a list whose element type is the array's element type.
    if name == "list" {
        return match args.first().map(|a| infer_expr_type(a, ctx)) {
            Some(IntermediateType::Array { inner }) => IntermediateType::List { inner },
            _ => IntermediateType::Indeterminate,
        };
    }

    if let Some(binding) = ctx.intrinsic_bindings.get(name) {
        return binding.builtin.ret_type().unwrap_or(IntermediateType::Indeterminate);
    }
    if let Some(builtin) = Builtin::from_name(name) {
        return builtin.ret_type().unwrap_or(IntermediateType::Indeterminate);
    }

    // A plain struct construction yields the nominal type.
    if ctx.struct_layout(name).is_some() {
        return IntermediateType::Custom { name: name.to_string() };
    }

    // A generic type construction yields the mangled instance type, its arguments inferred from the
    // constructor arguments (without instantiating).
    if let Some(template) = ctx.generic_type_templates.get(name) {
        let arg_types: Vec<IntermediateType> = args.iter().map(|a| infer_expr_type(a, ctx)).collect();
        if let Some(bindings) = infer_type_bindings(&template.type_params, &template.fields.iter().map(|f| f.ty.clone()).collect::<Vec<_>>(), &arg_types) {
            return IntermediateType::Custom {
                name: mangle_instance(name, &template.type_params, &bindings),
            };
        }
        return IntermediateType::Indeterminate;
    }

    // A concrete overload, else a generic function whose return type is the template return with the
    // inferred type arguments substituted.
    let arg_types: Vec<IntermediateType> = args.iter().map(|a| infer_expr_type(a, ctx)).collect();
    let concrete = resolve_overload_ret(ctx, name, &arg_types);
    if !matches!(concrete, IntermediateType::Indeterminate) {
        return concrete;
    }
    if let Some(template) = ctx.generic_templates.get(name) {
        let param_types: Vec<IntermediateType> = template.params.iter().map(|p| p.ty.clone()).collect();
        if let Some(bindings) = infer_type_bindings(&template.type_params, &param_types, &arg_types) {
            return template
                .ret
                .as_ref()
                .map(|t| substitute_type(t, &bindings))
                .unwrap_or(IntermediateType::Indeterminate);
        }
    }
    IntermediateType::Indeterminate
}

/// Report a type error if `typ` is not `Bool`. Used for the conditions of `if`, `elif`, and `while`,
/// which must be boolean. Centralizes the check that was duplicated at each condition site.
fn require_boolean(ctx: &mut AnalysisContext, typ: &IntermediateType, span: Span) {
    if typ != &IntermediateType::Boolean {
        ctx.errors.push_error(CompileError::type_mismatch(
            "Bool",
            format!("{typ:?}"),
            span,
        ));
    }
}

/// The return type of the overload of `name` whose parameter types exactly match `arg_types`, or
/// `Indeterminate` if none matches.
fn resolve_overload_ret(
    ctx: &AnalysisContext,
    name: &str,
    arg_types: &[IntermediateType],
) -> IntermediateType {
    ctx.overloads
        .get(name)
        .and_then(|entries| entries.iter().find(|e| e.params == arg_types))
        .and_then(|e| ctx.function_table.get(&e.link))
        .and_then(|sig| sig.ret.clone())
        .unwrap_or(IntermediateType::Indeterminate)
}

/// Infer generic type-parameter bindings by unifying declared parameter or field types against the
/// concrete argument types. Returns `None` if any parameter cannot be inferred or a conflict arises.
fn infer_type_bindings(
    type_params: &[TypeParam],
    declared: &[IntermediateType],
    args: &[IntermediateType],
) -> Option<HashMap<String, IntermediateType>> {
    let names: HashSet<String> = type_params.iter().map(|tp| tp.name.clone()).collect();
    let mut bindings = HashMap::new();
    for (decl, arg) in declared.iter().zip(args.iter()) {
        unify_type_params(decl, arg, &names, &mut bindings).ok()?;
    }
    if type_params.iter().all(|tp| bindings.contains_key(&tp.name)) {
        Some(bindings)
    } else {
        None
    }
}

pub fn create_scopes_map_ast(
    ast: &[ASTNodeContainer],
    ctx: &mut AnalysisContext,
    repeated: Option<usize>,
) {
    let saved_repeat = ctx.current_repeat;
    ctx.current_repeat = repeated;
    for node_c in ast {
        match &node_c.node {
            ASTNode::FunctionDef {
                name,
                type_params,
                params,
                ret,
                body,
                is_stub,
                ..
            } => {
                // Generic functions are templates: instantiated per concrete type at call sites
                // (monomorphization), not lowered at their definition. A `...` stub has no body to
                // lower: valid ones registered an intrinsic binding at declaration collection, and
                // invalid ones already reported their error there.
                if !type_params.is_empty() || *is_stub {
                    continue;
                }
                // Lower under the overload's link name so each overload is a distinct unit.
                let link = def_link_name(ctx, name, params);
                lower_function_unit(ctx, &link, params, ret, body, node_c.statement_id);
            }
            ASTNode::Spawn { function, args } => {
                for a in args {
                    create_scopes_map_expr(a, ctx, node_c.statement_id);
                }
                lower_spawn(function, args, ctx, node_c.span, node_c.statement_id);
            }
            ASTNode::Return(value) => match value {
                Some(expr) => {
                    create_scopes_map_expr(expr, ctx, node_c.statement_id);
                    let hint = ctx.current_fn_ret.clone();
                    let (temp, _) = fresh_temp_var(expr, ctx, hint.as_ref());
                    ctx.set_scope_id(temp.id(), ctx.current_scope);
                    match flatten_expr_to_var(
                        expr,
                        ctx,
                        temp.clone(),
                        hint.as_ref(),
                        node_c.statement_id,
                    ) {
                        Ok((ret_var, mut instrs)) => {
                            ctx.ir_output.append(&mut instrs);
                            emit_return_param_drops(ctx, Some(ret_var.id()), node_c.span, node_c.statement_id);
                            ctx.ir_output.push(IRInstruction {
                                kind: IRStmt::Return {
                                    value: Some(ret_var),
                                },
                                span: node_c.span,
                                statement_id: node_c.statement_id,
                                scope_id: ctx.current_scope,
                            });
                        }
                        Err(e) => ctx.errors.push_error(e),
                    }
                }
                None => {
                    emit_return_param_drops(ctx, None, node_c.span, node_c.statement_id);
                    ctx.ir_output.push(IRInstruction {
                        kind: IRStmt::Return { value: None },
                        span: node_c.span,
                        statement_id: node_c.statement_id,
                        scope_id: ctx.current_scope,
                    });
                }
            },
            ASTNode::ExprStmt(expr) => {
                create_scopes_map_expr(expr, ctx, node_c.statement_id);

                let builtin = match &expr.kind {
                    ExprKind::Call { callee, args } => match &callee.kind {
                        ExprKind::Variable(name) => builtin_for_call(name.name(), args, ctx),
                        _ => None,
                    },
                    _ => None,
                };

                match (&expr.kind, builtin) {
                    (ExprKind::Call { args, .. }, Some(builtin)) => {
                        lower_builtin_call(builtin, args, expr, ctx, node_c.statement_id);
                    }
                    // A bare `match:` statement: its value is discarded, so lower it in statement
                    // position (arms run for effect). Routed directly rather than through the
                    // generic flatten below, which is value position and would try to write a block
                    // arm's trailing expression into the throwaway.
                    (ExprKind::Match { scrutinee, arms }, _) => {
                        let (temp, _) = fresh_temp_var(expr, ctx, None);
                        ctx.set_scope_id(temp.id(), ctx.current_scope);
                        match lower_match(scrutinee, arms, ctx, temp, node_c.statement_id, false) {
                            Ok((_, mut instrs)) => ctx.ir_output.append(&mut instrs),
                            Err(e) => ctx.errors.push_error(e),
                        }
                    }
                    // Any other expression statement is lowered and its result discarded into a
                    // throwaway temporary, never silently dropped: a bare `nonexistent` must
                    // report an undefined name like any other use of it. A call to a
                    // function that returns nothing leaves the temporary's type unresolved, so it
                    // is pinned to Int afterwards: the destination register receives whatever the
                    // call convention left there, nothing reads it, and an Int emits no release.
                    _ => {
                        let (temp, _) = fresh_temp_var(expr, ctx, None);
                        ctx.set_scope_id(temp.id(), ctx.current_scope);
                        let temp_id = temp.id();
                        match flatten_expr_to_var(expr, ctx, temp, None, node_c.statement_id) {
                            Ok((_, mut instrs)) => {
                                ctx.ir_output.append(&mut instrs);
                                if matches!(
                                    ctx.get_type(temp_id),
                                    IntermediateType::Indeterminate
                                ) {
                                    ctx.set_type(temp_id, IntermediateType::Int, node_c.span);
                                }
                            }
                            Err(e) => ctx.errors.push_error(e),
                        }
                    }
                }
            }
            ASTNode::FieldAssign {
                object,
                field,
                value,
            } => {
                create_scopes_map_expr(object, ctx, node_c.statement_id);
                create_scopes_map_expr(value, ctx, node_c.statement_id);

                let (obj_temp, _) = fresh_temp_var(object, ctx, None);
                ctx.set_scope_id(obj_temp.id(), ctx.current_scope);
                let (obj_var, mut instrs) = match flatten_expr_to_var(
                    object,
                    ctx,
                    obj_temp.clone(),
                    None,
                    node_c.statement_id,
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        ctx.errors.push_error(e);
                        continue;
                    }
                };

                let struct_name = match ctx.get_type(obj_var.id()) {
                    IntermediateType::Custom { name } => name,
                    other => {
                        ctx.errors.push_error(CompileError::unexpected_error(
                            format!("type {other} has no fields"),
                            object.span,
                        ));
                        continue;
                    }
                };
                let (offset, field_type) = match ctx
                    .struct_layout(&struct_name)
                    .and_then(|l| l.field(field).map(|f| (f.offset, f.typ.clone())))
                {
                    Some(found) => found,
                    None => {
                        ctx.errors.push_error(CompileError::unexpected_error(
                            format!("type '{struct_name}' has no field '{field}'"),
                            node_c.span,
                        ));
                        continue;
                    }
                };

                let (val_temp, _) = fresh_temp_var(value, ctx, Some(&field_type));
                ctx.set_scope_id(val_temp.id(), ctx.current_scope);
                let (val_var, val_instrs) = match flatten_expr_to_var(
                    value,
                    ctx,
                    val_temp.clone(),
                    Some(&field_type),
                    node_c.statement_id,
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        ctx.errors.push_error(e);
                        continue;
                    }
                };
                instrs.extend(val_instrs);

                let obj_is_temp = obj_var.is_temp();
                let val_is_temp = val_var.is_temp();
                let obj_for_drop = obj_var.clone();
                let val_for_drop = val_var.clone();
                instrs.push(IRInstruction {
                    kind: IRStmt::FieldSet {
                        base: obj_var,
                        offset,
                        value: val_var,
                    },
                    span: node_c.span,
                    statement_id: node_c.statement_id,
                    scope_id: ctx.current_scope,
                });
                if obj_is_temp {
                    instrs.push(IRInstruction::drop(
                        obj_for_drop,
                        node_c.span,
                        node_c.statement_id,
                        ctx.current_scope,
                    ));
                }
                if val_is_temp {
                    instrs.push(IRInstruction::drop(
                        val_for_drop,
                        node_c.span,
                        node_c.statement_id,
                        ctx.current_scope,
                    ));
                }
                ctx.ir_output.extend(instrs);
            }
            ASTNode::VarDecl(varname, annotation, expr) => {
                                if let Some(decl_expr) = expr {
                                    create_scopes_map_expr(decl_expr, ctx, node_c.statement_id);
                                }
                                // The declared type is the annotation when written, otherwise inferred
                                // from the initializer. Resolving it up front (rather than
                                // back-patching during lowering) lets it guide construction, such as
                                // the element type of an empty `list()`.
                                let typ = match annotation {
                                    // Collapse a generic annotation (`Box[Int]`, `Result[Int, E]`)
                                    // to its monomorphized type so it matches the initializer and
                                    // drives construction.
                                    Some(ann) => resolve_declared_type(ctx, ann, node_c.span),
                                    None => expr
                                        .as_ref()
                                        .map(|assign_expr| infer_expr_type(assign_expr, ctx))
                                        .unwrap_or(IntermediateType::Indeterminate),
                                };
                                let vinfo = VariableInfo {
                                    name: varname.name().to_string(),
                                    id: ctx.var_counter,
                                    declared_span: node_c.span,
                                    declared_at: node_c.statement_id,
                                    is_init_scope: true,
                                    last_used: None,
                                    moved: false,
                                    last_mutated: expr.is_some().then_some(node_c.statement_id),
                                    scope_id: ctx.current_scope,
                                    shadowed: ctx
                                        .scopes
                                        .var_access_from_scope(varname.name(), ctx.current_scope)
                                        .is_some(),
                                };
                                ctx.set_type(vinfo.id, typ.clone(), node_c.span);
                                ctx.set_scope_id(vinfo.id, ctx.current_scope);
                                ctx.var_counter += 1;
                                if let Some(assign_expr) = expr {
                                    let ir = emit_assign_var(
                                        vinfo.metadata(typ, varname.span()),
                                        &assign_expr.normalized(),
                                        ctx,
                                        assign_expr.span,
                                        node_c.statement_id,
                                    );
                                    ctx.ir_output.extend_from_slice(&ir);
                                }
                                ctx.scopes.scopes[ctx.current_scope]
                                    .vars
                                    .insert(varname.name().to_string(), vinfo);
                            }
            ASTNode::Assignment(varname, assign_expr) => {
                                create_scopes_map_expr(assign_expr, ctx, node_c.statement_id);
                                let scope_opt = ctx
                                    .scopes
                                    .var_access_from_scope(varname.name(), ctx.current_scope);
                                if let Some(scope_idx) = scope_opt {
                                    let scopes = &mut ctx.scopes;
                                    if let Some(mut vinfo) = scopes.scopes[scope_idx]
                                        .vars
                                        .get_mut(varname.name())
                                        .cloned()
                                    {
                                        let typ = infer_expr_type(assign_expr, ctx);
                                        ctx.set_type(vinfo.id, typ.clone(), node_c.span);
                                        ctx.set_last_accessed(vinfo.id, node_c.statement_id);

                                        if let Some(repeat_stmt) = repeated {
                                            if ctx.current_scope != vinfo.scope_id
                                                && ctx.get_repeat_entered_at(vinfo.id).is_none()
                                                && ctx.get_repeat_write_at(vinfo.id).is_none()
                                            {
                                                ctx.set_repeat_entered_at(vinfo.id, repeat_stmt);
                                                ctx.set_repeat_write_at(vinfo.id, repeat_stmt);
                                            }
                                        }

                                        let target_type = ctx.get_type(vinfo.id);
                                        if crate::layout::is_reference(&target_type) {
                                            // Reassigning a reference variable (struct, enum,
                                            // string, or collection) must release its old value.
                                            // Evaluate the new value into a temp first (so the
                                            // right side can still read the old value: lowering
                                            // `s = s + t` straight into `s`'s register would let
                                            // the concat's allocation clobber its own operand),
                                            // then release the old, then move the temp in.
                                            let (temp, _) =
                                                fresh_temp_var(assign_expr, ctx, Some(&target_type));
                                            ctx.set_scope_id(temp.id(), ctx.current_scope);
                                            match flatten_expr_to_var(
                                                &assign_expr.normalized(),
                                                ctx,
                                                temp.clone(),
                                                Some(&target_type),
                                                node_c.statement_id,
                                            ) {
                                                Ok((value_var, mut instrs)) => {
                                                    let p_var = IRVar::Var {
                                                        metadata: vinfo.metadata(
                                                            target_type.clone(),
                                                            varname.span(),
                                                        ),
                                                    };
                                                    // Release the variable's previous value.
                                                    instrs.push(IRInstruction::drop(
                                                        p_var.clone(),
                                                        node_c.span,
                                                        node_c.statement_id,
                                                        ctx.current_scope,
                                                    ));
                                                    // Variable now holds the new value.
                                                    instrs.push(IRInstruction {
                                                        kind: IRStmt::Assign {
                                                            target: p_var,
                                                            value: IRExpr::Var(value_var.clone()),
                                                        },
                                                        span: node_c.span,
                                                        statement_id: node_c.statement_id,
                                                        scope_id: ctx.current_scope,
                                                    });
                                                    if value_var.is_temp() {
                                                        instrs.push(IRInstruction::drop(
                                                            value_var,
                                                            node_c.span,
                                                            node_c.statement_id,
                                                            ctx.current_scope,
                                                        ));
                                                    }
                                                    ctx.ir_output.extend(instrs);
                                                }
                                                Err(e) => ctx.errors.push_error(e),
                                            }
                                        } else {
                                            let ir = emit_assign_var(
                                                vinfo.metadata(typ, varname.span()),
                                                &assign_expr.normalized(),
                                                ctx,
                                                assign_expr.span,
                                                node_c.statement_id,
                                            );

                                            ctx.ir_output.extend_from_slice(&ir);
                                        }
                                    } else {
                                        ctx.errors
                                            .push_error(CompileError::assign_undefined_variable(
                                                varname.name().to_string(),
                                                varname.span(),
                                            ));
                                    }
                                } else {
                                    ctx.errors
                                        .push_error(CompileError::assign_undefined_variable(
                                            varname.name().to_string(),
                                            varname.span(),
                                        ));
                                }
                            }
            ASTNode::IfStmt {
                                if_block,
                                elif_blocks,
                                else_block,
                            } => {
                                let mut branches = Vec::new();
                                let exit_label = ctx.label_allocator.fresh_label(LabelKind::End);
                                let mut branch_id = 0;

                                // Collect if and elif branches
                                branches.push(lower_conditional_branch(
                                    &if_block.condition,
                                    &if_block.body,
                                    ctx,
                                    LabelKind::If,
                                    branch_id,
                                    node_c.statement_id,
                                    repeated,
                                ));
                                branch_id += 1;
                                for elif in elif_blocks {
                                    branches.push(lower_conditional_branch(
                                        &elif.condition,
                                        &elif.body,
                                        ctx,
                                        LabelKind::Elif,
                                        branch_id,
                                        node_c.statement_id,
                                        repeated,
                                    ));
                                    branch_id += 1;
                                }

                                // Emit condition checks
                                for b in &branches {
                                    ctx.ir_output.extend_from_slice(&b.cond_instrs);
                                    ctx.ir_output.push(b.jump_if_true.clone());
                                }

                                // If no condition matched, jump to else or end
                                let else_label = ctx.label_allocator.fresh_label(LabelKind::Else);
                                if else_block.is_none() {
                                    ctx.ir_output.push(IRInstruction::jump(
                                        exit_label.clone(),
                                        if_block.condition.span,
                                        node_c.statement_id,
                                        ctx.current_scope,
                                    ));
                                } else {
                                    // Ensure we jump into the else block
                                    ctx.ir_output.push(IRInstruction::jump(
                                        else_label.clone(),
                                        if_block.condition.span,
                                        node_c.statement_id,
                                        ctx.current_scope,
                                    ));
                                }

                                // Emit branch bodies
                                for b in branches {
                                    ctx.ir_output.push(IRInstruction::label(
                                        b.block_label.clone(),
                                        if_block.condition.span,
                                        node_c.statement_id,
                                        ctx.current_scope,
                                    ));
                                    ctx.ir_output.extend_from_slice(&b.block_instrs);
                                    ctx.ir_output.push(IRInstruction::jump(
                                        exit_label.clone(),
                                        if_block.condition.span,
                                        node_c.statement_id,
                                        ctx.current_scope,
                                    ));
                                }

                                // Emit else block if any
                                if let Some(else_grp) = else_block {
                                    let else_scope = create_new_scope(ctx, repeated.is_some());
                                    ctx.current_scope = else_scope;

                                    ctx.ir_output.push(IRInstruction::label(
                                        else_label.clone(),
                                        else_grp.condition.span,
                                        node_c.statement_id,
                                        ctx.current_scope,
                                    ));

                                    create_scopes_map_ast(&else_grp.body, ctx, repeated);
                                    // TODO handle error
                                    ctx.current_scope = match ctx.scopes.scopes[else_scope].parent_index {
                                        Some(v) => v,
                                        None => {
                                            ctx.errors.push_error(CompileError::internal_compiler_error(
                                                "Attempted to access invalid scope",
                                            ));
                                            continue;
                                        }
                                    };
                                }

                                // Finally, the end label
                                ctx.ir_output.push(IRInstruction::label(
                                    exit_label,
                                    if_block.condition.span,
                                    node_c.statement_id,
                                    ctx.current_scope,
                                ));
                            }
            ASTNode::ForStmt { var, iterable, body } => {
                // Desugar `for x in e:` and lower it. Every iterable goes through one path: acquire an
                // iterator, then loop on `has_next`/`next`. A user iterable provides `iter()`; arrays
                // and lists get a prelude collection iterator (`ArrayIter`/`ListIter`), constructed
                // here since the built-in collections are not method receivers.
                let span = node_c.span;
                let sid = node_c.statement_id;
                // A `$`-prefixed name cannot collide with a user identifier.
                let seq_name = format!("$seq_{sid}");

                // Lower the desugared nodes in their own scope so the temporaries are dropped exactly
                // once (by this scope's end), not also by the enclosing scope. Everything is lowered
                // in a single pass so the scope closes once.
                let for_scope = create_new_scope(ctx, repeated.is_some());
                let parent_scope = ctx.current_scope;
                ctx.current_scope = for_scope;

                // Resolve the iterable's type before lowering to choose how to acquire the iterator,
                // then bind it once so it is evaluated a single time.
                let seq_type = resolve_expr_type(iterable, ctx);

                let iter_expr = match seq_type {
                    IntermediateType::Array { .. } | IntermediateType::List { .. } => {
                        let iter_type = match seq_type {
                            IntermediateType::Array { .. } => "ArrayIter",
                            _ => "ListIter",
                        };
                        Expr::call(
                            Expr::variable(iter_type.to_string(), span, sid),
                            vec![
                                Expr::variable(seq_name.clone(), span, sid),
                                Expr::int(0, span, sid),
                            ],
                            span,
                            sid,
                        )
                    }
                    _ => Expr::call(
                        Expr::field_access(
                            Expr::variable(seq_name.clone(), span, sid),
                            "iter".to_string(),
                            span,
                            sid,
                        ),
                        Vec::new(),
                        span,
                        sid,
                    ),
                };

                let mut nodes = vec![ASTNodeContainer {
                    node: ASTNode::VarDecl(
                        VarName::new(seq_name.clone(), span),
                        None,
                        Some(iterable.clone()),
                    ),
                    span,
                    statement_id: sid,
                }];
                nodes.extend(for_loop_nodes(iter_expr, var, body, span, sid));
                create_scopes_map_ast(&nodes, ctx, repeated);

                ctx.current_scope = parent_scope;
            }
            ASTNode::WhileStmt { condition, body } => {
                                let cond_span = condition.span;
                                let start_label = ctx.label_allocator.fresh_label(LabelKind::Loop);
                                let end_label = ctx.label_allocator.fresh_label(LabelKind::End);

                                // Emit start label
                                ctx.ir_output.push(IRInstruction::label(
                                    start_label.clone(),
                                    cond_span,
                                    node_c.statement_id,
                                    ctx.current_scope,
                                ));

                                // Evaluate condition
                                let (cond_temp, _) =
                                    fresh_temp_var(condition, ctx, Some(&IntermediateType::Boolean));
                                let (cond_var, cond_instrs) = match flatten_expr_to_var(
                                    condition,
                                    ctx,
                                    cond_temp.clone(),
                                    None,
                                    node_c.statement_id,
                                ) {
                                    Ok(res) => res,
                                    Err(err) => {
                                        ctx.errors.push_error(err);
                                        continue;
                                    }
                                };
                                let cond_var_id = cond_var.id();

                                require_boolean(ctx, &cond_var.typ().clone(), cond_span);

                                // Add condition + jump-if-false to end
                                ctx.ir_output.extend(cond_instrs);
                                ctx.ir_output.push(IRInstruction::jump_if_not(
                                    end_label.clone(),
                                    cond_var,
                                    cond_span,
                                    node_c.statement_id,
                                    ctx.current_scope,
                                ));

                                // Enter loop body
                                let loop_scope = create_new_scope(ctx, true);
                                let saved_scope = ctx.current_scope;
                                ctx.current_scope = loop_scope;
                                ctx.set_scope_id(cond_var_id, loop_scope);
                                ctx.set_scope_id(cond_temp.id(), loop_scope);

                                // Push labels
                                ctx.loop_break_labels.push(end_label.clone());
                                ctx.loop_continue_labels.push(start_label.clone());
                                ctx.loop_body_scopes.push(loop_scope);

                                // Lower loop body
                                create_scopes_map_ast(body, ctx, Some(repeated.unwrap_or(node_c.statement_id)));

                                // Pop labels
                                ctx.loop_break_labels.pop();
                                ctx.loop_continue_labels.pop();
                                ctx.loop_body_scopes.pop();
                                ctx.current_scope = saved_scope;

                                // Unconditional jump back to start
                                ctx.ir_output.push(IRInstruction::jump(
                                    start_label,
                                    cond_span,
                                    node_c.statement_id,
                                    ctx.current_scope,
                                ));

                                // Emit loop end label
                                ctx.ir_output.push(IRInstruction::label(
                                    end_label,
                                    cond_span,
                                    node_c.statement_id,
                                    ctx.current_scope,
                                ));
                            }
            ASTNode::Break => {
                                let span = node_c.span;
                                if let Some(label) = ctx.loop_break_labels.last().cloned() {
                                    // Release this iteration's live references before leaving the
                                    // loop, since the jump skips the body's scope-end drops.
                                    let drops = loop_exit_drops(ctx, span, node_c.statement_id);
                                    ctx.ir_output.extend(drops);
                                    ctx.ir_output.push(IRInstruction::jump(
                                        label,
                                        span,
                                        node_c.statement_id,
                                        ctx.current_scope,
                                    ));
                                } else {
                                    ctx.errors
                                        .push_error(CompileError::syntax_error("`break` outside of loop", span));
                                }
                            }
            ASTNode::Continue => {
                                let span = node_c.span;
                                if let Some(label) = ctx.loop_continue_labels.last().cloned() {
                                    // Release this iteration's live references before jumping to the
                                    // next, since the jump skips the body's scope-end drops.
                                    let drops = loop_exit_drops(ctx, span, node_c.statement_id);
                                    ctx.ir_output.extend(drops);
                                    ctx.ir_output.push(IRInstruction::jump(
                                        label,
                                        span,
                                        node_c.statement_id,
                                        ctx.current_scope,
                                    ));
                                } else {
                                    ctx.errors.push_error(CompileError::unexpected_error(
                                        "`continue` outside of loop",
                                        span,
                                    ));
                                }
                            }
            ASTNode::TypeDefinition { name, ty } => {
                        // TODO
                    },
            // Registered up front by collect_struct_decls, so nothing to lower at the
            // declaration site itself. Protocols are checks only, and `extend` methods are hoisted
            // to top-level functions, so neither lowers anything at its own site.
            ASTNode::StructDef { .. } => {}
            ASTNode::EnumDef { .. } => {}
            ASTNode::ProtocolDef { .. } => {}
            ASTNode::ExtendDef { .. } => {}
            ASTNode::Comment(_comment ) => (),
            // Imports were resolved (modules included, unknown names rejected) before analysis;
            // the node itself generates nothing. Retained in the AST as the future per-file
            // scope-set input (plans/MODULES.md).
            ASTNode::Import { .. } => (),
        }
    }

    let drop_scope = ctx.current_scope;
    let current_scope_opt = ctx.scopes.scopes.get(drop_scope);

    // TODO evaluate if shadowing needs extra handling. Properly setting moved should theoratically resolve it
    if let Some(current_scope) = current_scope_opt {
        // A finalizer borrows its dying object, so `self` is never released (see
        // emit_return_param_drops). This is the fall-through counterpart of that return-path skip.
        let skip_self = ctx.current_fn_is_finalizer && ctx.current_fn_scope == Some(drop_scope);
        let mut drop_instructions = Vec::new();
        for varinfo in current_scope.vars.values() {
            if varinfo.moved {
                continue;
            }
            if skip_self && varinfo.name == "self" {
                continue;
            }
            if varinfo.scope_id == current_scope.id {
                let typ = ctx.get_type(varinfo.id);
                let span = if let Some(last_node) = ast.last() {
                    Span {
                        start: last_node.span.end,
                        end: last_node.span.end,
                        line: last_node.span.line,
                        column: last_node.span.column,
                        source: last_node.span.source,
                    }
                } else {
                    Span::default()
                };
                let var = IRVar::Var {
                    metadata: varinfo.metadata(typ, span),
                };
                let drop_instr = IRInstruction::drop_scope_end(var, span, ctx.current_scope);
                drop_instructions.push(drop_instr);
            }
        }

        ctx.ir_output.extend_from_slice(&drop_instructions);
    }
    ctx.current_repeat = saved_repeat;
}

/// Lower `spawn f(args)`: resolve `f` to a concrete function at compile time (there are no
/// first-class functions), create the context with `CtxNew` (function id first, then the task's
/// arguments, retained by codegen since the task owns them), and hand the handle to the prelude
/// scheduler with an ordinary call to `__sched_enqueue`.
fn lower_spawn(
    function: &str,
    args: &[Expr],
    ctx: &mut AnalysisContext,
    span: Span,
    statement_id: usize,
) {
    if args.len() > 6 {
        ctx.errors.push_error(CompileError::unexpected_error(
            format!("spawn of '{function}' has {} arguments, at most 6 are supported", args.len()),
            span,
        ));
        return;
    }

    // Resolve the callee the way a call site would: exact overload on the argument types, the
    // plain name, or a generic template instantiated for these argument types (the task body of
    // a generic server loop is necessarily generic over its handler). Methods are not spawnable
    // yet.
    let arg_types: Vec<IntermediateType> =
        args.iter().map(|a| infer_expr_type(a, ctx)).collect();
    let mut link = ctx
        .overloads
        .get(function)
        .and_then(|es| es.iter().find(|e| e.params == arg_types))
        .map(|e| e.link.clone())
        .unwrap_or_else(|| function.to_string());
    if !ctx.function_table.contains_key(&link) && ctx.generic_templates.contains_key(function) {
        match instantiate_generic_for_args(ctx, function, &arg_types, span) {
            Ok(mangled) => link = mangled,
            Err(e) => {
                ctx.errors.push_error(e);
                return;
            }
        }
    }
    let Some(sig) = ctx.function_table.get(&link).cloned() else {
        ctx.errors.push_error(CompileError::unexpected_error(
            format!("spawn requires a concrete function, and '{function}' matching these argument types was not found"),
            span,
        ));
        return;
    };
    if sig.params.len() != args.len() {
        ctx.errors.push_error(CompileError::unexpected_error(
            format!(
                "'{function}' takes {} argument(s), spawn passes {}",
                sig.params.len(),
                args.len()
            ),
            span,
        ));
        return;
    }

    // The function id as a plain Int operand for CtxNew.
    let id_temp = fresh_temp_of_type(ctx, IntermediateType::Int, span);
    ctx.ir_output.push(IRInstruction {
        kind: IRStmt::Assign {
            target: id_temp.clone(),
            value: IRExpr::Int(sig.id.raw() as i64),
        },
        span,
        statement_id,
        scope_id: ctx.current_scope,
    });

    // The task's arguments, typed by the callee's parameters.
    let mut builtin_args = vec![id_temp.clone()];
    let mut temp_args = Vec::new();
    for (arg, param_ty) in args.iter().zip(sig.params.iter()) {
        let (temp, _) = fresh_temp_var(arg, ctx, Some(param_ty));
        ctx.set_scope_id(temp.id(), ctx.current_scope);
        match flatten_expr_to_var(arg, ctx, temp, Some(param_ty), statement_id) {
            Ok((arg_var, mut instrs)) => {
                ctx.ir_output.append(&mut instrs);
                if arg_var.is_temp() {
                    temp_args.push(arg_var.clone());
                }
                builtin_args.push(arg_var);
            }
            Err(e) => {
                ctx.errors.push_error(e);
                return;
            }
        }
    }

    let ctx_temp = fresh_temp_of_type(ctx, IntermediateType::Int, span);
    ctx.ir_output.push(IRInstruction {
        kind: IRStmt::CallBuiltin {
            builtin: Builtin::CtxNew,
            args: builtin_args,
            dest: Some(ctx_temp.clone()),
        },
        span,
        statement_id,
        scope_id: ctx.current_scope,
    });
    // The construction references are released here. The task keeps its own (the CtxNew codegen
    // retained one per reference argument), balanced by the task's return-path drops.
    for t in temp_args {
        ctx.ir_output
            .push(IRInstruction::drop(t, span, statement_id, ctx.current_scope));
    }

    // Hand the context to the scheduler.
    let done_temp = fresh_temp_of_type(ctx, IntermediateType::Int, span);
    ctx.ir_output.push(IRInstruction {
        kind: IRStmt::Call {
            function_name: "__sched_enqueue".to_string(),
            args: vec![ctx_temp],
            dest: done_temp,
        },
        span,
        statement_id,
        scope_id: ctx.current_scope,
    });
}

pub fn create_scopes_map_expr(expr: &Expr, ctx: &mut AnalysisContext, statement_id: usize) {
    match &expr.kind {
        ExprKind::Bool(_) => {}
        ExprKind::Number(_) => {}
        ExprKind::Float(_) => {}
        ExprKind::Int(_) => {}
        ExprKind::UInt(_) => {}
        ExprKind::String(_) => {}
        ExprKind::Variable(varname) => {
            // This pass only records usage. An undefined read is reported once during lowering
            // (flatten_expr_to_var), so reporting it here too would duplicate the diagnostic.
            if let Some(scope_idx) = ctx
                .scopes
                .var_access_from_scope(varname.name(), ctx.current_scope)
            {
                if let Some(vinfo) = ctx.scopes.scopes[scope_idx].vars.get_mut(varname.name()) {
                    vinfo.last_used = Some(statement_id);
                }
            }
        }
        ExprKind::UnaryOp {
            op: _,
            expr: inner_exp,
        } => {
            create_scopes_map_expr(inner_exp, ctx, statement_id);
        }
        ExprKind::BinaryOp { left, op: _, right } => {
            create_scopes_map_expr(left, ctx, statement_id);
            create_scopes_map_expr(right, ctx, statement_id);
        }
        ExprKind::Call { callee: _, args } => {
            // The callee is a function name resolved via the function table, not a variable, so
            // only the arguments are scope-mapped here.
            for arg in args {
                create_scopes_map_expr(arg, ctx, statement_id);
            }
        }
        ExprKind::FieldAccess { base, field: _ } => {
            create_scopes_map_expr(base, ctx, statement_id);
        }
        ExprKind::ArrayLit(elements) => {
            for el in elements {
                create_scopes_map_expr(el, ctx, statement_id);
            }
        }
        ExprKind::Index { base, index } => {
            create_scopes_map_expr(base, ctx, statement_id);
            create_scopes_map_expr(index, ctx, statement_id);
        }
        ExprKind::Match { scrutinee, arms } => {
            // Record the scrutinee's usage here; arm bodies (which introduce their own bindings) are
            // scope-mapped when the match is lowered.
            create_scopes_map_expr(scrutinee, ctx, statement_id);
            for arm in arms {
                if let MatchArmBody::Expr(e) = &arm.body {
                    create_scopes_map_expr(e, ctx, statement_id);
                }
            }
        }
        ExprKind::Try { inner } => create_scopes_map_expr(inner, ctx, statement_id),
        ExprKind::Invalid => {}
    }
}

struct LoweredBranch {
    cond_instrs: Vec<IRInstruction>,
    jump_if_true: IRInstruction,
    block_label: Label,
    block_instrs: Vec<IRInstruction>,
}

fn lower_conditional_branch(
    cond: &Expr,
    body: &[ASTNodeContainer],
    ctx: &mut AnalysisContext,
    kind: LabelKind,
    _branch_id: usize,
    statement_id: usize,
    repeated: Option<usize>,
) -> LoweredBranch {
    // Evaluate the condition
    let (temp_cond, _) = fresh_temp_var(cond, ctx, Some(&IntermediateType::Boolean));
    let (result_var, cond_instrs) =
        match flatten_expr_to_var(cond, ctx, temp_cond.clone(), None, statement_id) {
            Ok(res) => res,
            Err(e) => {
                ctx.errors.push_error(e);
                return LoweredBranch {
                    cond_instrs: vec![],
                    jump_if_true: IRInstruction::jump(
                        Label("error".into()),
                        cond.span,
                        statement_id,
                        ctx.current_scope,
                    ),
                    block_label: Label("error".into()),
                    block_instrs: vec![],
                };
            }
        };

    require_boolean(ctx, &result_var.typ().clone(), cond.span);

    let block_label = ctx.label_allocator.fresh_label(kind);
    // Jump on the value the condition actually produced. For an expression this is `temp_cond`, but
    // for a bare variable (`if flag`) `flatten_expr_to_var` returns the variable itself and leaves
    // `temp_cond` unassigned, so jumping on `temp_cond` would read an empty register.
    let jump = IRInstruction::jump_if(
        block_label.clone(),
        result_var.clone(),
        cond.span,
        statement_id,
        ctx.current_scope,
    );

    // Lower the body
    let block_scope = create_new_scope(ctx, repeated.is_some());
    let parent_scope = ctx.current_scope; // Save parent scope
    ctx.current_scope = block_scope;

    let mut block_instrs_start = ctx.ir_output.len();
    create_scopes_map_ast(body, ctx, repeated);
    let block_instrs = ctx.ir_output.split_off(block_instrs_start);

    ctx.current_scope = parent_scope;

    LoweredBranch {
        cond_instrs,
        jump_if_true: jump,
        block_label,
        block_instrs,
    }
}

fn create_new_scope(ctx: &mut AnalysisContext, repeated: bool) -> usize {
    let new_idx = ctx.scopes.scopes.len();
    let new_scope = Scope {
        id: new_idx,
        parent_index: Some(ctx.current_scope),
        repeated,
        ..Default::default()
    };
    ctx.scopes.scopes.push(new_scope);
    ctx.scopes.scopes[ctx.current_scope].children.push(new_idx);

    new_idx
}

#[cfg(test)]
mod function_lowering_tests {
    use super::*;
    use crate::parser::TokenStream;
    use crate::parser::lexer::lex;
    use crate::parser::statement::parse_program;
    use crate::preprocessor::preprocess_indentation;

    fn analyze_src(src: &str) -> AnalysisContext {
        let pre = preprocess_indentation(src).expect("preprocess");
        let tokens: Vec<_> = lex(&pre.transformed)
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let mut stream = TokenStream::new(tokens);
        let (ast, parse_errors) = parse_program(&mut stream);
        assert!(parse_errors.is_empty(), "parse errors: {parse_errors:?}");
        analyze_ast(&ast)
    }

    #[test]
    fn missing_protocol_method_fails_conformance() {
        let ctx = analyze_src(
            "protocol Shape:\n    def area(self) -> Int\n\ntype Square(Shape):\n    s: Int\n",
        );
        assert!(
            ctx.errors().is_fatal(),
            "expected a conformance error for the missing method"
        );
    }

    #[test]
    fn generic_bound_not_satisfied_errors() {
        let ctx = analyze_src(
            "protocol Named:\n    def name(self) -> String\n\ntype Cat:\n    id: Int\n\ndef announce[T: Named](x: T) -> String:\n    return x.name()\n\nlet c = Cat(1)\nlet s = announce(c)\n",
        );
        assert!(
            ctx.errors().is_fatal(),
            "expected an unsatisfied-bound error"
        );
    }

    #[test]
    fn extend_unknown_type_errors() {
        let ctx = analyze_src("extend Ghost:\n    def boo(self) -> Int:\n        return 0\n");
        assert!(
            ctx.errors().is_fatal(),
            "expected an error extending an unknown type"
        );
    }

    #[test]
    fn stub_body_without_intrinsic_decorator_errors() {
        let ctx = analyze_src("def ghost() -> Int:\n    ...\n");
        assert!(
            ctx.errors().is_fatal(),
            "expected an error for a stub body with no binding decorator"
        );
    }

    #[test]
    fn intrinsic_with_real_body_errors() {
        let ctx =
            analyze_src("@intrinsic.builtin(\"status\")\ndef s() -> Int:\n    return 0\n");
        assert!(
            ctx.errors().is_fatal(),
            "expected an error for an intrinsic with a real body"
        );
    }

    #[test]
    fn unknown_decorator_errors() {
        let ctx = analyze_src("@wat\ndef f() -> Int:\n    return 0\n");
        assert!(ctx.errors().is_fatal(), "expected an unknown-decorator error");
    }

    #[test]
    fn unknown_intrinsic_symbol_errors() {
        let ctx = analyze_src("@intrinsic.builtin(\"warp_drive\")\ndef w() -> Int:\n    ...\n");
        assert!(ctx.errors().is_fatal(), "expected an unknown-symbol error");
    }

    #[test]
    fn intrinsic_signature_mismatch_errors() {
        // `status` takes no arguments; declaring one must be rejected so the prelude declaration
        // cannot drift from the intrinsic it binds.
        let ctx =
            analyze_src("@intrinsic.builtin(\"status\")\ndef s(x: Int) -> Int:\n    ...\n");
        assert!(ctx.errors().is_fatal(), "expected an arity-mismatch error");
    }

    #[test]
    fn intrinsic_declaration_binds_and_is_callable() {
        let ctx = analyze_src(
            "@intrinsic.builtin(\"byte_at\")\ndef first_byte(s: String, i: Int) -> Int:\n    ...\nlet b = first_byte(\"A\", 0)\n",
        );
        assert!(
            !ctx.errors().is_fatal(),
            "unexpected errors: {:?}",
            ctx.errors()
        );
    }

    #[test]
    fn intrinsic_call_arg_type_mismatch_errors() {
        // An intrinsic call is checked against its declared parameter types, so passing an Int where
        // `buf_push(b: StrBuf, s: String)` declares a String is a compile error rather than a value
        // the VM would read as a heap string (a trap or silent cross-section confusion).
        let ctx = analyze_src("let b = str_buf()\nbuf_push(b, 42)\n");
        assert!(
            ctx.errors().is_fatal(),
            "expected a type-mismatch error for an ill-typed intrinsic argument"
        );
    }

    #[test]
    fn intrinsic_call_with_correct_arg_types_compiles() {
        // The check must not reject a well-typed intrinsic call.
        let ctx = analyze_src("let b = str_buf()\nbuf_push(b, \"hi\")\n");
        assert!(
            !ctx.errors().is_fatal(),
            "unexpected errors: {:?}",
            ctx.errors()
        );
    }

    #[test]
    fn intrinsic_float_param_rejects_int_literal() {
        // The language has no implicit numeric coercion, so a float-parameter intrinsic given an
        // integer literal is a type error, the same as `let x: Float = 42`. This pins the boundary
        // so a future coercion cannot silently let a wrong-width value reach the builtin.
        let ctx = analyze_src("let s = float_to_str(42)\n");
        assert!(
            ctx.errors().is_fatal(),
            "expected a type error for an int literal passed to a float parameter"
        );
    }

    #[test]
    fn generic_protocol_conformance_checked_at_instantiation() {
        // Holder[T] claims Container[T]. The Int instance provides get(self) -> Int, satisfying
        // the substituted signature, so no error.
        let ctx = analyze_src(
            "protocol Container[T]:\n    def get(self) -> T\n\ntype Holder[T](Container[T]):\n    v: T\n\n    def get(self) -> T:\n        return self.v\n\nlet h = Holder(3)\nlet x = h.get()\n",
        );
        assert!(
            !ctx.errors().is_fatal(),
            "unexpected errors: {:?}",
            ctx.errors()
        );
    }

    #[test]
    fn generic_protocol_conformance_mismatch_errors() {
        // Wrong[T] claims Container[T] but get returns Int regardless of T, so the String
        // instantiation fails the substituted signature get(self) -> String.
        let ctx = analyze_src(
            "protocol Container[T]:\n    def get(self) -> T\n\ntype Wrong[T](Container[T]):\n    v: T\n\n    def get(self) -> Int:\n        return 0\n\nlet w = Wrong(\"s\")\n",
        );
        assert!(
            ctx.errors().is_fatal(),
            "expected a substituted-signature conformance error"
        );
    }

    #[test]
    fn conformance_reference_arity_mismatch_errors() {
        // A bare reference to a parameterized protocol must name its arguments.
        let ctx = analyze_src(
            "protocol Container[T]:\n    def get(self) -> T\n\ntype Plain(Container):\n    v: Int\n\n    def get(self) -> Int:\n        return self.v\n",
        );
        assert!(ctx.errors().is_fatal(), "expected an argument-count error");
    }

    #[test]
    fn concrete_conformance_with_type_arguments_is_checked() {
        // A non-generic type conforming at a concrete argument: the substituted signature
        // next(self) -> String must be matched exactly.
        let ctx = analyze_src(
            "protocol Producer[T]:\n    def next(self) -> T\n\ntype Words(Producer[String]):\n    w: String\n\n    def next(self) -> String:\n        return self.w\n",
        );
        assert!(
            !ctx.errors().is_fatal(),
            "unexpected errors: {:?}",
            ctx.errors()
        );
        assert!(ctx.protocols().conforms("Words", "Producer"));
    }

    #[test]
    fn conformance_with_matching_method_is_accepted() {
        let ctx = analyze_src(
            "protocol Shape:\n    def area(self) -> Int\n\ntype Square(Shape):\n    s: Int\n\n    def area(self) -> Int:\n        return self.s * self.s\n",
        );
        assert!(
            !ctx.errors().is_fatal(),
            "unexpected errors: {:?}",
            ctx.errors()
        );
    }

    #[test]
    fn lowers_function_def_and_call() {
        let ctx = analyze_src("def add(a: Int, b: Int) -> Int:\n    return a + b\n\nlet x = add(2, 3)\n");

        assert!(
            !ctx.errors().is_fatal(),
            "unexpected errors: {:?}",
            ctx.errors()
        );

        // The user function `add` is present (alongside prelude functions), two params, returns Int.
        let funcs = ctx.functions();
        let add = funcs
            .iter()
            .find(|f| f.name == "add")
            .expect("add function not lowered");
        assert_eq!(add.params.len(), 2);
        assert_eq!(add.ret, Some(ProcessedType::Int));

        // Its body ends in a Return carrying a value.
        assert!(
            add.body
                .iter()
                .any(|i| matches!(i.kind, TypedIRStmt::Return { value: Some(_) })),
            "function body has no value-returning Return: {:?}",
            add.body
        );

        // main calls add, storing into a destination.
        let main = ctx.main_function();
        let call = main
            .body
            .iter()
            .find_map(|i| match &i.kind {
                TypedIRStmt::Call {
                    function_name,
                    args,
                    dest,
                } => Some((function_name.clone(), args.len(), dest.clone())),
                _ => None,
            })
            .expect("main has no Call");
        assert_eq!(call.0, "add");
        assert_eq!(call.1, 2);
        assert_eq!(call.2.typ(), &ProcessedType::Int);
    }

    #[test]
    fn registers_struct_layout() {
        let ctx = analyze_src("type Point:\n    x: Int\n    y: Int\n");
        assert!(!ctx.errors().is_fatal(), "errors: {:?}", ctx.errors());

        let layout = ctx.struct_layout("Point").expect("Point should be registered");
        assert_eq!(layout.fields.len(), 2);
        assert_eq!(layout.fields[0].name, "x");
        assert_eq!(layout.fields[0].offset, OBJECT_HEADER_SIZE);
        assert_eq!(layout.fields[1].name, "y");
        assert_eq!(layout.fields[1].offset, OBJECT_HEADER_SIZE + 8);
        assert_eq!(layout.size(), OBJECT_HEADER_SIZE + 16);
        // Header carries descriptor id then refcount, so fields begin at 16.
        assert_eq!(OBJECT_HEADER_SIZE, 16);
        assert_eq!(layout.fields[0].offset, 16);
    }

    #[test]
    fn undefined_variable_reported_once() {
        let ctx = analyze_src("let y = x + 1\n");
        assert_eq!(
            ctx.errors().error_count(),
            1,
            "expected a single diagnostic, got: {:?}",
            ctx.errors()
        );
    }

    #[test]
    fn call_to_unknown_function_errors() {
        let ctx = analyze_src("let x = nope(1)\n");
        assert!(ctx.errors().is_fatal(), "expected an error for unknown call");
    }

    #[test]
    fn call_arity_mismatch_errors() {
        let ctx = analyze_src("def one(a: Int) -> Int:\n    return a\n\nlet x = one(1, 2)\n");
        assert!(ctx.errors().is_fatal(), "expected an arity error");
    }

    #[test]
    fn lowers_print_to_write_builtins() {
        // `print` desugars to the raw output primitives over `str`, so the lowered body writes with
        // `write_str`/`write_byte` rather than a `print` builtin.
        let ctx = analyze_src("let x = 5\nprint(x)\n");
        assert!(!ctx.errors().is_fatal(), "errors: {:?}", ctx.errors());
        let main = ctx.main_function();
        assert!(
            main.body.iter().any(|i| matches!(
                i.kind,
                TypedIRStmt::CallBuiltin {
                    builtin: Builtin::WriteStr,
                    ..
                }
            )),
            "no write_str lowered for print: {:?}",
            main.body
        );
        assert!(
            !main.body.iter().any(|i| matches!(
                i.kind,
                TypedIRStmt::CallBuiltin {
                    builtin: Builtin::Print,
                    ..
                }
            )),
            "print should be desugared away"
        );
    }
}
