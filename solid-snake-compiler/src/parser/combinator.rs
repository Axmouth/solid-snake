//! Small, composable parsing helpers — **non-self, non-instance free functions**.
//!
//! Every combinator is stateless: all state lives in the `&mut TokenStream` and
//! `&mut ParseContext` passed in. Sub-parsers are taken as plain `impl Fn`/`FnMut`, so
//! functions compose directly without trait objects or boxing. Eager: each combinator
//! runs immediately rather than returning a deferred parser value.

use crate::ast::Span;
use crate::parser::lexer::token::Token;
use crate::parser::{ParseContext, ParseError, ParseResult, TokenStream};

/// Consume the next token iff it equals `token`; return its span if consumed.
/// Lookahead-based (no backtracking) — prefer this over `optional` for single-token checks.
pub fn consume_if(stream: &mut TokenStream<'_>, token: &Token) -> Option<Span> {
    // Extract the span before `next()` so the immutable `peek` borrow is released first.
    let span = match stream.peek() {
        Some(t) if t.node == *token => t.span,
        _ => return None,
    };
    stream.next();
    Some(span)
}

/// Require an identifier next; return its name and span. `what` names the construct for
/// the end-of-input error (e.g. "variable name", "type name").
pub fn expect_identifier(stream: &mut TokenStream<'_>, what: &str) -> ParseResult<(String, Span)> {
    let tok = stream.next().ok_or_else(|| ParseError::eof(what))?;
    match &tok.node {
        Token::Identifier(name) => Ok((name.to_string(), tok.span)),
        _ => Err(ParseError::unexpected(&tok, "identifier")),
    }
}

/// Run `inner` between `open` and `close` tokens.
pub fn delimited<'a, T>(
    open: &Token,
    close: &Token,
    inner: impl FnOnce(&mut TokenStream<'a>, &mut ParseContext) -> ParseResult<T>,
    stream: &mut TokenStream<'a>,
    ctx: &mut ParseContext,
) -> ParseResult<T> {
    stream.expect(open)?;
    let value = inner(stream, ctx)?;
    stream.expect(close)?;
    Ok(value)
}

/// Try `p`; on failure, restore the stream position and yield `None` (backtracking).
/// Use only for genuinely ambiguous prefixes; prefer `consume_if` for single tokens.
pub fn optional<'a, T>(
    p: impl FnOnce(&mut TokenStream<'a>, &mut ParseContext) -> ParseResult<T>,
    stream: &mut TokenStream<'a>,
    ctx: &mut ParseContext,
) -> Option<T> {
    let mark = stream.save();
    match p(stream, ctx) {
        Ok(value) => Some(value),
        Err(_) => {
            stream.restore(mark);
            None
        }
    }
}

/// One or more `item`s separated by `sep` (no trailing separator).
pub fn sep_by1<'a, T>(
    sep: &Token,
    mut item: impl FnMut(&mut TokenStream<'a>, &mut ParseContext) -> ParseResult<T>,
    stream: &mut TokenStream<'a>,
    ctx: &mut ParseContext,
) -> ParseResult<Vec<T>> {
    let mut out = vec![item(stream, ctx)?];
    while consume_if(stream, sep).is_some() {
        out.push(item(stream, ctx)?);
    }
    Ok(out)
}

/// Repeat `item` until `end` is seen (consuming `end`). Each `item` runs to completion.
pub fn many_until<'a, T>(
    end: &Token,
    mut item: impl FnMut(&mut TokenStream<'a>, &mut ParseContext) -> ParseResult<T>,
    stream: &mut TokenStream<'a>,
    ctx: &mut ParseContext,
) -> ParseResult<Vec<T>> {
    let mut out = Vec::new();
    loop {
        if consume_if(stream, end).is_some() {
            break;
        }
        if stream.at_end() {
            return Err(ParseError::eof("closing token"));
        }
        out.push(item(stream, ctx)?);
    }
    Ok(out)
}
