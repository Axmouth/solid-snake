use crate::ast::{BinaryOp, Expr, Span, UnaryOp};
use crate::parser::combinator::{consume_if, expect_identifier, sep_by1};
use crate::parser::lexer::token::Token;
use crate::parser::{ParseError, ParseResult, TokenStream};

use super::ParseContext;

/// Fully iterative expression parser (two explicit stacks, shunting-yard with markers).
///
/// No recursion at all — grouping `(...)` is handled with a `LParen` marker on the operator
/// stack rather than a recursive call, so arbitrarily deep expressions parse in O(1) native
/// stack. Precedence comes from `BinaryOp::precedence()` (left-associative). Prefix unaries
/// (`-`, `not`) are operators that bind tighter than any binary op and fold right-to-left.
pub fn parse_expr(stream: &mut TokenStream<'_>, ctx: &mut ParseContext) -> ParseResult<Expr> {
    let mut operands: Vec<Expr> = Vec::new();
    let mut ops: Vec<OpEntry> = Vec::new();
    let mut expect_operand = true;

    loop {
        if expect_operand {
            // Capture the next token's classification + span without holding the peek borrow.
            let (start, span) = match stream.peek() {
                Some(t) => (operand_start(&t.node), t.span),
                None => return Err(ParseError::eof("expression")),
            };
            match start {
                OperandStart::Unary(op) => {
                    stream.next();
                    ops.push(OpEntry::Unary { op, span });
                    // still expecting an operand
                }
                OperandStart::LParen => {
                    stream.next();
                    ops.push(OpEntry::LParen { span });
                    // still expecting an operand
                }
                OperandStart::Atom => {
                    // `parse_atom` consumes the primary itself. Postfix calls bind tighter
                    // than the prefix unaries, so they attach before `apply_unaries`.
                    let atom = parse_atom(stream, ctx)?;
                    operands.push(parse_postfix(stream, ctx, atom)?);
                    apply_unaries(&mut operands, &mut ops, ctx);
                    expect_operand = false;
                }
            }
        } else {
            // Operator position: a binary operator, a closing `)`, or the end.
            if let Some((op, prec, span)) = peek_binary_op(stream) {
                stream.next();
                // Left-associative: collapse operators of >= precedence, but never past a
                // `(` marker.
                while matches!(ops.last(), Some(OpEntry::Binary { prec: top, .. }) if *top >= prec) {
                    fold_binary(&mut operands, &mut ops, ctx);
                }
                ops.push(OpEntry::Binary { op, prec, span });
                expect_operand = true;
            } else {
                // A `)` closes a group only if this expression opened one. Otherwise it
                // belongs to an enclosing context, such as a call argument list, so stop and
                // leave it for the caller.
                let has_group = ops.iter().any(|e| matches!(e, OpEntry::LParen { .. }));
                let rparen_span = match stream.peek() {
                    Some(t) if has_group && t.node == Token::RParen => t.span,
                    _ => break,
                };
                stream.next();
                close_group(&mut operands, &mut ops, ctx, rparen_span)?;
                apply_unaries(&mut operands, &mut ops, ctx);
            }
        }
    }

    // Drain remaining operators. A leftover `(` marker means an unclosed group.
    while let Some(top) = ops.last() {
        match top {
            OpEntry::Binary { .. } => fold_binary(&mut operands, &mut ops, ctx),
            OpEntry::Unary { .. } => fold_unary(&mut operands, &mut ops, ctx),
            OpEntry::LParen { span } => {
                return Err(ParseError::new(
                    *span,
                    "Expected ')' after parenthesized expression",
                ));
            }
        }
    }

    Ok(operands
        .pop()
        .expect("expression parser left no operand on the stack"))
}

/// Operator-stack entry: a binary op, a prefix unary op, or a `(` grouping marker.
enum OpEntry {
    Binary { op: BinaryOp, prec: u8, span: Span },
    Unary { op: UnaryOp, span: Span },
    LParen { span: Span },
}

/// What a token in operand position starts.
enum OperandStart {
    Unary(UnaryOp),
    LParen,
    Atom,
}

#[inline]
fn operand_start(node: &Token) -> OperandStart {
    match node {
        Token::Minus => OperandStart::Unary(UnaryOp::Neg),
        Token::Not => OperandStart::Unary(UnaryOp::Not),
        Token::LParen => OperandStart::LParen,
        _ => OperandStart::Atom,
    }
}

/// Fold operators down to (and consuming) the nearest `(` marker. Errors if there is none
/// (an unmatched `)`).
fn close_group(
    operands: &mut Vec<Expr>,
    ops: &mut Vec<OpEntry>,
    ctx: &ParseContext,
    rparen_span: Span,
) -> ParseResult<()> {
    loop {
        match ops.last() {
            Some(OpEntry::Binary { .. }) => fold_binary(operands, ops, ctx),
            Some(OpEntry::Unary { .. }) => fold_unary(operands, ops, ctx),
            Some(OpEntry::LParen { .. }) => {
                ops.pop();
                return Ok(());
            }
            None => {
                return Err(ParseError::new(
                    rparen_span,
                    "Unexpected ')' with no matching '('",
                ));
            }
        }
    }
}

/// Fold any prefix unary operators sitting on top of the stack into the latest operand
/// (right-to-left, so `not -x` => `not (-x)`).
fn apply_unaries(operands: &mut Vec<Expr>, ops: &mut Vec<OpEntry>, ctx: &ParseContext) {
    while matches!(ops.last(), Some(OpEntry::Unary { .. })) {
        fold_unary(operands, ops, ctx);
    }
}

fn fold_binary(operands: &mut Vec<Expr>, ops: &mut Vec<OpEntry>, ctx: &ParseContext) {
    let OpEntry::Binary { op, .. } = ops.pop().expect("fold_binary: empty op stack") else {
        unreachable!("fold_binary called with non-binary on top");
    };
    let right = operands.pop().expect("fold_binary: missing right operand");
    let left = operands.pop().expect("fold_binary: missing left operand");
    let span = Span {
        start: left.span.start,
        end: right.span.end,
        ..left.span
    };
    operands.push(Expr::bin_op(left, right, op, span, ctx.statement_id));
}

fn fold_unary(operands: &mut Vec<Expr>, ops: &mut Vec<OpEntry>, ctx: &ParseContext) {
    let OpEntry::Unary { op, span: op_span } = ops.pop().expect("fold_unary: empty op stack")
    else {
        unreachable!("fold_unary called with non-unary on top");
    };
    let expr = operands.pop().expect("fold_unary: missing operand");
    let span = Span {
        start: op_span.start,
        end: expr.span.end,
        ..op_span
    };
    operands.push(Expr::un_op(expr, op, span, ctx.statement_id));
}

/// Peek the next binary operator without consuming. `None` for non-operators and for
/// operators without an expression precedence (shift/bitwise — not yet wired in).
#[inline]
fn peek_binary_op(stream: &TokenStream<'_>) -> Option<(BinaryOp, u8, Span)> {
    let tok = stream.peek()?;
    let op = BinaryOp::from_token(&tok.node)?;
    let prec = op.precedence()?;
    Some((op, prec, tok.span))
}

/// Attach trailing postfix operators to a primary. Currently only call syntax
/// `expr(args)`. Index and member access will extend this loop.
fn parse_postfix(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
    mut expr: Expr,
) -> ParseResult<Expr> {
    loop {
        match stream.peek().map(|t| t.node) {
            Some(Token::LParen) => {
                stream.expect(&Token::LParen)?;

                let (args, close_span) = if let Some(close) = consume_if(stream, &Token::RParen) {
                    (Vec::new(), close)
                } else {
                    let args = sep_by1(&Token::Comma, parse_expr, stream, ctx)?;
                    let close = stream.expect(&Token::RParen)?;
                    (args, close)
                };

                let span = Span {
                    start: expr.span.start,
                    end: close_span.end,
                    ..expr.span
                };
                expr = Expr::call(expr, args, span, ctx.statement_id);
            }
            Some(Token::Dot) => {
                stream.expect(&Token::Dot)?;
                let (field, field_span) = expect_identifier(stream, "field name")?;
                let span = Span {
                    start: expr.span.start,
                    end: field_span.end,
                    ..expr.span
                };
                expr = Expr::field_access(expr, field, span, ctx.statement_id);
            }
            Some(Token::LBracket) => {
                stream.expect(&Token::LBracket)?;
                let index = parse_expr(stream, ctx)?;
                let close = stream.expect(&Token::RBracket)?;
                let span = Span {
                    start: expr.span.start,
                    end: close.end,
                    ..expr.span
                };
                expr = Expr::index(expr, index, span, ctx.statement_id);
            }
            Some(Token::Question) => {
                let q = stream.expect(&Token::Question)?;
                let span = Span {
                    start: expr.span.start,
                    end: q.end,
                    ..expr.span
                };
                expr = Expr::try_expr(expr, span, ctx.statement_id);
            }
            _ => break,
        }
    }

    Ok(expr)
}

/// A primary atom: literal or identifier. Grouping is handled by the marker loop, so this
/// never recurses.
#[inline]
fn parse_atom(stream: &mut TokenStream<'_>, ctx: &mut ParseContext) -> ParseResult<Expr> {
    let tok = stream.next().ok_or_else(|| ParseError::eof("expression"))?;
    let span = tok.span;
    let id = ctx.statement_id;

    match &tok.node {
        Token::Int(val) => Ok(Expr::int(val.parse().unwrap_or(0), span, id)),
        Token::Float(val) => Ok(Expr::float(val.parse().unwrap_or(0.0), span, id)),
        Token::Bool(val) => Ok(Expr::bool(*val, span, id)),
        Token::String(s) => Ok(Expr::string(decode_string_escapes(s), span, id)),
        Token::Identifier(name) => Ok(Expr::variable(name.to_string(), span, id)),
        Token::Match => super::statement::parse_match_expr(stream, ctx, span, id),
        Token::LBracket => {
            // An array literal: `[]` or `[expr, expr, ...]`. The opening bracket is already consumed.
            let (elements, end) = if let Some(close) = consume_if(stream, &Token::RBracket) {
                (Vec::new(), close.end)
            } else {
                let els = sep_by1(&Token::Comma, parse_expr, stream, ctx)?;
                let close = stream.expect(&Token::RBracket)?;
                (els, close.end)
            };
            let span = Span {
                start: span.start,
                end,
                ..span
            };
            Ok(Expr::array_lit(elements, span, id))
        }
        _ => Err(ParseError::unexpected(&tok, "primary expression")),
    }
}

/// Decode the escape sequences a string literal supports: \n, \r, \t, \0, \\, and \".
/// An unknown escape keeps the backslash and the character as written, so nothing silently
/// disappears. The lexer already guarantees a backslash is always followed by a character.
fn decode_string_escapes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}
