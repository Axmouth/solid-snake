use crate::ast::{BinaryOp, Expr, Span, UnaryOp};
use crate::parser::lexer::token::Token;
use crate::parser::{ParseError, ParseResult, TokenStream};

use super::ParseContext;

/// Iterative expression parser (two-stack / shunting-yard) driven by
/// `BinaryOp::precedence()`. Replaces the per-precedence function chain: adding an
/// operator is now a precedence-table entry, not a new function. Left-associative.
///
/// Operands and operators accumulate on explicit stacks; before pushing a new operator
/// we fold any operators of equal-or-higher precedence (left-assoc), then fold the
/// remainder at the end. Grouping (`(...)`) is still handled recursively in
/// `parse_primary` (a later step makes it marker-based for full recursion-freedom).
pub fn parse_expr(stream: &mut TokenStream<'_>, ctx: &mut ParseContext) -> ParseResult<Expr> {
    let mut operands: Vec<Expr> = Vec::new();
    let mut ops: Vec<(BinaryOp, u8, Span)> = Vec::new();

    operands.push(parse_operand(stream, ctx)?);

    while let Some((op, prec, op_span)) = peek_binary_op(stream) {
        stream.next(); // consume operator

        // Left-associative: collapse operators already on the stack that bind at least
        // as tightly as the incoming one.
        while ops.last().is_some_and(|&(_, top_prec, _)| top_prec >= prec) {
            fold(&mut operands, &mut ops, ctx);
        }
        ops.push((op, prec, op_span));

        // Right-hand operand, with the same error recovery as before: record the error
        // and substitute an invalid node so parsing can continue.
        let rhs = match parse_operand(stream, ctx) {
            Ok(expr) => expr,
            Err(err) => {
                ctx.record(err);
                Expr::invalid(op_span, ctx.statement_id)
            }
        };
        operands.push(rhs);
    }

    while !ops.is_empty() {
        fold(&mut operands, &mut ops, ctx);
    }

    // Invariant: exactly one operand remains (one initial operand + one per operator,
    // each fold consuming one operator and one operand).
    Ok(operands
        .pop()
        .expect("expression parser left no operand on the stack"))
}

/// Pop one operator and its two operands, push the combined binary node.
#[inline]
fn fold(operands: &mut Vec<Expr>, ops: &mut Vec<(BinaryOp, u8, Span)>, ctx: &mut ParseContext) {
    let (op, _, _) = ops.pop().expect("fold called with empty operator stack");
    let right = operands.pop().expect("fold: missing right operand");
    let left = operands.pop().expect("fold: missing left operand");
    let span = Span {
        start: left.span.start,
        end: right.span.end,
        ..left.span
    };
    operands.push(Expr::bin_op(left, right, op, span, ctx.statement_id));
}

/// Peek the next binary operator without consuming it. Returns `None` for non-operators
/// and for operators without an expression precedence (shift/bitwise — not yet wired in).
#[inline]
fn peek_binary_op(stream: &TokenStream<'_>) -> Option<(BinaryOp, u8, Span)> {
    let tok = stream.peek()?;
    let op = BinaryOp::from_token(&tok.node)?;
    let prec = op.precedence()?;
    Some((op, prec, tok.span))
}

/// A single operand: zero or more prefix unary operators applied to a primary.
/// Unaries bind tighter than any binary operator and stack right-to-left
/// (`not -x` => `not (-x)`).
fn parse_operand(stream: &mut TokenStream<'_>, ctx: &mut ParseContext) -> ParseResult<Expr> {
    let mut prefix: Vec<(UnaryOp, Span)> = Vec::new();
    while let Some(tok) = stream.peek() {
        let op = match tok.node {
            Token::Minus => UnaryOp::Neg,
            Token::Not => UnaryOp::Not,
            _ => break,
        };
        prefix.push((op, tok.span));
        stream.next(); // consume unary op
    }

    let mut expr = parse_primary(stream, ctx)?;

    for (op, op_span) in prefix.into_iter().rev() {
        let span = Span {
            start: op_span.start,
            end: expr.span.end,
            ..op_span
        };
        expr = Expr::un_op(expr, op, span, ctx.statement_id);
    }

    Ok(expr)
}

#[inline]
fn parse_primary(stream: &mut TokenStream<'_>, ctx: &mut ParseContext) -> ParseResult<Expr> {
    let tok = stream.next().ok_or_else(|| ParseError::eof("expression"))?;

    let span = tok.span;
    let id = ctx.statement_id;

    match &tok.node {
        Token::Int(val) => Ok(Expr::int(val.parse().unwrap_or(0), span, id)),
        Token::Float(val) => Ok(Expr::float(val.parse().unwrap_or(0.0), span, id)),
        Token::Bool(val) => Ok(Expr::bool(*val, span, id)),
        Token::String(s) => Ok(Expr::string(s.to_string(), span, id)),
        Token::Identifier(name) => Ok(Expr::variable(name.to_string(), span, id)),
        // Guard grouping-recursion depth (parse_primary -> parse_expr on `(`).
        Token::LParen => ctx.nested(span, |ctx| {
            let expr = parse_expr(stream, ctx)?;
            stream.expect(&Token::RParen).map_err(|_| {
                ParseError::new(span, "Expected ')' after parenthesized expression")
            })?;
            Ok(expr)
        }),
        _ => Err(ParseError::unexpected(&tok, "primary expression")),
    }
}
