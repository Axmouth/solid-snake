pub mod combinator;
pub mod error;
pub mod expression;
pub mod lexer;
pub mod statement;
pub mod typing;

use std::fmt;

use crate::ast::Span;
use crate::error_reporting::{CompileError, CompileErrorList};
use crate::parser::error::ParseError;
use crate::parser::lexer::token::{Spanned, Token};

pub type ParseResult<T> = Result<T, ParseError>;

/// Maximum syntactic nesting depth (blocks, grouped expressions). Generous, but set far
/// below the platform stack limit so deeply nested input fails as a clean diagnostic
/// instead of overflowing the stack. Documented as a stable, cross-platform language
/// limit — treat changes as a spec change.
pub const MAX_NESTING_DEPTH: usize = 1024;

pub struct ParseContext {
    pub errors: Vec<ParseError>,
    pub statement_id: usize,
    pub depth: usize,
}

impl ParseContext {
    pub fn new() -> Self {
        Self {
            errors: Vec::new(),
            statement_id: 0,
            depth: 0,
        }
    }

    /// Run `body` one nesting level deeper, enforcing `MAX_NESTING_DEPTH`. The depth is
    /// always restored afterward, including on an early `?` return inside `body`.
    pub fn nested<T>(
        &mut self,
        span: Span,
        body: impl FnOnce(&mut ParseContext) -> ParseResult<T>,
    ) -> ParseResult<T> {
        if self.depth + 1 > MAX_NESTING_DEPTH {
            return Err(ParseError::new(
                span,
                "nesting too deep (exceeds MAX_NESTING_DEPTH)",
            ));
        }
        self.depth += 1;
        let result = body(self);
        self.depth -= 1;
        result
    }

    pub fn next_id(&mut self) -> usize {
        let id = self.statement_id;
        self.statement_id += 1;
        id
    }

    pub fn to_compile_errors(self) -> CompileErrorList {
        self.errors
            .into_iter()
            .map(|e| CompileError::syntax_error(e.message, e.span))
            .collect()
    }

    pub fn record(&mut self, err: ParseError) {
        self.errors.push(err);
    }

    pub fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }
}

pub struct TokenStream<'a> {
    tokens: Vec<Spanned<Token<'a>>>,
    pos: usize,
}

impl<'a> TokenStream<'a> {
    pub fn new(tokens: Vec<Spanned<Token<'a>>>) -> Self {
        Self { tokens, pos: 0 }
    }

    pub fn reset(&mut self) {
        self.pos = 0;
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct StreamError {
    pub kind: StreamErrorKind,
    pub span: Span,
}

impl StreamError {
    pub fn new(kind: StreamErrorKind, span: Span) -> Self {
        Self { kind, span }
    }

    pub fn with_span(mut self, span: Span) -> Self {
        self.span = span;
        self
    }

    pub fn span(&self) -> Span {
        self.span
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum StreamErrorKind {
    UnexpectedToken {
        expected: String,
        found: String,
    },
    #[default]
    Eof,
}

impl fmt::Display for StreamErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StreamErrorKind::UnexpectedToken { expected, found } => {
                write!(
                    f,
                    "Unexpected token: expected {}, found {}",
                    expected, found
                )
            }
            StreamErrorKind::Eof => write!(f, "Unexpected end of file"),
        }
    }
}

impl TokenStream<'_> {
    #[inline(always)]
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<Spanned<Token>> {
        self.skip_comment();
        let tok = self.tokens.get(self.pos);
        self.pos += 1;
        tok.copied()
    }

    #[inline(always)]
    pub fn skip_comment(&mut self) -> bool {
        if let Some(Spanned {
            node: Token::Comment(..),
            ..
        }) = self.tokens.get(self.pos)
        {
            self.pos += 1;
            return true;
        }

        false
    }

    /// Step over whole comment lines (a comment token and its terminating newline). Comment lines
    /// between a block header and the block's first statement sit before the `Indent` token,
    /// because the preprocessor measures indentation from the first code line. Anything expecting
    /// an `Indent` next must skip them, and there may be several in a row.
    pub fn skip_comment_lines(&mut self) {
        while let (Some(a), Some(b)) = (self.tokens.get(self.pos), self.tokens.get(self.pos + 1)) {
            if matches!(a.node, Token::Comment(..)) && b.node == Token::Newline {
                self.pos += 2;
            } else {
                break;
            }
        }
    }

    pub fn skip_ws(&mut self) {
        while let Some(tok) = self.peek() {
            match tok.node {
                Token::Newline | Token::Comment(_) => {
                    self.next();
                }
                _ => break,
            }
        }
    }

    #[inline(always)]
    pub fn peek(&self) -> Option<Spanned<Token>> {
        let mut offset = 0;
        if let Some(Spanned {
            node: Token::Comment(..),
            ..
        }) = self.tokens.get(self.pos)
        {
            offset += 1;
        }
        self.tokens.get(self.pos + offset).copied()
    }

    #[inline(always)]
    pub fn expect(&mut self, expected: &Token) -> Result<Span, StreamError> {
        self.skip_comment();
        if let Some(tok) = self.tokens.get(self.pos) {
            if tok.node == *expected {
                self.pos += 1;
                Ok(tok.span)
            } else {
                Err(StreamError::new(
                    StreamErrorKind::UnexpectedToken {
                        expected: expected.err_display().to_string(),
                        found: tok.node.err_display().to_string(),
                    },
                    tok.span,
                ))
            }
        } else {
            let span = self.tokens.last().map(|t| t.span).unwrap_or_default();
            Err(StreamError::new(StreamErrorKind::Eof, span))
        }
    }

    /// Whether the last consumed token closed an indented block. A statement whose trailing
    /// expression is block-shaped (a `match` with indented arms) ends by consuming the block's
    /// `Dedent`, leaving no newline for a statement-boundary check to find, so the boundary is
    /// the dedent itself.
    pub fn prev_was_dedent(&self) -> bool {
        self.pos > 0
            && matches!(
                self.tokens.get(self.pos - 1),
                Some(Spanned {
                    node: Token::Dedent,
                    ..
                })
            )
    }

    pub fn save(&self) -> usize {
        self.pos
    }

    pub fn restore(&mut self, pos: usize) {
        self.pos = pos;
    }

    #[inline(always)]
    pub fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }
}

#[cfg(test)]
mod tests {
    use crate::assert_text_eq;
    use crate::parser::{lexer::error::LexingError, *};
    use crate::{
        parser::{lexer::lex, statement::parse_program},
        preprocessor::preprocess_indentation,
    };

    fn parse_and_pretty(input: &str) -> (String, CompileErrorList) {
        let preprocessed = preprocess_indentation(input).unwrap();
        eprintln!("{}", preprocessed.transformed);
        let lexed: Vec<Result<Spanned<Token>, LexingError>> = lex(&preprocessed.transformed);
        let (tokens, lex_errors): (Vec<_>, Vec<_>) = lexed.into_iter().partition(Result::is_ok);

        let tokens: Vec<Spanned<Token>> = tokens.into_iter().map(Result::unwrap).collect();
        eprintln!(
            "{:?}",
            tokens.iter().map(|t| (&t.node, t.span)).collect::<Vec<_>>()
        );
        let mut errors = CompileErrorList::new();
        for err in lex_errors.into_iter().map(Result::unwrap_err) {
            errors.push_error(err.to_compile_error());
        }

        let mut stream = TokenStream::new(tokens);
        let (ast, parse_errors) = parse_program(&mut stream);
        errors.extend(parse_errors);

        let output = ast
            .iter()
            .map(|n| n.pretty(0))
            .collect::<Vec<_>>()
            .join("\n");

        (output, errors)
    }

    fn error_messages(input: &str) -> Vec<String> {
        let (_out, errors) = parse_and_pretty(input);
        errors
            .err_iter()
            .map(crate::runner::plain_message)
            .collect()
    }

    #[test]
    fn for_without_in_reports_clear_error() {
        let msgs = error_messages("for i range(5):\n    print(i)\n");
        assert!(
            msgs.iter().any(|m| m.contains("'in'")),
            "expected an error naming 'in', got: {msgs:?}"
        );
    }

    #[test]
    fn for_without_colon_reports_clear_error() {
        let msgs = error_messages("for i in range(5)\n    print(i)\n");
        assert!(
            msgs.iter().any(|m| m.contains("':'")),
            "expected an error naming ':', got: {msgs:?}"
        );
    }

    #[test]
    fn protocol_without_colon_reports_error() {
        let msgs = error_messages("protocol P\n    def a(self) -> Int\n");
        assert!(!msgs.is_empty(), "expected a parse error for a protocol with no body");
    }

    #[test]
    fn malformed_generic_params_report_error() {
        let msgs = error_messages("def f[T(x: T) -> T:\n    return x\n");
        assert!(!msgs.is_empty(), "expected a parse error for malformed generic params");
    }

    #[test]
    fn valid_for_loop_parses_cleanly() {
        let (_out, errors) = parse_and_pretty("for i in range(5):\n    print(i)\n");
        assert!(!errors.is_fatal(), "unexpected errors: {errors:?}");
    }

    #[test]
    fn parses_struct_declaration() {
        let preprocessed =
            preprocess_indentation("type Point:\n    x: Int\n    y: Int\n").unwrap();
        let tokens: Vec<Spanned<Token>> = lex(&preprocessed.transformed)
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let mut stream = TokenStream::new(tokens);
        let (ast, errors) = parse_program(&mut stream);

        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert_eq!(ast.len(), 1);
        match &ast[0].node {
            crate::ast::ASTNode::StructDef { name, fields, .. } => {
                assert_eq!(name, "Point");
                // Declaration order is preserved.
                assert_eq!(fields.len(), 2);
                assert_eq!(fields[0].name, "x");
                assert_eq!(fields[0].ty, crate::ast::IntermediateType::Int);
                assert_eq!(fields[1].name, "y");
                assert_eq!(fields[1].ty, crate::ast::IntermediateType::Int);
            }
            other => panic!("expected a StructDef, got {other:?}"),
        }
    }

    #[test]
    fn test_simple_var_decl() {
        let input = "let x = 42\n";
        let (actual, errors) = parse_and_pretty(input);

        assert!(errors.is_empty(), "Unexpected errors: {:?}", errors);

        let expected = "[0:0] let x = 42";

        assert_text_eq!(actual.trim(), expected.trim());
    }

    #[test]
    fn deep_grouping_is_iterative_no_overflow() {
        // Marker-based grouping is recursion-free: arbitrarily deep balanced parens parse
        // cleanly without overflowing the stack, even on the small default test thread.
        let depth = 50_000;
        let input = format!("let x = {}1{}\n", "(".repeat(depth), ")".repeat(depth));
        let (out, errors) = parse_and_pretty(&input);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(out.contains("let x = 1"), "got: {out}");
    }

    #[test]
    fn parse_call_expressions() {
        let (out, errors) = parse_and_pretty("let y = f(1, 2)\n");
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(out.contains("f(1, 2)"), "got: {out}");

        let (out, errors) = parse_and_pretty("let y = g()\n");
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(out.contains("g()"), "got: {out}");

        let (out, errors) = parse_and_pretty("let y = h(f(1), 2)\n");
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(out.contains("h(f(1), 2)"), "got: {out}");
    }

    #[test]
    fn parse_fn_definition() {
        let input = "def add(a: Int, b: Int) -> Int:\n    let c = a\n";
        let (out, errors) = parse_and_pretty(input);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(
            out.contains("def add(a: Int, b: Int) -> Int:"),
            "got: {out}"
        );

        let (out, errors) = parse_and_pretty("def greet():\n    let x = 1\n");
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(out.contains("def greet():"), "got: {out}");
    }

    #[test]
    fn parse_decorated_intrinsic_stub() {
        let input = "@intrinsic.builtin(\"status\")\ndef __status() -> Int:\n    ...\n";
        let (out, errors) = parse_and_pretty(input);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(out.contains("@intrinsic.builtin(\"status\")"), "got: {out}");
        assert!(out.contains("def __status() -> Int:"), "got: {out}");
        assert!(out.contains("..."), "got: {out}");

        // A bare decorator with no arguments and no parens parses too.
        let (out, errors) = parse_and_pretty("@intrinsic.builtin\ndef read_line() -> String:\n    ...\n");
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(out.contains("@intrinsic.builtin\n"), "got: {out}");
    }

    #[test]
    fn decorator_without_declaration_errors() {
        let (_, errors) = parse_and_pretty("@intrinsic.builtin\nlet x = 1\n");
        assert!(!errors.is_empty(), "expected an error for a decorator with no declaration");
    }

    #[test]
    fn parse_return_statement() {
        let (out, errors) = parse_and_pretty("def f() -> Int:\n    return 1\n");
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(out.contains("return 1"), "got: {out}");

        let (out, errors) = parse_and_pretty("def f():\n    return\n");
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert!(out.contains("return"), "got: {out}");
    }

    #[test]
    fn unclosed_group_reports_error() {
        let (_out, errors) = parse_and_pretty("let x = (1 + 2\n");
        assert!(!errors.is_empty(), "expected an unclosed-group diagnostic");
    }

    #[test]
    fn test_if_stmt() {
        let input = r#"
if true:
    let x = 1
else:
    let x = 2
"#;
        let (pretty, errors) = parse_and_pretty(input);
        eprintln!("{:?}", errors);
        assert!(errors.is_empty());

        let expected = r#"
[1:0] if true:
[2:2]     let x = 1
[3:3] else:
[4:4]     let x = 2
"#;

        assert_text_eq!(pretty.trim(), expected.trim());
    }
}
