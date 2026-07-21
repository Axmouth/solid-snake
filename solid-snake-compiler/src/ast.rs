use std::collections::BTreeMap;

use crate::{error_reporting::CompileError, parser::lexer::token::Token};

#[derive(Debug, Clone)]
pub struct ASTNodeContainer {
    pub node: ASTNode,
    pub span: Span,
    pub statement_id: usize,
}

impl ASTNodeContainer {
    pub fn pretty(&self, indent: usize) -> String {
        let printed = self.node.pretty(indent);
        format!("[{}:{}] {}", self.span.line, self.statement_id, printed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
    Equal,
    NotEqual,
    LessThan,
    GreaterThan,
    LessThanOrEqual,
    GreaterThanOrEqual,
    LogicalAnd,
    LogicalOr,
    ShiftLeft,
    ShiftRight,
    BitwiseAnd,
    BitwiseOr,
}

pub fn parse_bin_op(s: &str, span: Span) -> Result<BinaryOp, CompileError> {
    match s {
        "+" => Ok(BinaryOp::Add),
        "-" => Ok(BinaryOp::Subtract),
        "*" => Ok(BinaryOp::Multiply),
        "/" => Ok(BinaryOp::Divide),
        "%" => Ok(BinaryOp::Modulo),
        "==" => Ok(BinaryOp::Equal),
        "!=" => Ok(BinaryOp::NotEqual),
        "<" => Ok(BinaryOp::LessThan),
        ">" => Ok(BinaryOp::GreaterThan),
        "<=" => Ok(BinaryOp::LessThanOrEqual),
        ">=" => Ok(BinaryOp::GreaterThanOrEqual),
        "<<" => Ok(BinaryOp::ShiftLeft),
        ">>" => Ok(BinaryOp::ShiftRight),
        "&" => Ok(BinaryOp::BitwiseAnd),
        "|" => Ok(BinaryOp::BitwiseOr),
        "and" => Ok(BinaryOp::LogicalAnd),
        "or" => Ok(BinaryOp::LogicalOr),
        _ => Err(CompileError::invalid_operand(s.to_string(), span)),
    }
}

impl BinaryOp {
    pub fn is_comparison(&self) -> bool {
        matches!(
            self,
            BinaryOp::LessThan
                | BinaryOp::LessThanOrEqual
                | BinaryOp::GreaterThan
                | BinaryOp::GreaterThanOrEqual
                | BinaryOp::NotEqual
                | BinaryOp::Equal
        )
    }

    pub fn is_commutative_and_associative(&self) -> bool {
        matches!(
            self,
            BinaryOp::Add | BinaryOp::Multiply | BinaryOp::BitwiseAnd | BinaryOp::BitwiseOr
        )
    }

    pub fn from_token(token: &Token) -> Option<BinaryOp> {
        Some(match token {
            Token::EqEq => BinaryOp::Equal,
            Token::NotEq => BinaryOp::NotEqual,
            Token::Gt => BinaryOp::GreaterThan,
            Token::Gte => BinaryOp::GreaterThanOrEqual,
            Token::Lt => BinaryOp::LessThan,
            Token::Lte => BinaryOp::LessThanOrEqual,
            Token::Plus => BinaryOp::Add,
            Token::Minus => BinaryOp::Subtract,
            Token::Star => BinaryOp::Multiply,
            Token::Slash => BinaryOp::Divide,
            Token::Percent => BinaryOp::Modulo,
            Token::And => BinaryOp::LogicalAnd,
            Token::Or => BinaryOp::LogicalOr,
            Token::LShift => BinaryOp::ShiftLeft,
            Token::RShift => BinaryOp::ShiftRight,
            Token::Ampersand => BinaryOp::BitwiseAnd,
            Token::Pipe => BinaryOp::BitwiseOr,
            _ => None?,
        })
    }

    /// Binding precedence for the iterative expression parser (higher binds tighter).
    /// Returns `None` for operators not yet wired into expression parsing
    /// (shift/bitwise) — the parser then leaves them unconsumed, preserving prior behavior.
    pub fn precedence(self) -> Option<u8> {
        Some(match self {
            BinaryOp::LogicalOr => 1,
            BinaryOp::LogicalAnd => 2,
            BinaryOp::Equal | BinaryOp::NotEqual => 3,
            BinaryOp::LessThan
            | BinaryOp::GreaterThan
            | BinaryOp::LessThanOrEqual
            | BinaryOp::GreaterThanOrEqual => 4,
            BinaryOp::Add | BinaryOp::Subtract => 5,
            BinaryOp::Multiply | BinaryOp::Divide | BinaryOp::Modulo => 6,
            BinaryOp::ShiftLeft
            | BinaryOp::ShiftRight
            | BinaryOp::BitwiseAnd
            | BinaryOp::BitwiseOr => return None,
        })
    }

    pub fn pretty(&self) -> &'static str {
        match self {
            BinaryOp::Add => "+",
            BinaryOp::Subtract => "-",
            BinaryOp::Multiply => "*",
            BinaryOp::Divide => "/",
            BinaryOp::Modulo => "%",
            BinaryOp::Equal => "==",
            BinaryOp::NotEqual => "!=",
            BinaryOp::LessThan => "<",
            BinaryOp::LessThanOrEqual => "<=",
            BinaryOp::GreaterThan => ">",
            BinaryOp::GreaterThanOrEqual => ">=",
            BinaryOp::LogicalAnd => "and",
            BinaryOp::LogicalOr => "or",
            BinaryOp::ShiftLeft => "<<",
            BinaryOp::ShiftRight => ">>",
            BinaryOp::BitwiseAnd => "&",
            BinaryOp::BitwiseOr => "|",
        }
    }
}

impl std::fmt::Display for BinaryOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let op_str = match self {
            BinaryOp::Add => "+",
            BinaryOp::Subtract => "-",
            BinaryOp::Multiply => "*",
            BinaryOp::Divide => "/",
            BinaryOp::Modulo => "%",
            BinaryOp::Equal => "==",
            BinaryOp::NotEqual => "-",
            BinaryOp::LessThan => "<",
            BinaryOp::GreaterThan => ">",
            BinaryOp::LessThanOrEqual => "=<",
            BinaryOp::GreaterThanOrEqual => ">=",
            BinaryOp::LogicalAnd => "and",
            BinaryOp::LogicalOr => "or",
            BinaryOp::ShiftLeft => "<<",
            BinaryOp::ShiftRight => ">>",
            BinaryOp::BitwiseAnd => "&",
            BinaryOp::BitwiseOr => "|",
        };
        write!(f, "{}", op_str)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
}

impl UnaryOp {
    pub fn pretty(&self) -> &'static str {
        match self {
            UnaryOp::Neg => "-",
            UnaryOp::Not => "not",
        }
    }
}

pub fn parse_un_op(s: &str, span: Span) -> Result<UnaryOp, CompileError> {
    match s {
        "-" => Ok(UnaryOp::Neg),
        "not" => Ok(UnaryOp::Not),
        _ => Err(CompileError::invalid_operand(s.to_string(), span)),
    }
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
    pub statement_id: usize,
}

impl Expr {
    pub fn bool(val: bool, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::Bool(val),
            span,
            statement_id,
        }
    }

    pub fn string(val: String, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::String(val),
            span,
            statement_id,
        }
    }

    pub fn number(val: String, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::Number(val),
            span,
            statement_id,
        }
    }

    pub fn float(val: f64, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::Float(val),
            span,
            statement_id,
        }
    }

    pub fn int(val: i64, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::Int(val),
            span,
            statement_id,
        }
    }

    pub fn uint(val: u64, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::UInt(val),
            span,
            statement_id,
        }
    }

    pub fn variable(val: String, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::Variable(VarName::new(val, span)),
            span,
            statement_id,
        }
    }

    pub fn un_op(expr: Expr, op: UnaryOp, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::UnaryOp {
                op,
                expr: Box::new(expr),
            },
            span,
            statement_id,
        }
    }

    pub fn bin_op(left: Expr, right: Expr, op: BinaryOp, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::BinaryOp {
                left: Box::new(left),
                right: Box::new(right),
                op,
            },
            span,
            statement_id,
        }
    }

    pub fn call(callee: Expr, args: Vec<Expr>, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::Call {
                callee: Box::new(callee),
                args,
            },
            span,
            statement_id,
        }
    }

    pub fn field_access(base: Expr, field: String, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::FieldAccess {
                base: Box::new(base),
                field,
            },
            span,
            statement_id,
        }
    }

    pub fn array_lit(elements: Vec<Expr>, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::ArrayLit(elements),
            span,
            statement_id,
        }
    }

    pub fn match_expr(scrutinee: Expr, arms: Vec<MatchArm>, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            span,
            statement_id,
        }
    }

    pub fn try_expr(inner: Expr, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::Try {
                inner: Box::new(inner),
            },
            span,
            statement_id,
        }
    }

    pub fn index(base: Expr, index: Expr, span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::Index {
                base: Box::new(base),
                index: Box::new(index),
            },
            span,
            statement_id,
        }
    }

    pub fn invalid(span: Span, statement_id: usize) -> Self {
        Self {
            kind: ExprKind::Invalid,
            span,
            statement_id,
        }
    }

    pub fn is_numeric_literal(&self) -> bool {
        matches!(
            self.kind,
            ExprKind::Number(..) | ExprKind::Int(..) | ExprKind::UInt(..) | ExprKind::Float(..)
        )
    }

    pub fn is_bool_literal(&self) -> bool {
        matches!(self.kind, ExprKind::Bool(..))
    }

    pub fn normalized(&self) -> Self {
        Self {
            kind: self.kind.normalized(),
            ..self.clone()
        }
    }

    pub fn pretty(&self) -> String {
        match &self.kind {
            ExprKind::Bool(v) => v.to_string(),
            ExprKind::Int(i) => i.to_string(),
            ExprKind::Float(f) => f.to_string(),
            ExprKind::String(s) => format!("{:?}", s),
            ExprKind::Variable(v) => v.name.clone(),
            ExprKind::UnaryOp { op, expr } => format!("({}{})", op.pretty(), expr.pretty()),
            ExprKind::BinaryOp { left, op, right } => {
                format!("({} {} {})", left.pretty(), op.pretty(), right.pretty())
            }
            ExprKind::Call { callee, args } => {
                let args = args.iter().map(|a| a.pretty()).collect::<Vec<_>>().join(", ");
                format!("{}({})", callee.pretty(), args)
            }
            ExprKind::FieldAccess { base, field } => format!("{}.{}", base.pretty(), field),
            ExprKind::ArrayLit(elements) => {
                let items = elements.iter().map(|e| e.pretty()).collect::<Vec<_>>().join(", ");
                format!("[{items}]")
            }
            ExprKind::Index { base, index } => format!("{}[{}]", base.pretty(), index.pretty()),
            ExprKind::Match { scrutinee, arms } => {
                let cases = arms
                    .iter()
                    .map(|a| {
                        let binds = if a.pattern.bindings.is_empty() {
                            String::new()
                        } else {
                            format!("({})", a.pattern.bindings.join(", "))
                        };
                        format!("case {}{}: ...", a.pattern.variant, binds)
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                format!("match {}: {}", scrutinee.pretty(), cases)
            }
            ExprKind::Try { inner } => format!("{}?", inner.pretty()),
            ExprKind::Invalid => "<error>".to_string(),
            ExprKind::Number(n) => n.clone(),
            ExprKind::UInt(u) => u.to_string(),
        }
    }
}

// TODO more literal values like boolean, string, array, list, tuple dictionary/object
// TODO type declarations, first primitives, then complex types (ie List[Int]), then custom (anonymous structs effectively)
#[derive(Debug, Clone)]
pub enum ExprKind {
    Bool(bool),
    Number(String),
    Float(f64),
    Int(i64),
    UInt(u64),
    String(String),
    Variable(VarName),
    UnaryOp {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    BinaryOp {
        left: Box<Expr>,
        op: BinaryOp,
        right: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    FieldAccess {
        base: Box<Expr>,
        field: String,
    },
    /// An array literal, `[a, b, c]`. Elements must share a type.
    ArrayLit(Vec<Expr>),
    /// An indexing expression, `base[index]`.
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    /// A `match` over an enum value. In value position each arm yields a value (the arms unify to one
    /// type); in statement position (an expression statement) the arms run for effect.
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    /// The `?` postfix operator on a `Result` or `Option`: yields the success payload, or returns the
    /// error (`Err`/`None`) early from the enclosing function.
    Try {
        inner: Box<Expr>,
    },
    Invalid,
}

/// One `case` of a `match`: a pattern and the code it runs. The body is either a single inline
/// expression (`case Ok(v): v`, the usual form in value position) or an indented block of statements.
#[derive(Debug, Clone)]
pub struct MatchArm {
    pub pattern: MatchPattern,
    pub body: MatchArmBody,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum MatchArmBody {
    Expr(Box<Expr>),
    Block(Vec<ASTNodeContainer>),
}

/// A `match` pattern: a variant name and the names bound to its payload slots, in order. A unit
/// variant binds nothing (`case None:`); a tuple variant binds one name per slot (`case Ok(v):`).
#[derive(Debug, Clone)]
pub struct MatchPattern {
    pub variant: String,
    pub bindings: Vec<String>,
    pub span: Span,
}

impl ExprKind {
    pub fn is_const(&self) -> bool {
        match self {
            ExprKind::Bool(_) => true,
            ExprKind::Number(_) => true,
            ExprKind::String(_) => true,
            ExprKind::Float(_) => true,
            ExprKind::Int(_) => true,
            ExprKind::UInt(_) => true,
            ExprKind::Variable(var_name) => {
                // TODO
                false
            }
            ExprKind::UnaryOp { op: _, expr } => expr.kind.is_const(),
            ExprKind::BinaryOp { left, op: _, right } => {
                left.kind.is_const() && right.kind.is_const()
            }
            ExprKind::Call { .. } => false,
            ExprKind::FieldAccess { .. } => false,
            ExprKind::ArrayLit(_) => false,
            ExprKind::Index { .. } => false,
            ExprKind::Match { .. } => false,
            ExprKind::Try { .. } => false,
            Self::Invalid => false,
        }
    }

    /// Pushes constants to the left for easier constant folding
    pub fn normalized(&self) -> Self {
        match self {
            ExprKind::BinaryOp { left, op, right } => {
                // First normalize children
                let mut left = left.normalized();
                let mut right = right.normalized();

                // `+` is commutative for numbers but not for strings: `a + b` concatenates in order.
                // Reordering is a numeric constant-folding aid, so it must not touch an expression
                // that could be string concatenation. A string literal operand is the syntactic
                // signal, so leave those operands in source order.
                let involves_string = matches!(left.kind, ExprKind::String(_))
                    || matches!(right.kind, ExprKind::String(_));

                if !op.is_commutative_and_associative() || involves_string {
                    return ExprKind::BinaryOp {
                        left: Box::new(left.normalized()),
                        op: *op,
                        right: Box::new(right.normalized()),
                    };
                }

                // Push constant from right to left if possible
                if !left.kind.is_const() && right.kind.is_const() {
                    std::mem::swap(&mut left, &mut right);
                }

                // ⬅️ Look one level deeper in left: (a * x) * const → (a * const) * x
                if let ExprKind::BinaryOp {
                    left: _l2,
                    op: inner_op,
                    right: r2,
                } = &mut left.kind
                {
                    if *inner_op == *op && !r2.kind.is_const() && right.kind.is_const() {
                        std::mem::swap(r2, &mut Box::new(right.clone()));
                    }
                }

                // ➡️ Look one level deeper in right: x * (a * const) → (a * const) * x
                let right_clone = right.clone();
                if let ExprKind::BinaryOp {
                    left: l2,
                    op: inner_op,
                    right: r2,
                } = &mut right.kind
                {
                    if *inner_op == *op && !l2.kind.is_const() && r2.kind.is_const() {
                        std::mem::swap(l2, &mut Box::new(left.clone()));
                        return ExprKind::BinaryOp {
                            left: Box::new(right_clone), // now right is the folded constants
                            op: *op,
                            right: Box::new(*l2.clone()), // old left is moved
                        };
                    }
                }

                ExprKind::BinaryOp {
                    left: Box::new(left.normalized()),
                    op: *op,
                    right: Box::new(right.normalized()),
                }
            }
            _ => self.clone(),
        }
    }
}

pub enum ConstValue {}

#[derive(Debug, Clone)]
pub struct IfGroup {
    pub condition: Expr,
    pub body: Vec<ASTNodeContainer>,
    pub statement_id: usize,
}

// TODO refactor to struct variants
#[derive(Debug, Clone)]
pub enum ASTNode {
    /// `let name [: Type] [= expr]`. The optional type annotation is the declared type, used to check
    /// the initializer and as a construction hint (for example the element type of an empty `list()`).
    VarDecl(VarName, Option<IntermediateType>, Option<Expr>),
    // TODO named
    Assignment(VarName, Expr), // assignment = name = expr (we keep expr simple for now)
    // Assignment to a struct field: `object.field = value`.
    FieldAssign {
        object: Expr,
        field: String,
        value: Expr,
    },
    // An expression evaluated for its effect, such as a call: `print(x)`.
    ExprStmt(Expr),
    IfStmt {
        if_block: IfGroup,
        elif_blocks: Vec<IfGroup>,
        else_block: Option<IfGroup>,
    },
    WhileStmt {
        condition: Expr,
        body: Vec<ASTNodeContainer>,
    },
    /// `for var in iterable:` over any value whose type provides `iter`/`has_next`/`next`. Desugars
    /// during analysis to an iterator binding plus a `while`, so iteration behavior is library code.
    ForStmt {
        var: String,
        iterable: Expr,
        body: Vec<ASTNodeContainer>,
    },
    TypeDefinition { name: String, ty: IntermediateType },
    // A nominal struct: `type Name:` with an indented block of fields. Fields keep declaration
    // order, which positional construction relies on, so this is not a sorted `Object` type.
    StructDef {
        name: String,
        /// Generic type parameters, `type Box[T]:`. Empty for ordinary types. A generic type is a
        /// template, instantiated (monomorphized) per concrete type argument.
        type_params: Vec<TypeParam>,
        fields: Vec<StructField>,
        /// Protocols listed in the header, `type Circle(Shape, Drawable):`. Conformance is nominal
        /// and checked during analysis.
        conformances: Vec<ConformanceRef>,
        /// Methods written in the type body, each a `FunctionDef` with an explicit `self` first
        /// parameter. They are hoisted to mangled top-level functions during analysis.
        methods: Vec<ASTNodeContainer>,
    },
    /// A tagged-union enum: a set of named variants, each carrying an ordered tuple payload (empty
    /// for a unit variant). Each variant lowers to a struct-like layout whose descriptor id doubles
    /// as its tag. Generic enums (`enum Result[T, E]:`) are templates, monomorphized per instance.
    EnumDef {
        name: String,
        type_params: Vec<TypeParam>,
        variants: Vec<EnumVariant>,
        /// Protocols listed in the header, `enum Color(Display):`.
        conformances: Vec<ConformanceRef>,
        /// Methods written in the enum body, hoisted like struct methods.
        methods: Vec<ASTNodeContainer>,
    },
    /// A nominal protocol: a set of method signatures a type can declare conformance to.
    ProtocolDef {
        name: String,
        /// Generic type parameters, `protocol Iterator[T]:`. Empty for ordinary protocols.
        type_params: Vec<TypeParam>,
        methods: Vec<MethodSig>,
    },
    /// An `extend` block: adds methods to a type defined elsewhere, optionally declaring protocol
    /// conformance. `extend Type:` adds inherent methods; `extend Type(Protocol):` also conforms.
    ExtendDef {
        type_name: String,
        conformances: Vec<ConformanceRef>,
        methods: Vec<ASTNodeContainer>,
    },
    FunctionDef {
        name: String,
        /// Generic type parameters, `def largest[T: Ord](...)`. Empty for ordinary functions. A
        /// generic function is a template: it is instantiated (monomorphized) per concrete type
        /// argument rather than compiled directly.
        type_params: Vec<TypeParam>,
        params: Vec<Param>,
        ret: Option<IntermediateType>,
        body: Vec<ASTNodeContainer>,
        /// Metadata decorator lines above the declaration (`@intrinsic.builtin("symbol")`). Read
        /// by the compiler at declaration collection; no runtime semantics.
        decorators: Vec<Decorator>,
        /// True when the body is the `...` stub, meaning the implementation lives out of band.
        /// Valid only together with an intrinsic-binding decorator; `body` is empty when set.
        is_stub: bool,
    },
    Return(Option<Expr>),
    /// `spawn f(args)`: create a coroutine running `f` and hand it to the scheduler. The function
    /// reference resolves at compile time (no first-class functions yet), so this is a statement
    /// form the compiler lowers, not a call to a value.
    Spawn { function: String, args: Vec<Expr> },
    Continue,
    Break,
    Comment(String),
    /// `import std.http`: makes the named module's declarations available. Resolved at compile
    /// time from the embedded module registry, legal only at the top level of a file. The path
    /// keeps its dotted segments (`["std", "http"]`).
    Import { path: Vec<String> },
}

#[derive(Debug, Clone)]
pub struct StructField {
    pub name: String,
    pub ty: IntermediateType,
    pub span: Span,
}

/// A protocol reference in a type header, with optional type arguments: `Display`,
/// `Iterator[Int]`, or `Iterator[T]` inside a generic type's own header. Conformance is checked
/// against the protocol's method signatures with these arguments substituted in.
#[derive(Debug, Clone)]
pub struct ConformanceRef {
    pub name: String,
    pub args: Vec<IntermediateType>,
    pub span: Span,
}

impl ConformanceRef {
    /// The reference as written: `Display`, or `Iterator[Int]` with arguments.
    pub fn pretty(&self) -> String {
        if self.args.is_empty() {
            self.name.clone()
        } else {
            let args = self
                .args
                .iter()
                .map(|a| a.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            format!("{}[{}]", self.name, args)
        }
    }
}

/// A metadata decorator line above a declaration: `@name` or `@name(args)`, with a dotted name for
/// the compiler-reserved namespace (`@intrinsic.builtin`). Decorators carry information to the
/// compiler and have no runtime behavior; full Python-style runtime decorators would need
/// first-class functions and are a separate, future feature.
#[derive(Debug, Clone)]
pub struct Decorator {
    /// The dotted name as written, e.g. `intrinsic.builtin` or `inline`.
    pub name: String,
    pub args: Vec<DecoratorArg>,
    pub span: Span,
}

/// One decorator argument: a positional string literal, or a `key = value` pair kept as raw text.
/// The grammar accepts both so future decorators (`@intrinsic.extern("write", abi = "c")`) parse
/// without a change; each decorator validates the shapes it actually supports.
#[derive(Debug, Clone)]
pub enum DecoratorArg {
    Str(String),
    Named { key: String, value: String },
}

/// One variant of an `enum`: a name and an ordered tuple payload. An empty payload is a unit
/// variant (`None`), a non-empty one a tuple variant (`Ok(T)`, `Invalid(String)`).
#[derive(Debug, Clone)]
pub struct EnumVariant {
    pub name: String,
    pub payload: Vec<IntermediateType>,
    pub span: Span,
}

/// A method signature in a protocol body: a name, parameters (with an explicit `self`), and an
/// optional return type, with no body.
#[derive(Debug, Clone)]
pub struct MethodSig {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Option<IntermediateType>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub ty: IntermediateType,
    pub span: Span,
}

/// A generic type parameter and the protocols it is bounded by, `T: Ord` (or just `T`). Each bound
/// must be satisfied by the concrete type at every instantiation.
#[derive(Debug, Clone)]
pub struct TypeParam {
    pub name: String,
    pub bounds: Vec<String>,
    pub span: Span,
}

/// Render generic type parameters as `[T, U: Bound]`, or the empty string when there are none.
fn pretty_print_type_params(type_params: &[TypeParam]) -> String {
    if type_params.is_empty() {
        return String::new();
    }
    let inner = type_params
        .iter()
        .map(|tp| {
            if tp.bounds.is_empty() {
                tp.name.clone()
            } else {
                format!("{}: {}", tp.name, tp.bounds.join(" + "))
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{inner}]")
}

fn pretty_print_block(body: &[ASTNodeContainer], indent: usize) -> String {
    let mut main_print = body
        .iter()
        .map(|s| s.pretty(indent + 1))
        .collect::<Vec<String>>()
        .join("\n");
    main_print.push('\n');
    main_print
}

impl ASTNode {
    pub fn pretty(&self, indent: usize) -> String {
        let indentation = "    ".repeat(indent);
        match self {
            ASTNode::VarDecl(name, annotation, expr) => {
                        let ann = match annotation {
                            Some(ty) => format!(": {ty}"),
                            None => String::new(),
                        };
                        match expr {
                            Some(expr) => {
                                format!("{}let {}{} = {}", indentation, name.name, ann, expr.pretty())
                            }
                            None => format!("{}let {}{}", indentation, name.name, ann),
                        }
                    }
            ASTNode::Assignment(name, expr) => {
                        format!("{}{} = {}", indentation, name.name, expr.pretty())
                    }
            ASTNode::FieldAssign {
                object,
                field,
                value,
            } => format!(
                "{}{}.{} = {}",
                indentation,
                object.pretty(),
                field,
                value.pretty()
            ),
            ASTNode::ExprStmt(expr) => format!("{}{}", indentation, expr.pretty()),
            ASTNode::IfStmt {
                        if_block,
                        elif_blocks,
                        else_block,
                    } => {
                        let mut out = format!(
                            "{}if {}:\n{}",
                            indentation,
                            if_block.condition.pretty(),
                            pretty_print_block(&if_block.body, indent)
                        );
                        for elif in elif_blocks {
                            let prefix = format!("[{}:{}] ", elif.condition.span.line, elif.statement_id);
                            out += &format!(
                                "{}{}elif {}:\n{}",
                                prefix,
                                indentation,
                                elif.condition.pretty(),
                                pretty_print_block(&elif.body, indent)
                            );
                        }
                        if let Some(else_block) = else_block {
                            let prefix = format!(
                                "[{}:{}] ",
                                else_block.condition.span.line, else_block.statement_id,
                            );
                            out += &format!(
                                "{}{}else:\n{}",
                                prefix,
                                indentation,
                                pretty_print_block(&else_block.body, indent)
                            );
                        }
                        out
                    }
            ASTNode::WhileStmt { condition, body } => format!(
                        "{}while {}:\n{}",
                        indentation,
                        condition.pretty(),
                        pretty_print_block(body, indent)
                    ),
            ASTNode::ForStmt { var, iterable, body } => format!(
                        "{}for {} in {}:\n{}",
                        indentation,
                        var,
                        iterable.pretty(),
                        pretty_print_block(body, indent)
                    ),
            ASTNode::FunctionDef {
                name,
                type_params,
                params,
                ret,
                body,
                decorators,
                is_stub,
            } => {
                let decoration = decorators
                    .iter()
                    .map(|d| {
                        let args = if d.args.is_empty() {
                            String::new()
                        } else {
                            let rendered = d
                                .args
                                .iter()
                                .map(|a| match a {
                                    DecoratorArg::Str(s) => format!("{s:?}"),
                                    DecoratorArg::Named { key, value } => {
                                        format!("{key} = {value}")
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join(", ");
                            format!("({rendered})")
                        };
                        format!("{}@{}{}\n", indentation, d.name, args)
                    })
                    .collect::<String>();
                let generics = if type_params.is_empty() {
                    String::new()
                } else {
                    let ps = type_params
                        .iter()
                        .map(|tp| {
                            if tp.bounds.is_empty() {
                                tp.name.clone()
                            } else {
                                format!("{}: {}", tp.name, tp.bounds.join(" + "))
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("[{ps}]")
                };
                let params = params
                    .iter()
                    .map(|p| format!("{}: {}", p.name, p.ty))
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = match ret {
                    Some(t) => format!(" -> {}", t),
                    None => String::new(),
                };
                let body_text = if *is_stub {
                    format!("{}    ...\n", indentation)
                } else {
                    pretty_print_block(body, indent)
                };
                format!(
                    "{}{}def {}{}({}){}:\n{}",
                    decoration, indentation, name, generics, params, ret, body_text
                )
            }
            ASTNode::Spawn { function, args } => {
                let rendered = args.iter().map(|a| a.pretty()).collect::<Vec<_>>().join(", ");
                format!("{}spawn {}({})", indentation, function, rendered)
            }
            ASTNode::Return(Some(expr)) => format!("{}return {}", indentation, expr.pretty()),
            ASTNode::Return(None) => format!("{}return", indentation),
            ASTNode::Continue => "continue".to_string(),
            ASTNode::Break => "break".to_string(),
            ASTNode::TypeDefinition { name, ty } => format!("type {} = {}", name, ty),
            ASTNode::StructDef { name, type_params, fields, conformances, methods } => {
                let mut body = fields
                    .iter()
                    .map(|f| format!("{}    {}: {}", indentation, f.name, f.ty))
                    .collect::<Vec<_>>()
                    .join("\n");
                for m in methods {
                    body.push('\n');
                    body.push_str(&m.node.pretty(indent + 1));
                }
                let mut header = format!("{}{}", name, pretty_print_type_params(type_params));
                if !conformances.is_empty() {
                    let refs = conformances.iter().map(|c| c.pretty()).collect::<Vec<_>>();
                    header = format!("{}({})", header, refs.join(", "));
                }
                format!("{}type {}:\n{}", indentation, header, body)
            }
            ASTNode::EnumDef { name, type_params, variants, conformances, methods } => {
                let mut body = variants
                    .iter()
                    .map(|v| {
                        if v.payload.is_empty() {
                            format!("{}    {}", indentation, v.name)
                        } else {
                            let payload = v
                                .payload
                                .iter()
                                .map(|t| t.to_string())
                                .collect::<Vec<_>>()
                                .join(", ");
                            format!("{}    {}({})", indentation, v.name, payload)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                for m in methods {
                    body.push('\n');
                    body.push_str(&m.node.pretty(indent + 1));
                }
                let mut header = format!("{}{}", name, pretty_print_type_params(type_params));
                if !conformances.is_empty() {
                    let refs = conformances.iter().map(|c| c.pretty()).collect::<Vec<_>>();
                    header = format!("{}({})", header, refs.join(", "));
                }
                format!("{}enum {}:\n{}", indentation, header, body)
            }
            ASTNode::ProtocolDef { name, type_params, methods } => {
                let body = methods
                    .iter()
                    .map(|m| {
                        let params = m
                            .params
                            .iter()
                            .map(|p| p.name.clone())
                            .collect::<Vec<_>>()
                            .join(", ");
                        match &m.ret {
                            Some(ret) => format!("{}    def {}({}) -> {}", indentation, m.name, params, ret),
                            None => format!("{}    def {}({})", indentation, m.name, params),
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                format!(
                    "{}protocol {}{}:\n{}",
                    indentation,
                    name,
                    pretty_print_type_params(type_params),
                    body
                )
            }
            ASTNode::ExtendDef { type_name, conformances, methods } => {
                let mut body = String::new();
                for m in methods {
                    body.push_str(&m.node.pretty(indent + 1));
                    body.push('\n');
                }
                let header = if conformances.is_empty() {
                    type_name.clone()
                } else {
                    format!(
                        "{}({})",
                        type_name,
                        conformances.iter().map(|c| c.pretty()).collect::<Vec<_>>().join(", ")
                    )
                };
                format!("{}extend {}:\n{}", indentation, header, body)
            }
            ASTNode::Comment(comment) => format!("#{}", comment),
            ASTNode::Import { path } => format!("{}import {}", indentation, path.join(".")),
        }
    }
}

/// Identifies which source file a span's coordinates index, resolved through the compilation's
/// `SourceMap`. Lives in the span itself (not in a processing context) so provenance survives
/// code motion: hoisting, folding, and desugaring copy spans freely, and the attribution rides
/// along. Zero is the reserved unattributed id for compiler-synthesized spans, which renderers
/// must show spanless rather than mapped onto an arbitrary file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Hash)]
pub struct SourceId(pub u16);

impl SourceId {
    pub const UNATTRIBUTED: SourceId = SourceId(0);
    /// The prelude's well-known id. The prelude is lexed outside the runner (inside analysis),
    /// so its id is a documented constant, and the runner registers the prelude first so the
    /// map agrees. Module ids are allocated dynamically after these.
    pub const PRELUDE: SourceId = SourceId(1);
    /// The user program's id in a single-file compilation.
    pub const MAIN: SourceId = SourceId(2);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Span {
    pub line: usize,
    pub column: usize,
    pub start: usize, // byte offset
    pub end: usize,   // byte offset
    /// Which file the offsets index. Spans built from other spans inherit it from them.
    pub source: SourceId,
}

#[derive(Debug, Clone)]
pub struct VarName {
    name: String,
    span: Span,
}

impl VarName {
    pub fn new<S: Into<String>>(name: S, span: Span) -> Self {
        Self {
            name: name.into(),
            span,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn span(&self) -> Span {
        self.span
    }
}



#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum IntermediateEnumVariant {
    Tuple { inner: Vec<IntermediateType> },
    Struct { properties: BTreeMap<String, IntermediateType> },
    Unit,
}

impl IntermediateEnumVariant {
    pub fn try_to_processed(&self, span: Span) -> Result<ProcessedEnumVariant, CompileError> {
        Ok(match self {
            IntermediateEnumVariant::Tuple { inner } => ProcessedEnumVariant::Tuple {
                inner: inner
                    .iter()
                    .map(|v| v.try_to_processed(span))
                    .collect::<Result<Vec<ProcessedType>, CompileError>>()?,
            },
            IntermediateEnumVariant::Struct { properties } => ProcessedEnumVariant::Struct {
                properties: properties
                    .iter()
                    .map(|(k, v)| v.try_to_processed(span).map(|v| (k.clone(), v)))
                    .collect::<Result<BTreeMap<String, ProcessedType>, CompileError>>()?,
            },
            IntermediateEnumVariant::Unit => ProcessedEnumVariant::Unit,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum IntermediateType {
    Indeterminate,
    Number,
    Boolean,
    String,
    Int,
    UInt,
    Float,
    Custom { name: String },
    /// A parameterized type reference, `Box[Int]` or `Iterator[T]`. Bare type parameters stay
    /// `Custom`; only an applied reference is `Generic`. Monomorphization collapses a fully concrete
    /// `Generic` to `Custom` with a mangled name, so this variant never reaches codegen.
    Generic {
        name: String,
        args: Vec<IntermediateType>,
    },
    Array {
        inner: Box<IntermediateType>,
    },
    List {
        inner: Box<IntermediateType>,
    },
    /// A hash map `Map[K, V]`. Keys are `String` in the current implementation.
    Map {
        key: Box<IntermediateType>,
        value: Box<IntermediateType>,
    },
    /// A growable string buffer (the stride-1 growable, `plans/GROWABLE_BUFFER.md`): strings go
    /// in, one string comes out, no byte-level view in either direction.
    StrBuf,
    Object {
        properties: BTreeMap<String, IntermediateType>,
    },
    Tuple {
        inner: Vec<IntermediateType>,
    },
    Enum {
        variants: BTreeMap<String, IntermediateEnumVariant>,
    },
    Indirect {
        target: Box<IntermediateType>,
    },
    Byte,
}

impl std::fmt::Display for IntermediateType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // TODO implement all types
        match self {
            IntermediateType::Indeterminate => write!(f, "?"),
            IntermediateType::Number => write!(f, "Num"),
            IntermediateType::Boolean => write!(f, "Bool"),
            IntermediateType::String => write!(f, "Str"),
            IntermediateType::Int => write!(f, "Int"),
            IntermediateType::UInt => write!(f, "UInt"),
            IntermediateType::Float => write!(f, "Float"),
            IntermediateType::Custom { name } => write!(f, "{}", name),
            IntermediateType::Generic { name, args } => {
                write!(f, "{}[", name)?;
                for (i, arg) in args.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", arg)?;
                }
                write!(f, "]")
            }
            IntermediateType::Array { inner: _ } => write!(f, "[]"),
            IntermediateType::List { inner: _ } => write!(f, "[,]"),
            IntermediateType::Map { key, value } => write!(f, "Map[{key}, {value}]"),
            IntermediateType::StrBuf => write!(f, "StrBuf"),
            IntermediateType::Object { properties: _ } => write!(f, "{{}}"),
            IntermediateType::Tuple { inner: _ } => write!(f, "()"),
            IntermediateType::Indirect { target } => write!(f, "->{}", target),
            IntermediateType::Enum { variants: _ } => write!(f, "|"),
            IntermediateType::Byte => write!(f, "b"),
        }
    }
}

impl Default for IntermediateType {
    fn default() -> Self {
        Self::Indeterminate
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProcessedEnumVariant {
    Tuple { inner: Vec<ProcessedType> },
    Struct { properties: BTreeMap<String, ProcessedType> },
    Unit,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProcessedType {
    Boolean,
    String,
    StrBuf,
    Int,
    UInt,
    Float,
    Array {
        inner: Box<ProcessedType>,
    },
    List {
        inner: Box<ProcessedType>,
    },
    Map {
        key: Box<ProcessedType>,
        value: Box<ProcessedType>,
    },
    Object {
        properties: BTreeMap<String, ProcessedType>,
    },
    Tuple {
        inner: Vec<ProcessedType>,
    },
    Enum {
        variants: BTreeMap<String, ProcessedEnumVariant>,
    },
    Indirect {
        target: Box<ProcessedType>,
    },
    // A nominal type (struct), referenced by name. A value of this type is a heap handle.
    Custom {
        name: String,
    },
    Byte,
}

impl std::fmt::Display for ProcessedType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // TODO implement all types
        match self {
            ProcessedType::Boolean => write!(f, "Bool"),
            ProcessedType::String => write!(f, "Str"),
            ProcessedType::Int => write!(f, "Int"),
            ProcessedType::UInt => write!(f, "UInt"),
            ProcessedType::Float => write!(f, "Float"),
            ProcessedType::Array { inner: _ } => write!(f, "[]"),
            ProcessedType::List { inner: _ } => write!(f, "[,]"),
            ProcessedType::Map { key, value } => write!(f, "Map[{key}, {value}]"),
            ProcessedType::StrBuf => write!(f, "StrBuf"),
            ProcessedType::Object { properties: _ } => write!(f, "{{}}"),
            ProcessedType::Tuple { inner: _ } => write!(f, "()"),
            ProcessedType::Indirect { target } => write!(f, "->{}", target),
            ProcessedType::Enum { variants } => write!(f, "|"),
            ProcessedType::Custom { name } => write!(f, "{}", name),
            ProcessedType::Byte => write!(f, "b"),
        }
    }
}

impl IntermediateType {
    // TODO
    pub fn try_to_processed(&self, span: Span) -> Result<ProcessedType, CompileError> {
        match self {
            IntermediateType::Indeterminate => Err(CompileError::internal_compiler_error(
                        "Expected typed to be resolved at this point",
                    )),
            IntermediateType::Number => Ok(ProcessedType::Int),
            IntermediateType::Boolean => Ok(ProcessedType::Boolean),
            IntermediateType::String => Ok(ProcessedType::String),
            IntermediateType::StrBuf => Ok(ProcessedType::StrBuf),
            IntermediateType::Int => Ok(ProcessedType::Int),
            IntermediateType::UInt => Ok(ProcessedType::UInt),
            IntermediateType::Float => Ok(ProcessedType::Float),
            IntermediateType::Custom { name } => Ok(ProcessedType::Custom { name: name.clone() }),
            IntermediateType::Generic { name, .. } => Err(CompileError::internal_compiler_error(
                        format!("generic type '{name}' reached codegen without monomorphization"),
                    )),
            IntermediateType::Array { inner } => Ok(ProcessedType::Array {
                        inner: Box::new(inner.try_to_processed(span)?),
                    }),
            IntermediateType::List { inner } => Ok(ProcessedType::List {
                        inner: Box::new(inner.try_to_processed(span)?),
                    }),
            IntermediateType::Map { key, value } => Ok(ProcessedType::Map {
                        key: Box::new(key.try_to_processed(span)?),
                        value: Box::new(value.try_to_processed(span)?),
                    }),
            IntermediateType::Object { properties } => Ok(ProcessedType::Object {
                        properties: properties
                            .iter()
                            .map(|(k, v)| v.try_to_processed(span).map(|v| (k.clone(), v)))
                            .collect::<Result<BTreeMap<String, ProcessedType>, CompileError>>()?,
                    }),
            IntermediateType::Tuple { inner } => Ok(ProcessedType::Tuple {
                        inner: inner
                            .iter()
                            .map(|v| v.try_to_processed(span))
                            .collect::<Result<Vec<ProcessedType>, CompileError>>()?,
                    }),
            IntermediateType::Indirect { target } => Ok(ProcessedType::Indirect {
                        target: Box::new(target.try_to_processed(span)?),
                    }),
            IntermediateType::Enum { variants } => Ok(ProcessedType::Enum {
                        variants: variants
                            .iter()
                            .map(|(k, v)| v.try_to_processed(span).map(|o| (k.to_string(), o)))
                            .collect::<Result<BTreeMap<String, ProcessedEnumVariant>, CompileError>>()?,
                    }),
            IntermediateType::Byte => Ok(ProcessedType::Byte),
        }
    }

    // TODO adjustments so errors reference the top level type
    pub fn try_apply_type_hint(&self, other: &Self, span: Span) -> Result<Self, CompileError> {
        const CONCRETE_NUMBERS: [IntermediateType; 3] = [
            IntermediateType::Int,
            IntermediateType::UInt,
            IntermediateType::Float,
        ];
        if self == other
            || &IntermediateType::Indeterminate == self
            || self == &IntermediateType::Number && CONCRETE_NUMBERS.contains(other)
            || other == &IntermediateType::Number && CONCRETE_NUMBERS.contains(self)
        {
            return Ok(other.clone());
        }
        if other == &IntermediateType::Indeterminate {
            return Ok(self.clone());
        }
        // TODO specially handle objects if we apply type inference to create object types, merge if other superset of self
        if let (
            IntermediateType::Object { properties: p_self },
            IntermediateType::Object {
                properties: p_other,
            },
        ) = (self, other)
        {
            let keys_match = p_self.keys().zip(p_other.keys()).all(|(a, b)| a == b);
            if !keys_match {
                return Err(CompileError::type_mismatch(
                    format!("{:?}", self),
                    format!("{:?}", other),
                    span,
                ));
            }

            let new_props = p_self
                .iter()
                .zip(p_other.iter())
                .map(|((key, type_self), (_, type_other))| {
                    type_self
                        .try_apply_type_hint(type_other, span)
                        .map(|typ| (key.to_string(), typ))
                })
                .collect::<Result<BTreeMap<String, Self>, CompileError>>()?;

            return Ok(IntermediateType::Object {
                properties: new_props,
            });
        }
        if let (
            IntermediateType::Tuple { inner: inner_self },
            IntermediateType::Tuple { inner: inner_other },
        ) = (self, other)
        {
            let new_props = inner_self
                .iter()
                .zip(inner_other.iter())
                .map(|(type_self, type_other)| type_self.try_apply_type_hint(type_other, span))
                .collect::<Result<Vec<Self>, CompileError>>()?;

            return Ok(IntermediateType::Tuple { inner: new_props });
        }
        if let (
            IntermediateType::List { inner: inner_self },
            IntermediateType::List { inner: inner_other },
        ) = (self, other)
        {
            return Ok(IntermediateType::List {
                inner: Box::new(inner_self.try_apply_type_hint(inner_other, span)?),
            });
        }
        if let (
            IntermediateType::Array { inner: inner_self },
            IntermediateType::Array { inner: inner_other },
        ) = (self, other)
        {
            return Ok(IntermediateType::Array {
                inner: Box::new(inner_self.try_apply_type_hint(inner_other, span)?),
            });
        }

        // `self` is the declared or already-established type the hint is applied against, and
        // `other` the incoming one, so `self` is what was expected. These were once reversed, which
        // reported the value's type as the expected one.
        Err(CompileError::type_mismatch(
            format!("{:?}", self),
            format!("{:?}", other),
            span,
        ))
    }

    pub fn type_from_expr(expr: &Expr) -> Result<Self, CompileError> {
        match &expr.kind {
            ExprKind::Bool(_) => Ok(Self::Boolean),
            ExprKind::Number(_) => Ok(Self::Number),
            ExprKind::Float(_) => Ok(Self::Float),
            ExprKind::Int(_) => Ok(Self::Int),
            ExprKind::UInt(_) => Ok(Self::UInt),
            ExprKind::String(_) => Ok(Self::String),
            ExprKind::Variable(_) => Ok(Self::Indeterminate),
            ExprKind::UnaryOp { op: _, expr } => Self::type_from_expr(expr),
            ExprKind::BinaryOp { left, op, right } => {
                // match op {
                //     BinaryOp::Add => match (left.typ(), right.typ()) {
                //         (IntermediateType::Int, IntermediateType::Int) => Ok(IntermediateType::Int),
                //         (IntermediateType::Float, IntermediateType::Float) => Ok(IntermediateType::Float),
                //         (IntermediateType::String, IntermediateType::String) => Ok(IntermediateType::String),
                //         _ => Err(...),
                //     },
                //     ...
                // }

                if op.is_comparison() {
                    return Ok(Self::Boolean);
                }

                Self::type_from_expr(left)?
                    .try_apply_type_hint(&(Self::type_from_expr(right)?), left.span)
            }
            ExprKind::Call { .. } => Ok(Self::Indeterminate),
            ExprKind::FieldAccess { .. } => Ok(Self::Indeterminate),
            // Resolved during lowering, which sets the precise array / element type.
            ExprKind::ArrayLit(_) => Ok(Self::Indeterminate),
            ExprKind::Index { .. } => Ok(Self::Indeterminate),
            ExprKind::Match { .. } => Ok(Self::Indeterminate),
            ExprKind::Try { .. } => Ok(Self::Indeterminate),
            ExprKind::Invalid => Ok(Self::Indeterminate),
        }
    }
}