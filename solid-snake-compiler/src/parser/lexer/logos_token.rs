use crate::{
    ast::Span,
    parser::lexer::error::{LexingError, LexingErrorKind},
};
use logos::{Lexer, Logos};

#[inline(always)]
fn newline_check<'a>(lex: &mut Lexer<'a, LogosToken<'a>>) {
    if lex.extras.pending_line_inc {
        lex.extras.line += 1;
        lex.extras.pending_line_inc = false;
    }
}

/// Update the line count and the char index.
#[inline(always)]
fn newline_callback<'a>(lex: &mut Lexer<'a, LogosToken<'a>>) {
    newline_check(lex);

    // If we update it now, this newline will appear to be on next line
    lex.extras.pending_line_inc = true;

    // Compute span here (before incrementing line)
    lex.extras.column = lex.span().start - lex.extras.line_start;

    // Then update state for next line
    lex.extras.line_start = lex.span().end;
}

/// Compute the line and column position for the current word.
#[inline(always)]
fn word_callback<'a>(lex: &mut Lexer<'a, LogosToken<'a>>) {
    newline_check(lex);

    let start = lex.span().start;
    lex.extras.column = start - lex.extras.line_start;
}

/// Compute the line and column position for the current word.
#[inline(always)]
fn word_callback_str<'a>(lex: &mut Lexer<'a, LogosToken<'a>>) -> &'a str {
    word_callback(lex);

    lex.slice()
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Extras {
    pub line: usize,
    pub column: usize,
    pub line_start: usize, // byte offset of start of current line
    pub pending_line_inc: bool,
    /// Which file this lex run is over. Stamped once by `lex_with_source` and copied into every
    /// span the run produces, which is the single point where provenance enters the pipeline.
    pub source: crate::ast::SourceId,
}

#[derive(Logos, Debug, Clone, PartialEq)]
#[logos(error = LexingError)]
#[logos(extras = Extras)]
#[logos(skip r"[ \t]+")] // skip insignificant whitespace
pub enum LogosToken<'source> {
    // Comments
    // `#.*` stops at newline (logos `.` excludes `\n`); consuming to end-of-line is the
    // intended comment behavior, so opt out of the 0.16 greedy-dot lint.
    #[regex(r"#.*", word_callback_str, allow_greedy = true)]
    Comment(&'source str),

    // Literals
    #[regex(r"[0-9]+\.[0-9]+", word_callback_str)]
    Float(&'source str),

    #[regex(r"[0-9]+", word_callback_str)]
    Int(&'source str),

    #[regex(r#""([^"\\]|\\.)*""#, |lex| {
        word_callback(lex);
        let s = lex.slice();
        if s.len() >= 2 {
            Ok(&s[1..s.len()-1])
        } else {
            Err(LexingError::new(LexingErrorKind::InvalidString, Span { line: lex.extras.line, column: lex.extras.column, start: lex.span().start, end: lex.span().end, source: lex.extras.source }))
        }
    })]
    String(&'source str),
    #[regex(r#""[^"]*"#, |lex| {
        word_callback(lex);
        Result::<(), _>::Err(LexingError::new(LexingErrorKind::InvalidString, Span { line: lex.extras.line, column: lex.extras.column, start: lex.span().start, end: lex.span().end, source: lex.extras.source }))
    })]
    #[token("true")]
    True,
    #[token("false")]
    False,

    #[regex(r"[a-zA-Z_][a-zA-Z0-9_]*", word_callback_str)]
    Identifier(&'source str),

    // Keywords
    #[token("let", word_callback)]
    Let,
    #[token("if", word_callback)]
    If,
    #[token("elif", word_callback)]
    Elif,
    #[token("else", word_callback)]
    Else,
    #[token("for", word_callback)]
    For,
    #[token("in", word_callback)]
    In,
    #[token("while", word_callback)]
    While,
    #[token("break", word_callback)]
    Break,
    #[token("continue", word_callback)]
    Continue,
    #[token("def", word_callback)]
    Def,
    #[token("import", word_callback)]
    Import,
    #[token("spawn", word_callback)]
    Spawn,
    #[token("return", word_callback)]
    Return,
    #[token("type", word_callback)]
    TypeDef,
    #[token("protocol", word_callback)]
    Protocol,
    #[token("enum", word_callback)]
    EnumDef,
    #[token("match", word_callback)]
    Match,
    #[token("case", word_callback)]
    Case,
    #[token("extend", word_callback)]
    Extend,
    #[token("Int", word_callback)]
    IntType,
    #[token("UInt", word_callback)]
    UIntType,
    #[token("Bool", word_callback)]
    BoolType,
    #[token("Float", word_callback)]
    FloatType,
    #[token("String", word_callback)]
    StringType,
    #[token("Enum", word_callback)]
    Enum,
    #[token("List", word_callback)]
    List,
    #[token("Array", word_callback)]
    Array,
    #[token("Map", word_callback)]
    Map,
    #[token("Byte", word_callback)]
    ByteType,
    #[token("StrBuf", word_callback)]
    StrBufType,

    // Operators
    #[token("==", word_callback)]
    EqEq,
    #[token("!=", word_callback)]
    NotEq,
    #[token(">=", word_callback)]
    Gte,
    #[token("<=", word_callback)]
    Lte,
    #[token(">", word_callback)]
    Gt,
    #[token("<", word_callback)]
    Lt,
    #[token("=", word_callback)]
    Assign,
    #[token("+", word_callback)]
    Plus,
    #[token("-", word_callback)]
    Minus,
    #[token("*", word_callback)]
    Star,
    #[token("/", word_callback)]
    Slash,
    #[token("%", word_callback)]
    Percent,
    #[token("not", word_callback)]
    Not,
    #[token("and", word_callback)]
    And,
    #[token("or", word_callback)]
    Or,
    #[token("<<", word_callback)]
    LShift,
    #[token(">>", word_callback)]
    RShift,
    #[token("&", word_callback)]
    Ampersand,
    #[token("|", word_callback)]
    Pipe,
    #[token("->", word_callback)]
    Arrow,

    // Symbols
    #[token("(", word_callback)]
    LParen,
    #[token(")", word_callback)]
    RParen,
    #[token("[", word_callback)]
    LBracket,
    #[token("]", word_callback)]
    RBracket,
    #[token("{", word_callback)]
    LBrace,
    #[token("}", word_callback)]
    RBrace,
    #[token(":", word_callback)]
    Colon,
    #[token(",", word_callback)]
    Comma,
    #[token(".", word_callback)]
    Dot,
    /// The stub body of an intrinsic declaration (`...`), meaning the implementation lives out of
    /// band. Declared as one token so it wins over three `.` by longest match.
    #[token("...", word_callback)]
    Ellipsis,
    #[token("?", word_callback)]
    Question,
    /// Introduces a decorator line (`@intrinsic.builtin(...)`) above a declaration.
    #[token("@", word_callback)]
    At,

    // Newline and indentation
    #[token("<<INDENT>>", word_callback)]
    Indent,
    #[token("<<DEDENT>>", word_callback)]
    Dedent,
    #[token("\n", newline_callback)]
    Newline,
}
