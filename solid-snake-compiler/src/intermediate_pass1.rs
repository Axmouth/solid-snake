use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    usize,
};

use solid_snake_vm::executor::interpreted::implimentation::Descriptor;

use crate::{
    ast::{
        ASTNode, ASTNodeContainer, BinaryOp, Expr, ExprKind, IntermediateType, Param, ProcessedType,
        Span, StructField, TypeParam, UnaryOp, VarName,
    },
    error_reporting::{CompileError, CompileErrorList},
};

/// Object header size in bytes: the descriptor id at offset 0 and the reference count at offset
/// 8 (one u64 each). Fields start after it. The refcount offset must match the VM's
/// `REFCOUNT_OFFSET`.
pub const OBJECT_HEADER_SIZE: usize = 16;
/// Byte offset of the reference count within the object header.
pub const REFCOUNT_OFFSET: usize = 8;

/// Resolved layout of a nominal struct, keyed by name in the analysis context.
#[derive(Debug, Clone)]
pub struct StructLayout {
    /// Descriptor id, the type's runtime identity.
    pub id: usize,
    /// Fields in declaration order, with byte offsets into the heap object.
    pub fields: Vec<StructFieldLayout>,
}

impl StructLayout {
    pub fn field(&self, name: &str) -> Option<&StructFieldLayout> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// Total heap size of an instance: the header plus one slot per field.
    pub fn size(&self) -> usize {
        OBJECT_HEADER_SIZE + self.fields.len() * std::mem::size_of::<u64>()
    }
}

#[derive(Debug, Clone)]
pub struct StructFieldLayout {
    pub name: String,
    pub typ: IntermediateType,
    pub offset: usize,
}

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
            kind: IRStmt::Drop { target: var },
            span,
            statement_id,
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
}

impl Builtin {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "print" => Some(Builtin::Print),
            "read_line" => Some(Builtin::ReadLine),
            "read_int" => Some(Builtin::ReadInt),
            "len" => Some(Builtin::Len),
            "push" => Some(Builtin::Push),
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
            Builtin::Push => None,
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
            IrStmt::Drop { target } => write!(f, "(x) {}", target),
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
            IRStmt::Drop { target } => Ok(TypedIRStmt::Drop {
                target: target.try_to_typed_ir_var(ctx)?,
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
            IRStmt::Label(label) => Ok(TypedIRStmt::Label(label.clone())),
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

        let expression = match TypedConstVal::from_ir_expr(self, ctx, statement_id, scope_id)? {
            Some(const_val) => {
                ctx.var_const_map()
                    .set(ir_var.id(), Some(const_val.clone()));
                const_val.to_ir_expr()
            }
            _ => self.clone(),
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

    pub fn set(&mut self, id: usize, val: Option<TypedConstVal>) {
        self.map.insert(id, val);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VarTypeMap {
    map: BTreeMap<usize, VarTypeMapData>,
}

impl VarTypeMap {
    pub fn new() -> Self {
        Self {
            map: BTreeMap::new(),
        }
    }

    pub fn get_type(&self, id: usize) -> IntermediateType {
        self.map
            .get(&id)
            .cloned()
            .map(|v| v.typ)
            .unwrap_or(IntermediateType::Indeterminate)
    }

    pub fn get_repeat_entered_at(&self, id: usize) -> Option<usize> {
        self.map.get(&id).cloned().and_then(|v| v.repeat_entered_at)
    }

    pub fn get_repeat_write_at(&self, id: usize) -> Option<usize> {
        self.map.get(&id).cloned().and_then(|v| v.repeat_write_at)
    }

    pub fn set_type(
        &mut self,
        id: usize,
        typ: IntermediateType,
        span: Span,
        ctx: &mut AnalysisContext,
    ) {
        let initial_typ = self.map.get_mut(&id);
        if let Some(var) = initial_typ {
            match var.typ.try_apply_type_hint(&typ, span) {
                Ok(new_typ) => {
                    var.typ = new_typ;
                }
                Err(error) => {
                    ctx.errors.push_error(error);
                }
            }
        } else {
            let data = VarTypeMapData {
                typ,
                last_accessed: None,
                repeat_write_at: None,
                repeat_entered_at: None,
                scope_id: 0,
            };
            self.map.insert(id, data);
        }
    }

    pub fn set_last_accessed(&mut self, id: usize, accessed: usize) {
        let initial_typ = self.map.get_mut(&id);
        if let Some(var) = initial_typ {
            var.last_accessed = Some(accessed);
        } else {
            let data = VarTypeMapData {
                typ: IntermediateType::Indeterminate,
                last_accessed: Some(accessed),
                repeat_write_at: None,
                repeat_entered_at: None,
                scope_id: 0,
            };
            self.map.insert(id, data);
        }
    }

    pub fn set_last_repeat_entered_at(&mut self, id: usize, entered: usize) {
        let initial_typ = self.map.get_mut(&id);
        if let Some(var) = initial_typ {
            var.repeat_entered_at = Some(entered);
        } else {
            let data = VarTypeMapData {
                typ: IntermediateType::Indeterminate,
                last_accessed: Some(entered),
                repeat_write_at: None,
                repeat_entered_at: Some(entered),
                scope_id: 0,
            };
            self.map.insert(id, data);
        }
    }

    pub fn set_last_repeat_write_at(&mut self, id: usize, written: usize) {
        let initial_typ = self.map.get_mut(&id);
        if let Some(var) = initial_typ {
            var.repeat_write_at = Some(written);
        } else {
            let data = VarTypeMapData {
                typ: IntermediateType::Indeterminate,
                last_accessed: Some(written),
                repeat_write_at: Some(written),
                repeat_entered_at: None,
                scope_id: 0,
            };
            self.map.insert(id, data);
        }
    }
}

#[derive(Debug, Clone, PartialEq, PartialOrd)]
pub struct VarTypeMapData {
    pub typ: IntermediateType,
    pub scope_id: usize,
    pub last_accessed: Option<usize>,
    pub repeat_entered_at: Option<usize>,
    pub repeat_write_at: Option<usize>,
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

#[derive(Debug, Clone)]
pub struct AnalysisContext {
    scopes: ScopeTree,
    current_scope: usize,
    stmt_counter: usize,
    var_counter: usize,
    var_type_map: VarTypeMap,
    var_const_map: VarConstValMap,
    errors: CompileErrorList,
    ir_output: Vec<IRInstruction>,
    typed_ir_output: Vec<TypedIRInstruction>,
    label_allocator: LabelAllocator,
    loop_break_labels: Vec<Label>,
    loop_continue_labels: Vec<Label>,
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
    /// Nominal struct layouts, keyed by name, populated before lowering so construction and field
    /// access can resolve forward references.
    struct_table: HashMap<String, StructLayout>,
    /// Protocol method requirements, keyed by protocol name.
    protocol_table: HashMap<String, Vec<ProtocolMethod>>,
    /// Which protocols each type conforms to, by type name. Populated and checked during analysis.
    conformances: HashMap<String, HashSet<String>>,
    /// Overload resolution: each function name maps to its concrete overloads, used to pick the
    /// link name to call from the argument types. A non-overloaded name has a single entry whose
    /// link name is the name itself.
    overloads: HashMap<String, Vec<OverloadEntry>>,
    /// Generic function templates, keyed by name. Instantiated per concrete type at call sites.
    generic_templates: HashMap<String, GenericTemplate>,
    /// Generic type templates, keyed by name. Instantiated per concrete type argument on use.
    generic_type_templates: HashMap<String, GenericTypeTemplate>,
    /// Mangled names of generic instances already registered, so each is monomorphized once.
    instantiated: HashSet<String>,
    /// Instances awaiting body lowering, drained after the main pass (and refilled if an instance
    /// body calls further generics).
    pending_instances: Vec<PendingInstance>,
    /// Array descriptors assigned so far, deduplicated by element type. Each carries the descriptor
    /// id it was allocated from the monotonic counter, so ids stay stable even when generic type
    /// instances are registered mid-lowering.
    arrays: Vec<ArrayDescriptor>,
    /// The one list descriptor's id, allocated on first use.
    list_descriptor: Option<usize>,
    /// The next descriptor id to hand out for a dynamically discovered descriptor (arrays, the list,
    /// generic type instances). Seeded past the up-front struct descriptors once those are collected.
    next_descriptor_id: usize,
}

/// A registered array descriptor: its element type, the descriptor id it holds, and whether elements
/// are references (so the runtime traces them on free).
#[derive(Debug, Clone)]
struct ArrayDescriptor {
    inner: IntermediateType,
    id: usize,
    elem_ref: bool,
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
    conformances: Vec<String>,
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

/// One method a protocol requires: its name, the explicit parameter types (not counting `self`),
/// and its return type. A conforming type must provide a matching method.
#[derive(Debug, Clone)]
pub struct ProtocolMethod {
    pub name: String,
    pub params: Vec<IntermediateType>,
    pub ret: Option<IntermediateType>,
    pub span: Span,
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
            var_type_map: VarTypeMap::new(),
            var_const_map: VarConstValMap::new(),
            errors: CompileErrorList::new(),
            ir_output: Vec::new(),
            typed_ir_output: Vec::new(),
            label_allocator: LabelAllocator::new(),
            loop_break_labels: Vec::new(),
            loop_continue_labels: Vec::new(),
            var_reads: HashSet::new(),
            var_assigns: HashMap::new(),
            function_table: HashMap::new(),
            functions_lenient: Vec::new(),
            functions: Vec::new(),
            current_fn_ret: None,
            current_fn_scope: None,
            current_fn_is_finalizer: false,
            protocol_table: HashMap::new(),
            conformances: HashMap::new(),
            overloads: HashMap::new(),
            generic_templates: HashMap::new(),
            generic_type_templates: HashMap::new(),
            instantiated: HashSet::new(),
            pending_instances: Vec::new(),
            arrays: Vec::new(),
            list_descriptor: None,
            next_descriptor_id: 0,
            struct_table: HashMap::new(),
        }
    }

    /// Layout of a nominal struct by name, if declared.
    pub fn struct_layout(&self, name: &str) -> Option<&StructLayout> {
        self.struct_table.get(name)
    }

    /// Allocate the next descriptor id from the monotonic counter. Used for every descriptor not
    /// assigned up front (arrays, the list, generic type instances), so ids never collide or shift
    /// as new ones are discovered during lowering.
    fn alloc_descriptor_id(&mut self) -> usize {
        let id = self.next_descriptor_id;
        self.next_descriptor_id += 1;
        id
    }

    /// The universal descriptor id for growable lists, allocated on first use. One descriptor serves
    /// every element type: a list's only reference field is its backing array, whose own descriptor
    /// traces the elements.
    fn list_descriptor_id(&mut self) -> usize {
        if let Some(id) = self.list_descriptor {
            return id;
        }
        let id = self.alloc_descriptor_id();
        self.list_descriptor = Some(id);
        id
    }

    /// Descriptor id for an array with the given element type, creating one on first use. Whether
    /// elements are references determines whether the runtime traces them on free.
    fn get_or_create_array_descriptor(&mut self, inner: &IntermediateType) -> usize {
        if let Some(existing) = self.arrays.iter().find(|a| &a.inner == inner) {
            return existing.id;
        }
        let id = self.alloc_descriptor_id();
        let elem_ref = matches!(
            inner,
            IntermediateType::Custom { .. }
                | IntermediateType::String
                | IntermediateType::Array { .. }
                | IntermediateType::List { .. }
        );
        self.arrays.push(ArrayDescriptor {
            inner: inner.clone(),
            id,
            elem_ref,
        });
        id
    }

    /// The runtime descriptor table, indexed by descriptor id, for the VM to manage objects
    /// (recursive release on free, later finalizers and tracing).
    pub fn descriptors(&self) -> Vec<Descriptor> {
        // Descriptors are placed by id into a dense table. Structs occupy the up-front ids; the list
        // and arrays (and generic type instances, which live in the struct table) take ids from the
        // monotonic counter, so the table is sized to the highest id handed out.
        let total = self.next_descriptor_id.max(self.struct_table.len());
        let mut descriptors = vec![
            Descriptor {
                size: 0,
                ref_field_offsets: Vec::new(),
                finalizer: None,
                array_elem_ref: None,
            };
            total
        ];
        for (name, layout) in self.struct_table.iter() {
            // A type conforming to the well-known Delete protocol has its `delete` method run as the
            // finalizer when the object is reclaimed.
            let finalizer = if self
                .conformances
                .get(name)
                .is_some_and(|s| s.contains(DELETE_PROTOCOL))
            {
                self.function_table
                    .get(&method_fn_name(name, "delete"))
                    .map(|sig| sig.id.raw() as u64)
            } else {
                None
            };

            descriptors[layout.id] = Descriptor {
                size: layout.size() as u32,
                ref_field_offsets: layout
                    .fields
                    .iter()
                    .filter(|f| {
                        matches!(f.typ, IntermediateType::Custom { .. }
                | IntermediateType::String
                | IntermediateType::Array { .. }
                | IntermediateType::List { .. })
                    })
                    .map(|f| f.offset as u32)
                    .collect(),
                finalizer,
                array_elem_ref: None,
            };
        }
        // The one list descriptor, placed at its allocated id if any list was built. A list's only
        // reference field is its backing array (at LIST_BACKING_OFFSET), traced on free.
        if let Some(list_id) = self.list_descriptor {
            descriptors[list_id] = Descriptor {
                size: solid_snake_vm::executor::interpreted::opcode_impl::memory::LIST_SIZE as u32,
                ref_field_offsets: vec![
                    solid_snake_vm::executor::interpreted::opcode_impl::memory::LIST_BACKING_OFFSET
                        as u32,
                ],
                finalizer: None,
                array_elem_ref: None,
            };
        }

        // Array descriptors, each at its allocated id. Each records whether its elements are
        // references so the runtime traces them on free.
        for array in &self.arrays {
            descriptors[array.id] = Descriptor {
                size: OBJECT_HEADER_SIZE as u32 + std::mem::size_of::<u64>() as u32,
                ref_field_offsets: Vec::new(),
                finalizer: None,
                array_elem_ref: Some(array.elem_ref),
            };
        }
        descriptors
    }

    /// The strict function units (user `fn`s), in `FuncId` order after `MAIN_FUNC_ID`.
    pub fn functions(&self) -> &[TypedIrFunction] {
        &self.functions
    }

    pub fn ir(&self) -> &[IRInstruction] {
        &self.ir_output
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
        IrFunction {
            id: MAIN_FUNC_ID,
            name: "main".to_string(),
            params: Vec::new(),
            ret: None,
            body: self.typed_ir_output.clone(),
            var_count: self.var_counter,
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
        self.var_type_map
            .map
            .get(&id)
            .cloned()
            .map(|v| v.typ)
            .unwrap_or(IntermediateType::Indeterminate)
    }

    pub fn set_type(&mut self, id: usize, typ: IntermediateType, span: Span) {
        let initial_typ = self.var_type_map.map.get_mut(&id);
        if let Some(var) = initial_typ {
            match var.typ.try_apply_type_hint(&typ, span) {
                Ok(new_typ) => {
                    var.typ = new_typ;
                }
                Err(error) => {
                    self.errors.push_error(error);
                }
            }
        } else {
            let data = VarTypeMapData {
                typ,
                last_accessed: None,
                repeat_entered_at: None,
                repeat_write_at: None,
                scope_id: 0,
            };
            self.var_type_map.map.insert(id, data);
        }
    }

    pub fn set_last_accessed(&mut self, id: usize, accessed: usize) {
        let initial_typ = self.var_type_map.map.get_mut(&id);
        if let Some(var) = initial_typ {
            var.last_accessed = Some(accessed);
        } else {
            let data = VarTypeMapData {
                typ: IntermediateType::Indeterminate,
                last_accessed: Some(accessed),
                repeat_entered_at: None,
                repeat_write_at: None,
                scope_id: 0,
            };
            self.var_type_map.map.insert(id, data);
        }
    }

    pub fn get_var_scope_id(&self, id: usize) -> Option<usize> {
        self.var_type_map.map.get(&id).cloned().map(|v| v.scope_id)
    }

    pub fn get_repeat_entered_at(&self, id: usize) -> Option<usize> {
        self.var_type_map
            .map
            .get(&id)
            .cloned()
            .and_then(|v| v.repeat_entered_at)
    }

    pub fn get_repeat_write_at(&self, id: usize) -> Option<usize> {
        self.var_type_map
            .map
            .get(&id)
            .cloned()
            .and_then(|v| v.repeat_write_at)
    }

    pub fn set_repeat_entered_at(&mut self, id: usize, entered: usize) {
        let initial_typ = self.var_type_map.map.get_mut(&id);
        if let Some(var) = initial_typ {
            var.repeat_entered_at = Some(entered);
        } else {
            let data = VarTypeMapData {
                typ: IntermediateType::Indeterminate,
                last_accessed: None,
                repeat_write_at: None,
                repeat_entered_at: Some(entered),
                scope_id: 0,
            };
            self.var_type_map.map.insert(id, data);
        }
    }

    pub fn set_repeat_write_at(&mut self, id: usize, written: usize) {
        let initial_typ = self.var_type_map.map.get_mut(&id);
        if let Some(var) = initial_typ {
            var.repeat_write_at = Some(written);
        } else {
            let data = VarTypeMapData {
                typ: IntermediateType::Indeterminate,
                last_accessed: Some(written),
                repeat_write_at: Some(written),
                repeat_entered_at: None,
                scope_id: 0,
            };
            self.var_type_map.map.insert(id, data);
        }
    }

    pub fn set_scope_id(&mut self, id: usize, scope_id: usize) {
        let initial_typ = self.var_type_map.map.get_mut(&id);
        if let Some(var) = initial_typ {
            var.scope_id = scope_id;
        } else {
            let data = VarTypeMapData {
                typ: IntermediateType::Indeterminate,
                last_accessed: None,
                repeat_write_at: None,
                repeat_entered_at: None,
                scope_id,
            };
            self.var_type_map.map.insert(id, data);
        }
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

            IRStmt::Drop { target } => {
                sync_irvar_type(target, ctx);
            }

            IRStmt::JumpIf { condition, .. } | IRStmt::JumpIfNot { condition, .. } => {
                sync_irvar_type(condition, ctx);

                if condition.typ() != &IntermediateType::Boolean {
                    ctx.errors.push_error(CompileError::type_mismatch(
                        "Bool".to_string(),
                        format!("{:?}", condition.typ()),
                        instr.span,
                    ));
                }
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
    let var_count = ctx.var_counter;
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

fn perform_dead_code_elimination(typed_ir: &[TypedIRInstruction]) -> Vec<TypedIRInstruction> {
    // Liveness is computed up front so a drop's fate mirrors its definition's: a dead temp's assign
    // and its drop are both removed. Deciding the drop during the same reverse walk that computes
    // liveness cannot work, because a temp's later real uses are seen only after its drop, which
    // would keep the drop (a DecRef) of a value whose allocation was elided.
    let live = compute_live_set(typed_ir);

    let mut result = Vec::with_capacity(typed_ir.len());
    for instr in typed_ir {
        let keep = match &instr.kind {
            TypedIRStmt::Assign { target, .. } | TypedIRStmt::Drop { target } => {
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

/// The internal function-table key for a method, mangling the owning type into the name. Method
/// identifiers cannot contain a dot, so this never collides with a free function. Method calls
/// compute the same key from the receiver's type.
pub fn method_fn_name(type_name: &str, method_name: &str) -> String {
    format!("{type_name}.{method_name}")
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
        },
        span: m.span,
        statement_id: m.statement_id,
    })
}

/// The well-known finalizer protocol. A conforming type's `delete(self)` is recorded as its
/// descriptor's finalizer and run by the runtime when the object is reclaimed, never called directly.
pub const DELETE_PROTOCOL: &str = "Delete";

/// Record protocol declarations: each protocol's required methods, with the explicit parameter
/// types (dropping `self`) and the return type. A conforming type must provide a matching method.
fn collect_protocol_decls(ast: &[ASTNodeContainer], ctx: &mut AnalysisContext) {
    // Seed the built-in Delete protocol so `type T(Delete):` resolves. Reserved: a user protocol
    // named Delete then reports a redefinition.
    ctx.protocol_table.insert(
        DELETE_PROTOCOL.to_string(),
        vec![ProtocolMethod {
            name: "delete".to_string(),
            params: Vec::new(),
            ret: None,
            span: Span::default(),
        }],
    );

    for node_c in ast {
        if let ASTNode::ProtocolDef { name, type_params: _, methods } = &node_c.node {
            if ctx.protocol_table.contains_key(name) {
                ctx.errors.push_error(CompileError::unexpected_error(
                    format!("protocol '{name}' is already defined"),
                    node_c.span,
                ));
                continue;
            }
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
            ctx.protocol_table.insert(name.clone(), methods);
        }
    }
}

/// Check declared conformances (from `type` headers and `extend` blocks): every protocol must
/// exist, every required method must be provided by the type with a matching signature, and the
/// conformance is recorded. Nominal, by name. The ownership gate (a conformance requires local
/// ownership of the type or the protocol) is trivially satisfied in a single program where
/// everything is local, and is enforced once modules exist.
fn check_conformances(ast: &[ASTNodeContainer], ctx: &mut AnalysisContext) {
    let mut requests: Vec<(String, String, Span)> = Vec::new();
    for node_c in ast {
        match &node_c.node {
            ASTNode::StructDef { name, conformances, .. } => {
                for p in conformances {
                    requests.push((name.clone(), p.clone(), node_c.span));
                }
            }
            ASTNode::ExtendDef { type_name, conformances, .. } => {
                // The extend target must be a known type. The full ownership gate (inherent methods
                // require owning the type, conformance requires owning the type or the protocol) is
                // trivial in a single program where everything is local, and is enforced once
                // modules give types a qualified identity.
                if !ctx.struct_table.contains_key(type_name) {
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

    for (type_name, proto_name, span) in requests {
        if !ctx.struct_table.contains_key(&type_name) {
            ctx.errors.push_error(CompileError::unexpected_error(
                format!("unknown type '{type_name}'"),
                span,
            ));
            continue;
        }
        let Some(methods) = ctx.protocol_table.get(&proto_name).cloned() else {
            ctx.errors.push_error(CompileError::unexpected_error(
                format!("unknown protocol '{proto_name}'"),
                span,
            ));
            continue;
        };

        for m in &methods {
            // Some overload of `Type.method` must match the protocol method: same explicit
            // parameter types (after `self`) and the same return type.
            let base = method_fn_name(&type_name, &m.name);
            let entries = ctx.overloads.get(&base).cloned().unwrap_or_default();
            let satisfied = entries.iter().any(|e| {
                let explicit: Vec<IntermediateType> = e.params.iter().skip(1).cloned().collect();
                explicit == m.params
                    && ctx.function_table.get(&e.link).is_some_and(|s| s.ret == m.ret)
            });
            if !satisfied {
                ctx.errors.push_error(CompileError::unexpected_error(
                    format!(
                        "type '{type_name}' does not conform to protocol '{proto_name}': no method '{}' matching the protocol signature",
                        m.name
                    ),
                    span,
                ));
            }
        }

        ctx.conformances
            .entry(type_name)
            .or_default()
            .insert(proto_name);
    }
}

pub fn analyze_ast(ast: &[ASTNodeContainer]) -> AnalysisContext {
    let mut ctx = AnalysisContext::new();

    // Prepend the prelude (library types and functions, such as `Range`/`range`) so it is analyzed
    // and compiled with the program. Iteration syntax desugars to calls into it.
    let mut combined = crate::prelude::prelude_ast();
    combined.extend_from_slice(ast);

    // Methods in type bodies and `extend` blocks become mangled top-level functions before any pass
    // runs, so the rest of the pipeline treats them as ordinary functions taking `self`.
    let expanded = hoist_methods(&combined, &mut ctx);
    let ast = &expanded;

    collect_struct_decls(ast, &mut ctx);
    // Dynamically discovered descriptors (arrays, the list, generic type instances) take ids after
    // the up-front struct descriptors.
    ctx.next_descriptor_id = ctx.struct_table.len();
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
            if ctx.struct_table.contains_key(name) {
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

            let id = ctx.struct_table.len();
            ctx.struct_table.insert(
                name.clone(),
                StructLayout {
                    id,
                    fields: layout_fields,
                },
            );
        }
    }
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
        } = &node_c.node
        {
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
            // be overloaded by parameter types; a duplicate is one with the exact same types.
            let param_types: Vec<IntermediateType> = params.iter().map(|p| p.ty.clone()).collect();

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
            let id = FuncId::new(ctx.function_table.len() + 1);
            ctx.function_table.insert(
                link.clone(),
                FuncSig {
                    id,
                    params: param_types.clone(),
                    ret: ret.clone(),
                },
            );
            ctx.overloads.entry(name.clone()).or_default().push(OverloadEntry {
                params: param_types,
                link,
            });
        }
    }
}

/// The function-table link name for an overload, the name with each parameter type appended. A type
/// cannot contain `$` in its display, so this does not collide with a plain name.
fn mangle_overload(name: &str, params: &[IntermediateType]) -> String {
    let mut out = name.to_string();
    for p in params {
        out.push('$');
        out.push_str(&p.to_string());
    }
    out
}

/// The link name a function definition lowers to, resolved from its parameter types through the
/// overload table (the name itself when it is not overloaded).
fn def_link_name(ctx: &AnalysisContext, name: &str, params: &[Param]) -> String {
    let param_types: Vec<IntermediateType> = params.iter().map(|p| p.ty.clone()).collect();
    ctx.overloads
        .get(name)
        .and_then(|es| es.iter().find(|e| e.params == param_types))
        .map(|e| e.link.clone())
        .unwrap_or_else(|| name.to_string())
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
                IntermediateType::Custom { name } => ctx
                    .conformances
                    .get(name)
                    .is_some_and(|s| s.contains(bound)),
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
                IntermediateType::Custom { name } => {
                    ctx.conformances.get(name).is_some_and(|s| s.contains(bound))
                }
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
    if ctx.struct_table.contains_key(&mangled) {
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
    let descriptor_id = ctx.alloc_descriptor_id();
    ctx.struct_table.insert(
        mangled.clone(),
        StructLayout {
            id: descriptor_id,
            fields: layout_fields,
        },
    );

    // Carry the instance's protocol conformances (bare protocol names for now).
    if !template.conformances.is_empty() {
        let set = ctx.conformances.entry(mangled.clone()).or_default();
        for p in &template.conformances {
            set.insert(p.clone());
        }
    }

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

    Some(mangled)
}

/// Substitute bound type parameters within a type, recursing through containers so a parameter nested
/// anywhere is replaced. A bare type parameter appears as `Custom { name }`; an applied reference such
/// as `Iterator[T]` appears as `Generic`, whose arguments are substituted in place.
fn substitute_type(ty: &IntermediateType, bindings: &HashMap<String, IntermediateType>) -> IntermediateType {
    match ty {
        IntermediateType::Custom { name } => {
            bindings.get(name).cloned().unwrap_or_else(|| ty.clone())
        }
        IntermediateType::Generic { name, args } => IntermediateType::Generic {
            name: name.clone(),
            args: args.iter().map(|a| substitute_type(a, bindings)).collect(),
        },
        IntermediateType::Array { inner } => IntermediateType::Array {
            inner: Box::new(substitute_type(inner, bindings)),
        },
        IntermediateType::List { inner } => IntermediateType::List {
            inner: Box::new(substitute_type(inner, bindings)),
        },
        IntermediateType::Tuple { inner } => IntermediateType::Tuple {
            inner: inner.iter().map(|t| substitute_type(t, bindings)).collect(),
        },
        IntermediateType::Object { properties } => IntermediateType::Object {
            properties: properties
                .iter()
                .map(|(k, v)| (k.clone(), substitute_type(v, bindings)))
                .collect(),
        },
        IntermediateType::Indirect { target } => IntermediateType::Indirect {
            target: Box::new(substitute_type(target, bindings)),
        },
        other => other.clone(),
    }
}

/// Infer type-parameter bindings by matching a template type against a concrete one, recursing
/// through containers. A template `Array[T]` against a concrete `Array[Int]` binds `T = Int`. A
/// conflicting binding for the same parameter is an error the caller surfaces.
fn unify_type_params(
    template: &IntermediateType,
    concrete: &IntermediateType,
    type_param_names: &HashSet<String>,
    bindings: &mut HashMap<String, IntermediateType>,
) -> Result<(), (String, IntermediateType, IntermediateType)> {
    match template {
        IntermediateType::Custom { name } if type_param_names.contains(name) => {
            match bindings.get(name) {
                Some(existing) if existing != concrete => {
                    Err((name.clone(), existing.clone(), concrete.clone()))
                }
                _ => {
                    bindings.insert(name.clone(), concrete.clone());
                    Ok(())
                }
            }
        }
        IntermediateType::Array { inner: t } => {
            if let IntermediateType::Array { inner: c } = concrete {
                unify_type_params(t, c, type_param_names, bindings)
            } else {
                Ok(())
            }
        }
        IntermediateType::List { inner: t } => {
            if let IntermediateType::List { inner: c } = concrete {
                unify_type_params(t, c, type_param_names, bindings)
            } else {
                Ok(())
            }
        }
        IntermediateType::Generic { args: t_args, .. } => {
            if let IntermediateType::Generic { args: c_args, .. } = concrete {
                for (t, c) in t_args.iter().zip(c_args.iter()) {
                    unify_type_params(t, c, type_param_names, bindings)?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The function-table key for a generic instance, the template name with each type argument appended
/// in parameter order.
fn mangle_instance(
    template_name: &str,
    type_params: &[TypeParam],
    bindings: &HashMap<String, IntermediateType>,
) -> String {
    let mut out = template_name.to_string();
    for tp in type_params {
        let arg = bindings
            .get(&tp.name)
            .map(|t| t.to_string())
            .unwrap_or_else(|| "?".to_string());
        out.push('$');
        out.push_str(&arg);
    }
    out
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

    let typ = match IntermediateType::type_from_expr(expr) {
        Ok(t) => {
            if let Some(h) = hint {
                match h.try_apply_type_hint(&t, expr.span) {
                    Ok(new_t) => new_t,
                    Err(e) => {
                        ctx.errors.push_error(e.clone());
                        t
                    }
                }
            } else {
                t
            }
        }
        Err(error) => {
            ctx.errors.push_error(error);
            IntermediateType::Indeterminate
        }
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
                    LIST_BACKING_OFFSET, LIST_CAP_OFFSET, LIST_LEN_OFFSET, LIST_SIZE,
                };
                if args.len() != 1 {
                    return Err(CompileError::unexpected_error(
                        format!("'list' expects 1 argument (an array), got {}", args.len()),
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
                        descriptor: ctx.list_descriptor_id(),
                        size: LIST_SIZE,
                        offsets: vec![LIST_LEN_OFFSET, LIST_CAP_OFFSET, LIST_BACKING_OFFSET],
                        args: vec![n.clone(), n.clone(), arr_var.clone()],
                    },
                    span: expr.span,
                    statement_id,
                    scope_id: ctx.current_scope,
                });

                // StructNew retained the backing array; drop the source temp to balance.
                if arr_var.is_temp() {
                    all_instrs.push(IRInstruction::drop(arr_var, expr.span, statement_id, ctx.current_scope));
                }
                return Ok((target, all_instrs));
            }

            // A call to a value-returning builtin (for example `read_int()`) lowers to a
            // `CallBuiltin` with a destination, typed from the builtin's return.
            if let Some(builtin) = Builtin::from_name(&fn_name) {
                let Some(ret) = builtin.ret_type() else {
                    return Err(CompileError::unexpected_error(
                        format!(
                            "'{}' does not return a value and cannot be used in an expression",
                            builtin.name()
                        ),
                        expr.span,
                    ));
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

                let mut all_instrs = Vec::new();
                let mut arg_vars = Vec::with_capacity(args.len());
                let mut temp_args = Vec::new();
                for arg in args {
                    let (temp, _) = fresh_temp_var(arg, ctx, None);
                    ctx.set_scope_id(temp.id(), ctx.current_scope);
                    let (arg_var, instrs) =
                        flatten_expr_to_var(arg, ctx, temp.clone(), None, statement_id)?;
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
                let template = ctx
                    .generic_templates
                    .get(&fn_name)
                    .cloned()
                    .expect("generic template present");
                if args.len() != template.params.len() {
                    return Err(CompileError::unexpected_error(
                        format!(
                            "function '{fn_name}' expects {} argument(s), got {}",
                            template.params.len(),
                            args.len()
                        ),
                        expr.span,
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
                                        format!(
                                            "conflicting types for '{name}': {existing} and {arg_ty}"
                                        ),
                                        expr.span,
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
                            expr.span,
                        ));
                    }
                }
                match instantiate_generic(ctx, &fn_name, &bindings, expr.span) {
                    Some(m) => m,
                    None => {
                        return Err(CompileError::internal_compiler_error(
                            "generic template vanished during instantiation",
                        ));
                    }
                }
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
            );
            let descriptor = ctx.get_or_create_array_descriptor(&inner);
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

            let (elem_ty, getter) = match ctx.get_type(base_var.id()) {
                IntermediateType::Array { inner } => (*inner, Builtin::ArrayGet),
                IntermediateType::List { inner } => (*inner, Builtin::ListGet),
                other => {
                    return Err(CompileError::unexpected_error(
                        format!("cannot index a value of type {other}"),
                        base.span,
                    ));
                }
            };

            let (idx_temp, _) = fresh_temp_var(index, ctx, Some(&IntermediateType::Int));
            ctx.set_scope_id(idx_temp.id(), ctx.current_scope);
            let (idx_var, idx_instrs) =
                flatten_expr_to_var(index, ctx, idx_temp, Some(&IntermediateType::Int), statement_id)?;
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
        ExprKind::Invalid => Ok((target, vec![])),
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

    let mut arg_vars = Vec::with_capacity(args.len());
    let mut temp_args = Vec::new();
    for arg in args {
        let (temp, _) = fresh_temp_var(arg, ctx, None);
        ctx.set_scope_id(temp.id(), ctx.current_scope);
        match flatten_expr_to_var(arg, ctx, temp.clone(), None, statement_id) {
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

/// Release the current function's reference-typed parameters before a `return`. The scope-end drops
/// are emitted after the function body and so land textually after the return, where they never run,
/// so each return path must release the parameters itself. The value being returned is skipped, since
/// returning transfers its ownership to the caller. This is the parameter slice of the full
/// drop-on-all-exits story (locals on early-return paths still wait on the CFG-based pass).
fn emit_return_param_drops(ctx: &mut AnalysisContext, returned_id: Option<usize>, span: Span) {
    // A finalizer borrows its dying object: the runtime invokes it without a retain, so releasing
    // `self` here would underflow the count and re-enter collection.
    if ctx.current_fn_is_finalizer {
        return;
    }
    let Some(fn_scope) = ctx.current_fn_scope else {
        return;
    };
    let params: Vec<VariableInfo> = ctx.scopes.scopes[fn_scope]
        .vars
        .values()
        .filter(|v| !v.moved && Some(v.id) != returned_id)
        .cloned()
        .collect();
    for v in params {
        let typ = ctx.get_type(v.id);
        if matches!(typ, IntermediateType::Custom { .. }
                | IntermediateType::String
                | IntermediateType::Array { .. }
                | IntermediateType::List { .. }) {
            let var = IRVar::Var {
                metadata: v.metadata(typ, span),
            };
            ctx.ir_output
                .push(IRInstruction::drop(var, span, usize::MAX, fn_scope));
        }
    }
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
        .is_some_and(|t| ctx.conformances.get(t).is_some_and(|s| s.contains(DELETE_PROTOCOL)));
    ctx.current_scope = fn_scope;
    ctx.current_fn_ret = ret.clone();
    ctx.current_fn_scope = Some(fn_scope);

    // Parameters are locals of the function scope, arriving in R1.. at runtime.
    let mut ir_params = Vec::with_capacity(params.len());
    for p in params {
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
        ctx.set_type(id, p.ty.clone(), p.span);
        ctx.set_scope_id(id, fn_scope);
        ctx.scopes.scopes[fn_scope].vars.insert(p.name.clone(), vinfo);
        ir_params.push(IrParam {
            name: p.name.clone(),
            id,
            typ: p.ty.clone(),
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
        ret: ret.clone(),
        body: body_ir,
        // Filled in by resolve_types once the global var count is known.
        var_count: 0,
    });
}

/// Desugar `for x in seq:` over an iterable that provides `iter`/`has_next`/`next`. The behavior is
/// ordinary method calls resolved on the iterable's type, which the prelude `Range` and any user
/// type can provide. `seq_name` is the already-bound temporary holding the iterable.
fn for_over_iterator(
    seq_name: &str,
    var: &str,
    body: &[ASTNodeContainer],
    span: Span,
    sid: usize,
) -> Vec<ASTNodeContainer> {
    let it_name = format!("$it_{sid}");

    let iter_call = Expr::call(
        Expr::field_access(
            Expr::variable(seq_name.to_string(), span, sid),
            "iter".to_string(),
            span,
            sid,
        ),
        Vec::new(),
        span,
        sid,
    );
    let let_it = ASTNodeContainer {
        node: ASTNode::VarDecl(VarName::new(it_name.clone(), span), Some(iter_call)),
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
        node: ASTNode::VarDecl(VarName::new(var.to_string(), span), Some(next_call)),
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

/// Desugar `for x in seq:` over an array or list into an index loop, since both expose `len` and
/// indexing. This is a stopgap: once protocols are generic, arrays and lists become iterable through
/// the `Iterator` protocol and this path folds back onto `for_over_iterator`. `seq_name` is the
/// already-bound temporary holding the collection.
fn for_over_indexed(
    seq_name: &str,
    var: &str,
    body: &[ASTNodeContainer],
    span: Span,
    sid: usize,
) -> Vec<ASTNodeContainer> {
    let idx_name = format!("$i_{sid}");

    let let_idx = ASTNodeContainer {
        node: ASTNode::VarDecl(
            VarName::new(idx_name.clone(), span),
            Some(Expr::int(0, span, sid)),
        ),
        span,
        statement_id: sid,
    };

    let len_call = Expr::call(
        Expr::variable("len".to_string(), span, sid),
        vec![Expr::variable(seq_name.to_string(), span, sid)],
        span,
        sid,
    );
    let condition = Expr::bin_op(
        Expr::variable(idx_name.clone(), span, sid),
        len_call,
        BinaryOp::LessThan,
        span,
        sid,
    );

    let element = Expr::index(
        Expr::variable(seq_name.to_string(), span, sid),
        Expr::variable(idx_name.clone(), span, sid),
        span,
        sid,
    );
    let bind_element = ASTNodeContainer {
        node: ASTNode::VarDecl(VarName::new(var.to_string(), span), Some(element)),
        span,
        statement_id: sid,
    };
    let advance = ASTNodeContainer {
        node: ASTNode::Assignment(
            VarName::new(idx_name.clone(), span),
            Expr::bin_op(
                Expr::variable(idx_name, span, sid),
                Expr::int(1, span, sid),
                BinaryOp::Add,
                span,
                sid,
            ),
        ),
        span,
        statement_id: sid,
    };

    let mut while_body = vec![bind_element];
    while_body.extend(body.iter().cloned());
    while_body.push(advance);

    vec![
        let_idx,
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
/// still be lowered in a single pass. A plain variable is answered from the scope directly. Anything
/// else is flattened into a throwaway temporary: flatten hands its instructions back to the caller
/// rather than emitting them, so discarding the result leaves `ir_output` untouched, and any
/// diagnostics it raised are rolled back since the real lowering re-runs the same flatten.
fn resolve_expr_type(expr: &Expr, ctx: &mut AnalysisContext, statement_id: usize) -> IntermediateType {
    if let ExprKind::Variable(varname) = &expr.kind {
        return match ctx
            .scopes
            .var_access_from_scope(varname.name(), ctx.current_scope)
        {
            Some(scope_idx) => {
                let id = ctx.scopes.scopes[scope_idx].vars[varname.name()].id;
                ctx.get_type(id)
            }
            None => IntermediateType::Indeterminate,
        };
    }

    let error_mark = ctx.errors.len();
    let (temp, _) = fresh_temp_var(expr, ctx, None);
    ctx.set_scope_id(temp.id(), ctx.current_scope);
    let resolved = match flatten_expr_to_var(expr, ctx, temp.clone(), None, statement_id) {
        Ok((var, _discarded)) => match var.typ() {
            IntermediateType::Indeterminate => ctx.get_type(var.id()),
            typ => typ.clone(),
        },
        Err(_) => IntermediateType::Indeterminate,
    };
    ctx.errors.truncate(error_mark);
    resolved
}

pub fn create_scopes_map_ast(
    ast: &[ASTNodeContainer],
    ctx: &mut AnalysisContext,
    repeated: Option<usize>,
) {
    for node_c in ast {
        match &node_c.node {
            ASTNode::FunctionDef {
                name,
                type_params,
                params,
                ret,
                body,
            } => {
                // Generic functions are templates: instantiated per concrete type at call sites
                // (monomorphization), not lowered at their definition.
                if !type_params.is_empty() {
                    continue;
                }
                // Lower under the overload's link name so each overload is a distinct unit.
                let link = def_link_name(ctx, name, params);
                lower_function_unit(ctx, &link, params, ret, body, node_c.statement_id);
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
                            emit_return_param_drops(ctx, Some(ret_var.id()), node_c.span);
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
                    emit_return_param_drops(ctx, None, node_c.span);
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
                    ExprKind::Call { callee, .. } => match &callee.kind {
                        ExprKind::Variable(name) => Builtin::from_name(name.name()),
                        _ => None,
                    },
                    _ => None,
                };

                match (&expr.kind, builtin) {
                    (ExprKind::Call { args, .. }, Some(builtin)) => {
                        lower_builtin_call(builtin, args, expr, ctx, node_c.statement_id);
                    }
                    (ExprKind::Call { .. }, None) => {
                        // A user-function call evaluated for effect: lower it and discard the
                        // result into a throwaway temporary.
                        let (temp, _) = fresh_temp_var(expr, ctx, None);
                        ctx.set_scope_id(temp.id(), ctx.current_scope);
                        match flatten_expr_to_var(expr, ctx, temp, None, node_c.statement_id) {
                            Ok((_, mut instrs)) => ctx.ir_output.append(&mut instrs),
                            Err(e) => ctx.errors.push_error(e),
                        }
                    }
                    // Other expression statements have no effect yet and emit no IR.
                    _ => {}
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
            ASTNode::VarDecl(varname, expr) => {
                                if let Some(decl_expr) = expr {
                                    create_scopes_map_expr(decl_expr, ctx, node_c.statement_id);
                                }
                                let mut typ = IntermediateType::Indeterminate;
                                if let Some(assign_expr) = expr {
                                    match IntermediateType::type_from_expr(assign_expr) {
                                        Ok(t) => typ = t,
                                        Err(error) => {
                                            ctx.errors.push_error(error);
                                        }
                                    }
                                }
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
                                        let mut typ = IntermediateType::Indeterminate;
                                        match IntermediateType::type_from_expr(assign_expr) {
                                            Ok(t) => typ = t,
                                            Err(error) => {
                                                ctx.errors.push_error(error);
                                            }
                                        }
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
                                        if matches!(target_type, IntermediateType::Custom { .. }) {
                                            // Reassigning a reference variable must release its old
                                            // value. Evaluate the new value into a temp first (so
                                            // the right side can still read the old value), then
                                            // release the old, then move the temp in.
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
                // Desugar `for x in e:` and lower it. Arrays and lists take an index loop (they expose
                // `len` and indexing); everything else goes through the `Iterator` protocol
                // (`iter`/`has_next`/`next`), which the prelude `Range` and any user type provide.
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

                // Resolve the iterable's type before lowering to choose how to iterate, then bind it
                // once so it is evaluated a single time.
                let seq_type = resolve_expr_type(iterable, ctx, sid);

                let mut nodes = vec![ASTNodeContainer {
                    node: ASTNode::VarDecl(
                        VarName::new(seq_name.clone(), span),
                        Some(iterable.clone()),
                    ),
                    span,
                    statement_id: sid,
                }];
                if matches!(
                    seq_type,
                    IntermediateType::Array { .. } | IntermediateType::List { .. }
                ) {
                    nodes.extend(for_over_indexed(&seq_name, var, body, span, sid));
                } else {
                    nodes.extend(for_over_iterator(&seq_name, var, body, span, sid));
                }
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

                                if cond_var.typ() != &IntermediateType::Boolean {
                                    ctx.errors.push_error(CompileError::type_mismatch(
                                        "Bool",
                                        format!("{:?}", cond_var.typ()),
                                        cond_span,
                                    ));
                                }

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

                                // Lower loop body
                                create_scopes_map_ast(body, ctx, Some(repeated.unwrap_or(node_c.statement_id)));

                                // Pop labels
                                ctx.loop_break_labels.pop();
                                ctx.loop_continue_labels.pop();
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
                                if let Some(label) = ctx.loop_break_labels.last() {
                                    ctx.ir_output.push(IRInstruction::jump(
                                        label.clone(),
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
                                if let Some(label) = ctx.loop_continue_labels.last() {
                                    ctx.ir_output.push(IRInstruction::jump(
                                        label.clone(),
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
            ASTNode::ProtocolDef { .. } => {}
            ASTNode::ExtendDef { .. } => {}
            ASTNode::Comment(_comment ) => (),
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
                    }
                } else {
                    Span {
                        start: 0,
                        end: 0,
                        line: 0,
                        column: 0,
                    }
                };
                let var = IRVar::Var {
                    metadata: varinfo.metadata(typ, span),
                };
                // Figure a better id
                let drop_instr = IRInstruction::drop(var, span, usize::MAX, ctx.current_scope);
                drop_instructions.push(drop_instr);
            }
        }

        ctx.ir_output.extend_from_slice(&drop_instructions);
    }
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

    if result_var.typ() != &IntermediateType::Boolean {
        ctx.errors.push_error(CompileError::type_mismatch(
            "Bool",
            format!("{:?}", result_var.typ()),
            cond.span,
        ));
    }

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
            "protocol Shape:\n    fn area(self) -> Int\n\ntype Square(Shape):\n    s: Int\n",
        );
        assert!(
            ctx.errors().is_fatal(),
            "expected a conformance error for the missing method"
        );
    }

    #[test]
    fn generic_bound_not_satisfied_errors() {
        let ctx = analyze_src(
            "protocol Named:\n    fn name(self) -> String\n\ntype Cat:\n    id: Int\n\nfn announce[T: Named](x: T) -> String:\n    return x.name()\n\nlet c = Cat(1)\nlet s = announce(c)\n",
        );
        assert!(
            ctx.errors().is_fatal(),
            "expected an unsatisfied-bound error"
        );
    }

    #[test]
    fn extend_unknown_type_errors() {
        let ctx = analyze_src("extend Ghost:\n    fn boo(self) -> Int:\n        return 0\n");
        assert!(
            ctx.errors().is_fatal(),
            "expected an error extending an unknown type"
        );
    }

    #[test]
    fn conformance_with_matching_method_is_accepted() {
        let ctx = analyze_src(
            "protocol Shape:\n    fn area(self) -> Int\n\ntype Square(Shape):\n    s: Int\n\n    fn area(self) -> Int:\n        return self.s * self.s\n",
        );
        assert!(
            !ctx.errors().is_fatal(),
            "unexpected errors: {:?}",
            ctx.errors()
        );
    }

    #[test]
    fn lowers_function_def_and_call() {
        let ctx = analyze_src("fn add(a: Int, b: Int) -> Int:\n    return a + b\n\nlet x = add(2, 3)\n");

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
        let ctx = analyze_src("fn one(a: Int) -> Int:\n    return a\n\nlet x = one(1, 2)\n");
        assert!(ctx.errors().is_fatal(), "expected an arity error");
    }

    #[test]
    fn lowers_print_builtin() {
        let ctx = analyze_src("let x = 5\nprint(x)\n");
        assert!(!ctx.errors().is_fatal(), "errors: {:?}", ctx.errors());
        let main = ctx.main_function();
        assert!(
            main.body.iter().any(|i| matches!(
                i.kind,
                TypedIRStmt::CallBuiltin {
                    builtin: Builtin::Print,
                    ..
                }
            )),
            "no print builtin lowered: {:?}",
            main.body
        );
    }
}
