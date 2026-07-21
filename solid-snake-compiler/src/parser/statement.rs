use crate::ast::{
    ASTNode, ASTNodeContainer, ConformanceRef, Decorator, DecoratorArg, EnumVariant, Expr,
    ExprKind, IfGroup, IntermediateType, MatchArm,
    MatchArmBody, MatchPattern, MethodSig, Param, Span, StructField, TypeParam, VarName,
};
use crate::error_reporting::CompileErrorList;
use crate::parser::combinator::{consume_if, expect_identifier};
use crate::parser::expression::parse_expr;
use crate::parser::lexer::token::{Spanned, Token};
use crate::parser::{ParseContext, ParseError, ParseResult, TokenStream};

use super::typing::parse_type;

pub fn parse_program(stream: &mut TokenStream<'_>) -> (Vec<ASTNodeContainer>, CompileErrorList) {
    let mut ctx = ParseContext::new();

    let mut nodes = Vec::new();

    while !stream.at_end() {
        match parse_statement(stream, &mut ctx) {
            Ok(Some(node)) => nodes.push(node),
            Ok(None) => {}
            Err(err) => {
                ctx.record(err);
                // Recover to the next statement boundary so one mistake does not cascade into a
                // string of misleading follow-on errors. Skip to (and past) the next newline.
                while let Some(tok) = stream.peek() {
                    if tok.node == Token::Newline {
                        stream.next();
                        break;
                    }
                    stream.next();
                }
            }
        }
    }

    (nodes, ctx.to_compile_errors())
}

// TODO use a stack to avoid recursion
fn parse_statement(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> Result<Option<ASTNodeContainer>, ParseError> {
    match stream.peek() {
        Some(tok) => match tok.node {
            Token::Newline => {
                stream.next();
                Ok(None)
            }
            Token::Let => parse_var_decl(stream, ctx).map(Some),
            Token::Identifier(_) => parse_expr_or_assignment(stream, ctx).map(Some),
            // A `match` used as a statement runs its arms for effect (an expression statement).
            Token::Match => parse_expr_or_assignment(stream, ctx).map(Some),
            // A statement may also be a bare expression that does not begin with an identifier: a
            // literal, a parenthesized or negated expression, an array, or a `not`. These reach
            // `parse_expr_or_assignment`, which rejects a literal on the left of `=` there. This is
            // what lets a block match-arm's value expression start with a literal, for example
            // `case Ok(n): "got " + str(n)`.
            Token::Int(_)
            | Token::Float(_)
            | Token::String(_)
            | Token::Bool(_)
            | Token::LParen
            | Token::LBracket
            | Token::Minus
            | Token::Not => parse_expr_or_assignment(stream, ctx).map(Some),
            Token::If => parse_if_stmt(stream, ctx).map(Some),
            Token::While => parse_while_stmt(stream, ctx).map(Some),
            Token::For => parse_for_stmt(stream, ctx).map(Some),
            Token::Break => {
                let span = stream.expect(&Token::Break)?;
                if !stream.at_end() {
                    stream.expect(&Token::Newline)?; // enforce end of statement
                }
                Ok(Some(ASTNodeContainer {
                    node: ASTNode::Break,
                    span,
                    statement_id: ctx.next_id(),
                }))
            }
            Token::Continue => {
                let span = stream.expect(&Token::Continue)?;
                if !stream.at_end() {
                    stream.expect(&Token::Newline)?; // enforce end of statement
                }
                Ok(Some(ASTNodeContainer {
                    node: ASTNode::Continue,
                    span,
                    statement_id: ctx.next_id(),
                }))
            }
            Token::TypeDef => parse_typedef_stmt(stream, ctx).map(Some),
            Token::EnumDef => parse_enum_def(stream, ctx).map(Some),
            Token::Protocol => parse_protocol_def(stream, ctx).map(Some),
            Token::Extend => parse_extend_def(stream, ctx).map(Some),
            Token::Def => parse_fn_def(stream, ctx, Vec::new()).map(Some),
            // Decorator lines annotate the declaration that follows them.
            Token::At => {
                let at_span = tok.span;
                let decorators = parse_decorators(stream, ctx)?;
                if matches!(stream.peek().map(|t| t.node), Some(Token::Def)) {
                    parse_fn_def(stream, ctx, decorators).map(Some)
                } else {
                    let found = stream
                        .peek()
                        .map(|t| t.node.err_display())
                        .unwrap_or_else(|| "end of input".into());
                    Err(ParseError::new(
                        at_span,
                        format!(
                            "decorators must be followed by a function declaration, found {found}"
                        ),
                    ))
                }
            }
            Token::Return => parse_return_stmt(stream, ctx).map(Some),
            Token::Import => parse_import_stmt(stream, ctx).map(Some),
            Token::Spawn => parse_spawn_stmt(stream, ctx).map(Some),
            Token::Elif => Err(ParseError::new(
                tok.span,
                "Unexpected 'elif' header without matching 'if'",
            )),
            Token::Else => Err(ParseError::new(
                tok.span,
                "Unexpected 'else' header without matching 'if'",
            )),
            Token::Comment(comment) => Ok(Some(ASTNodeContainer {
                node: ASTNode::Comment(comment.to_string()),
                span: tok.span,
                statement_id: ctx.next_id(),
            })),
            _ => Err(ParseError::unexpected(&tok, "the start of a statement")),
        },
        None => Err(ParseError::eof("statement")),
    }
}

#[inline(always)]
fn parse_var_decl(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<ASTNodeContainer> {
    let id = ctx.next_id();

    let let_tok_span = stream.expect(&Token::Let)?;
    let (name, ident_span) = expect_identifier(stream, "variable name")?;
    let name = VarName::new(name, ident_span);

    // An optional type annotation, `let xs: List[Int] = ...`, gives the declared type.
    let annotation = if consume_if(stream, &Token::Colon).is_some() {
        Some(parse_type(stream, ctx))
    } else {
        None
    };

    let expr = if consume_if(stream, &Token::Assign).is_some() {
        Some(parse_expr(stream, ctx)?)
    } else {
        None
    };

    expect_statement_end(stream)?;

    let span = Span {
        start: let_tok_span.start,
        end: expr.as_ref().map(|e| e.span.end).unwrap_or(ident_span.end),
        line: let_tok_span.line,
        column: let_tok_span.column,
        source: let_tok_span.source,
    };

    Ok(ASTNodeContainer {
        node: ASTNode::VarDecl(name, annotation, expr),
        span,
        statement_id: id,
    })
}

/// Parse `import std.http`: the keyword and a dotted path of identifiers. Imports are resolved
/// at compile time and shape the whole compilation's namespace, so they are legal only at the
/// top level of a file, rejected inside any block by the nesting depth.
fn parse_import_stmt(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<ASTNodeContainer> {
    let id = ctx.next_id();
    let import_span = stream.expect(&Token::Import)?;

    if ctx.depth > 0 {
        return Err(ParseError::new(
            import_span,
            "'import' is only allowed at the top level of a file, not inside a block",
        ));
    }

    let (first, first_span) = expect_identifier(stream, "module name")?;
    let mut path = vec![first.to_string()];
    let mut end = first_span.end;
    while consume_if(stream, &Token::Dot).is_some() {
        let (seg, seg_span) = expect_identifier(stream, "module path segment")?;
        path.push(seg.to_string());
        end = seg_span.end;
    }
    expect_statement_end(stream)?;

    Ok(ASTNodeContainer {
        node: ASTNode::Import { path },
        span: Span {
            start: import_span.start,
            end,
            line: import_span.line,
            column: import_span.column,
            source: import_span.source,
        },
        statement_id: id,
    })
}

/// Require the statement to end here: the next token must close the line (newline, dedent, or
/// end of input). Without this, several expressions on one line silently parse as separate
/// statements, so a stray pasted line like `derp derp derp` would become three silent no-ops.
fn expect_statement_end(stream: &mut TokenStream<'_>) -> ParseResult<()> {
    // A trailing block-shaped expression (a `match` with indented arms) consumes its own
    // closing dedent, which is itself a statement boundary.
    if stream.prev_was_dedent() {
        return Ok(());
    }
    match stream.peek().map(|t| t.node) {
        Some(Token::Newline) | Some(Token::Dedent) | None => Ok(()),
        Some(_) => {
            let tok = match stream.peek() {
                Some(t) => t,
                None => return Ok(()),
            };
            Err(ParseError::unexpected(
                &tok,
                "the end of the statement (each statement must be on its own line)",
            ))
        }
    }
}

/// Parse a statement that begins with an expression: either an assignment `lhs = rhs` or a
/// bare expression evaluated for effect, such as a call `print(x)`.
#[inline(always)]
fn parse_expr_or_assignment(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<ASTNodeContainer> {
    let id = ctx.next_id();
    let expr = parse_expr(stream, ctx)?;

    if consume_if(stream, &Token::Assign).is_some() {
        let value = parse_expr(stream, ctx)?;
        let span = Span {
            start: expr.span.start,
            end: value.span.end,
            line: expr.span.line,
            column: expr.span.column,
            source: expr.span.source,
        };
        let node = match expr.kind {
            ExprKind::Variable(name) => ASTNode::Assignment(name, value),
            ExprKind::FieldAccess { base, field } => ASTNode::FieldAssign {
                object: *base,
                field,
                value,
            },
            _ => {
                return Err(ParseError::new(
                    expr.span,
                    "the left side of '=' must be a variable or a field",
                ));
            }
        };
        expect_statement_end(stream)?;
        return Ok(ASTNodeContainer {
            node,
            span,
            statement_id: id,
        });
    }

    expect_statement_end(stream)?;
    let span = expr.span;
    Ok(ASTNodeContainer {
        node: ASTNode::ExprStmt(expr),
        span,
        statement_id: id,
    })
}

#[inline(always)]
fn parse_if_stmt(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<ASTNodeContainer> {
    let if_id = ctx.next_id();
    let if_group = parse_if_group(stream, Token::If, ctx)?;

    let mut elif_groups = Vec::new();
    while let Some(tok) = stream.peek() {
        if tok.node == Token::Elif {
            elif_groups.push(parse_if_group(stream, Token::Elif, ctx)?);
        } else {
            break;
        }
    }

    let else_block = if let Some(tok) = stream.peek() {
        if tok.node == Token::Else {
            Some(parse_else_group(stream, ctx)?)
        } else {
            None
        }
    } else {
        None
    };

    let span = Span {
        start: if_group.condition.span.start,
        end: else_block
            .as_ref()
            .map(|g| {
                g.body
                    .last()
                    .map(|n| n.span.end)
                    .unwrap_or(g.condition.span.end)
            })
            .or_else(|| {
                elif_groups
                    .last()
                    .and_then(|g| g.body.last().map(|n| n.span.end))
            })
            .unwrap_or(if_group.condition.span.end),
        line: if_group.condition.span.line,
        column: if_group.condition.span.column,
        source: if_group.condition.span.source,
    };

    Ok(ASTNodeContainer {
        node: ASTNode::IfStmt {
            if_block: if_group,
            elif_blocks: elif_groups,
            else_block,
        },
        span,
        statement_id: if_id,
    })
}

#[inline(always)]
fn parse_if_group(
    stream: &mut TokenStream<'_>,
    keyword: Token,
    ctx: &mut ParseContext,
) -> ParseResult<IfGroup> {
    let statement_id = ctx.next_id();
    stream.expect(&keyword)?;
    let condition = parse_expr(stream, ctx)?;
    let body = parse_colon_block(stream, ctx)?;

    Ok(IfGroup {
        condition,
        body,
        statement_id,
    })
}

#[inline(always)]
fn parse_else_group(stream: &mut TokenStream<'_>, ctx: &mut ParseContext) -> ParseResult<IfGroup> {
    let statement_id = ctx.next_id();
    let else_span = stream.expect(&Token::Else)?;
    let dummy_condition = Expr::bool(true, else_span, statement_id);
    let body = parse_colon_block(stream, ctx)?;
    Ok(IfGroup {
        condition: dummy_condition,
        body,
        statement_id,
    })
}

#[inline(always)]
fn parse_block(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<Vec<ASTNodeContainer>> {
    stream.skip_comment_lines();
    let indent_span = stream.expect(&Token::Indent)?;
    parse_block_body(stream, ctx, indent_span)
}

/// The statements of a block whose `Indent` the caller has already consumed (so a caller can peek
/// past the indent first, as the `...` stub body does). Consumes the closing `Dedent`.
fn parse_block_body(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
    indent_span: Span,
) -> ParseResult<Vec<ASTNodeContainer>> {
    // Guard block nesting depth (recursion via parse_statement -> if/while -> parse_block).
    ctx.nested(indent_span, |ctx| {
        let mut items = Vec::new();

        while !stream.at_end() {
            if let Some(tok) = stream.peek() {
                if tok.node == Token::Newline {
                    stream.next(); // skip empty line
                    continue;
                }

                if tok.node == Token::Dedent {
                    stream.next(); // consume dedent
                    break;
                }

                if let Some(stmt) = parse_statement(stream, ctx)? {
                    items.push(stmt);
                }
            } else {
                return Err(ParseError::eof("block"));
            }
        }

        skip_newlines(stream);

        Ok(items)
    })
}

/// Parse a block header tail: `':' NEWLINE` followed by an indented block.
#[inline(always)]
fn parse_colon_block(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<Vec<ASTNodeContainer>> {
    stream.expect(&Token::Colon)?;
    stream.expect(&Token::Newline)?;
    parse_block(stream, ctx)
}

#[inline(always)]
fn parse_while_stmt(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<ASTNodeContainer> {
    let id = ctx.next_id();
    let while_tok = stream.expect(&Token::While)?;
    let condition = parse_expr(stream, ctx)?;
    let body = parse_colon_block(stream, ctx)?;

    let end = body
        .last()
        .map(|n| n.span.end)
        .unwrap_or(condition.span.end);

    let span = Span {
        start: while_tok.start,
        end,
        line: while_tok.line,
        column: while_tok.column,
        source: while_tok.source,
    };

    Ok(ASTNodeContainer {
        node: ASTNode::WhileStmt { condition, body },
        span,
        statement_id: id,
    })
}

fn parse_typedef_stmt(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<ASTNodeContainer> {
    let statement_id = ctx.next_id();
    let start_span = stream.expect(&Token::TypeDef)?;

    let (name, _) = expect_identifier(stream, "type name")?;

    // Optional generic type parameters: `type Box[T]:`.
    let type_params = parse_type_params(stream, ctx)?;

    // An optional protocol list in the header: `type Circle(Shape, Drawable):`.
    let conformances = parse_conformance_list(stream, ctx)?;

    // A colon starts a nominal struct block `type Point:` with indented `field: type` lines and
    // optional `fn` methods. Otherwise it is an alias `type Id = <type>`.
    if matches!(stream.peek().map(|t| t.node), Some(Token::Colon)) {
        let (fields, methods) = parse_type_body(stream, ctx)?;
        let span = Span {
            start: start_span.start,
            end: stream.peek().map(|t| t.span.end).unwrap_or(start_span.end),
            line: start_span.line,
            column: start_span.column,
            source: start_span.source,
        };
        return Ok(ASTNodeContainer {
            node: ASTNode::StructDef { name, type_params, fields, conformances, methods },
            span,
            statement_id,
        });
    }

    consume_if(stream, &Token::Assign);
    let ty = parse_type(stream, ctx);

    let span = Span {
        start: start_span.start,
        end: stream.peek().map(|t| t.span.end).unwrap_or(start_span.end),
        line: start_span.line,
        column: start_span.column,
        source: start_span.source,
    };

    Ok(ASTNodeContainer {
        node: ASTNode::TypeDefinition { name, ty },
        span,
        statement_id,
    })
}

/// Parse a type body: a colon, then an indented block of `field: type` lines and `fn` methods,
/// preserving field declaration order. Methods are returned separately as `FunctionDef` nodes with
/// an explicit `self` parameter, to be hoisted to mangled top-level functions during analysis.
fn parse_type_body(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<(Vec<StructField>, Vec<ASTNodeContainer>)> {
    stream.expect(&Token::Colon)?;
    stream.expect(&Token::Newline)?;
    stream.skip_comment_lines();
    stream.expect(&Token::Indent)?;

    let mut fields: Vec<StructField> = Vec::new();
    let mut methods: Vec<ASTNodeContainer> = Vec::new();
    loop {
        while matches!(stream.peek().map(|t| t.node), Some(Token::Newline)) {
            stream.next();
        }
        if consume_if(stream, &Token::Dedent).is_some() || stream.at_end() {
            break;
        }

        // A `def` line is a method; everything else is a `field: type` line.
        if matches!(stream.peek().map(|t| t.node), Some(Token::Def)) {
            methods.push(parse_fn_def(stream, ctx, Vec::new())?);
            continue;
        }
        if matches!(stream.peek().map(|t| t.node), Some(Token::At)) {
            let decorators = parse_decorators(stream, ctx)?;
            methods.push(parse_fn_def(stream, ctx, decorators)?);
            continue;
        }

        let (field, field_span) = expect_identifier(stream, "field name")?;
        stream.expect(&Token::Colon)?;
        let ty = parse_type(stream, ctx);
        if fields.iter().any(|f| f.name == field) {
            return Err(ParseError::new(
                field_span,
                format!("duplicate field '{field}'"),
            ));
        }
        fields.push(StructField {
            name: field,
            ty,
            span: field_span,
        });

        consume_if(stream, &Token::Newline);
    }

    Ok((fields, methods))
}

/// Parse a `match` expression: `match SCRUTINEE:` then an indented block of `case Variant(a, b):`
/// arms. An arm body is a single inline expression (`case Ok(v): v`) or an indented block. The
/// `match` keyword has already been consumed by the atom parser, which supplies its span and id.
pub(super) fn parse_match_expr(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
    match_span: Span,
    statement_id: usize,
) -> ParseResult<Expr> {
    let scrutinee = parse_expr(stream, ctx)?;
    stream.expect(&Token::Colon)?;
    stream.expect(&Token::Newline)?;
    stream.skip_comment_lines();
    stream.expect(&Token::Indent)?;

    let mut arms = Vec::new();
    loop {
        while matches!(stream.peek().map(|t| t.node), Some(Token::Newline)) {
            stream.next();
        }
        if consume_if(stream, &Token::Dedent).is_some() || stream.at_end() {
            break;
        }

        let case_span = stream.expect(&Token::Case)?;
        let (variant, _) = expect_identifier(stream, "variant name")?;

        let mut bindings = Vec::new();
        if consume_if(stream, &Token::LParen).is_some() {
            if consume_if(stream, &Token::RParen).is_none() {
                loop {
                    let (name, _) = expect_identifier(stream, "binding name")?;
                    bindings.push(name);
                    if consume_if(stream, &Token::Comma).is_none() {
                        break;
                    }
                    if matches!(stream.peek().map(|t| t.node), Some(Token::RParen)) {
                        break;
                    }
                }
                stream.expect(&Token::RParen)?;
            }
        }
        stream.expect(&Token::Colon)?;

        // An inline expression arm (`case Ok(v): v`) or an indented block arm.
        let body = if matches!(stream.peek().map(|t| t.node), Some(Token::Newline)) {
            stream.next();
            MatchArmBody::Block(parse_block(stream, ctx)?)
        } else {
            let e = parse_expr(stream, ctx)?;
            consume_if(stream, &Token::Newline);
            MatchArmBody::Expr(Box::new(e))
        };

        arms.push(MatchArm {
            pattern: MatchPattern {
                variant,
                bindings,
                span: case_span,
            },
            body,
            span: case_span,
        });
    }

    Ok(Expr::match_expr(scrutinee, arms, match_span, statement_id))
}

/// Parse `enum Name[params](conformances):` followed by an indented block of variants and optional
/// `fn` methods. A variant is `Name` (unit) or `Name(T, U)` (tuple payload). Mirrors
/// `parse_typedef_stmt`.
fn parse_enum_def(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<ASTNodeContainer> {
    let statement_id = ctx.next_id();
    let start_span = stream.expect(&Token::EnumDef)?;

    let (name, _) = expect_identifier(stream, "enum name")?;
    let type_params = parse_type_params(stream, ctx)?;
    let conformances = parse_conformance_list(stream, ctx)?;

    let (variants, methods) = parse_enum_body(stream, ctx)?;

    let span = Span {
        start: start_span.start,
        end: stream.peek().map(|t| t.span.end).unwrap_or(start_span.end),
        line: start_span.line,
        column: start_span.column,
        source: start_span.source,
    };
    Ok(ASTNodeContainer {
        node: ASTNode::EnumDef { name, type_params, variants, conformances, methods },
        span,
        statement_id,
    })
}

/// Parse an enum body: a colon, then an indented block of variant lines and `fn` methods. Each
/// variant is `Name` or `Name(T, U, ...)`; the payload types reuse `parse_type`.
fn parse_enum_body(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<(Vec<EnumVariant>, Vec<ASTNodeContainer>)> {
    stream.expect(&Token::Colon)?;
    stream.expect(&Token::Newline)?;
    stream.skip_comment_lines();
    stream.expect(&Token::Indent)?;

    let mut variants: Vec<EnumVariant> = Vec::new();
    let mut methods: Vec<ASTNodeContainer> = Vec::new();
    loop {
        while matches!(stream.peek().map(|t| t.node), Some(Token::Newline)) {
            stream.next();
        }
        if consume_if(stream, &Token::Dedent).is_some() || stream.at_end() {
            break;
        }

        if matches!(stream.peek().map(|t| t.node), Some(Token::Def)) {
            methods.push(parse_fn_def(stream, ctx, Vec::new())?);
            continue;
        }
        if matches!(stream.peek().map(|t| t.node), Some(Token::At)) {
            let decorators = parse_decorators(stream, ctx)?;
            methods.push(parse_fn_def(stream, ctx, decorators)?);
            continue;
        }

        let (variant_name, variant_span) = expect_identifier(stream, "variant name")?;
        if variants.iter().any(|v| v.name == variant_name) {
            return Err(ParseError::new(
                variant_span,
                format!("duplicate variant '{variant_name}'"),
            ));
        }

        // An optional tuple payload `(T, U)`; its absence is a unit variant.
        let mut payload = Vec::new();
        if consume_if(stream, &Token::LParen).is_some() {
            if consume_if(stream, &Token::RParen).is_none() {
                loop {
                    payload.push(parse_type(stream, ctx));
                    if consume_if(stream, &Token::Comma).is_none() {
                        break;
                    }
                    if matches!(stream.peek().map(|t| t.node), Some(Token::RParen)) {
                        break;
                    }
                }
                stream.expect(&Token::RParen)?;
            }
        }

        variants.push(EnumVariant {
            name: variant_name,
            payload,
            span: variant_span,
        });
        consume_if(stream, &Token::Newline);
    }

    if variants.is_empty() {
        return Err(ParseError::new(
            start_span_of(stream),
            "an enum must have at least one variant".to_string(),
        ));
    }

    Ok((variants, methods))
}

/// The span of the next token, or a default, for reporting an empty-body error.
fn start_span_of(stream: &TokenStream<'_>) -> Span {
    stream.peek().map(|t| t.span).unwrap_or_default()
}

/// Parse an optional parenthesized list of protocol names, `(Shape, Drawable)`. Returns an empty
/// list when there is no parenthesis. Used by both `type` headers and `extend` headers.
fn parse_conformance_list(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<Vec<ConformanceRef>> {
    let mut refs = Vec::new();
    if consume_if(stream, &Token::LParen).is_none() {
        return Ok(refs);
    }
    if consume_if(stream, &Token::RParen).is_some() {
        return Ok(refs);
    }
    loop {
        let (name, span) = expect_identifier(stream, "protocol name")?;
        // Optional type arguments on the reference: `Iterator[Int]`, or `Iterator[T]` where `T`
        // is one of the conforming type's own parameters.
        let mut args = Vec::new();
        if consume_if(stream, &Token::LBracket).is_some() {
            loop {
                args.push(parse_type(stream, ctx));
                if consume_if(stream, &Token::Comma).is_none() {
                    break;
                }
            }
            stream.expect(&Token::RBracket)?;
        }
        refs.push(ConformanceRef { name, args, span });
        if consume_if(stream, &Token::Comma).is_none() {
            break;
        }
        if matches!(stream.peek().map(|t| t.node), Some(Token::RParen)) {
            break;
        }
    }
    stream.expect(&Token::RParen)?;
    Ok(refs)
}

/// Parse `protocol Name:` followed by an indented block of method signatures (`fn` lines with no
/// body).
fn parse_protocol_def(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<ASTNodeContainer> {
    let statement_id = ctx.next_id();
    let start_span = stream.expect(&Token::Protocol)?;
    let (name, _) = expect_identifier(stream, "protocol name")?;

    // Optional generic type parameters: `protocol Iterator[T]:`.
    let type_params = parse_type_params(stream, ctx)?;

    stream.expect(&Token::Colon)?;
    stream.expect(&Token::Newline)?;
    stream.skip_comment_lines();
    stream.expect(&Token::Indent)?;

    let mut methods: Vec<MethodSig> = Vec::new();
    loop {
        while matches!(stream.peek().map(|t| t.node), Some(Token::Newline)) {
            stream.next();
        }
        if consume_if(stream, &Token::Dedent).is_some() || stream.at_end() {
            break;
        }
        methods.push(parse_method_sig(stream, ctx)?);
    }

    let span = Span {
        start: start_span.start,
        end: stream.peek().map(|t| t.span.end).unwrap_or(start_span.end),
        line: start_span.line,
        column: start_span.column,
        source: start_span.source,
    };
    Ok(ASTNodeContainer {
        node: ASTNode::ProtocolDef { name, type_params, methods },
        span,
        statement_id,
    })
}

/// Parse a single protocol method signature: `fn name(params) [-> ret]` with no body.
fn parse_method_sig(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<MethodSig> {
    let fn_span = stream.expect(&Token::Def)?;
    let (name, _) = expect_identifier(stream, "method name")?;
    stream.expect(&Token::LParen)?;
    let params = parse_params(stream, ctx)?;
    stream.expect(&Token::RParen)?;
    let ret = if consume_if(stream, &Token::Arrow).is_some() {
        Some(parse_type(stream, ctx))
    } else {
        None
    };
    consume_if(stream, &Token::Newline);
    Ok(MethodSig {
        name,
        params,
        ret,
        span: fn_span,
    })
}

/// Parse `extend Type:` or `extend Type(Protocol):` followed by an indented block of methods. The
/// body holds methods only, no fields.
fn parse_extend_def(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<ASTNodeContainer> {
    let statement_id = ctx.next_id();
    let start_span = stream.expect(&Token::Extend)?;
    let (type_name, _) = expect_identifier(stream, "type name")?;
    let conformances = parse_conformance_list(stream, ctx)?;

    let (fields, methods) = parse_type_body(stream, ctx)?;
    if let Some(first) = fields.first() {
        return Err(ParseError::new(
            first.span,
            "extend blocks add methods, not fields".to_string(),
        ));
    }

    let span = Span {
        start: start_span.start,
        end: stream.peek().map(|t| t.span.end).unwrap_or(start_span.end),
        line: start_span.line,
        column: start_span.column,
        source: start_span.source,
    };
    Ok(ASTNodeContainer {
        node: ASTNode::ExtendDef {
            type_name,
            conformances,
            methods,
        },
        span,
        statement_id,
    })
}

/// Parse `spawn name(args)`: the spawned callee must be a plain named call, since the function
/// reference resolves at compile time.
fn parse_spawn_stmt(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<ASTNodeContainer> {
    let statement_id = ctx.next_id();
    let start_span = stream.expect(&Token::Spawn)?;
    let call = parse_expr(stream, ctx)?;
    let end = call.span.end;
    match call.kind {
        ExprKind::Call { callee, args } => match callee.kind {
            ExprKind::Variable(name) => Ok(ASTNodeContainer {
                node: ASTNode::Spawn {
                    function: name.name().to_string(),
                    args,
                },
                span: Span {
                    start: start_span.start,
                    end,
                    line: start_span.line,
                    column: start_span.column,
                    source: start_span.source,
                },
                statement_id,
            }),
            _ => Err(ParseError::new(
                call.span,
                "spawn takes a plain function call, `spawn f(args)`",
            )),
        },
        _ => Err(ParseError::new(
            call.span,
            "spawn takes a function call, `spawn f(args)`",
        )),
    }
}

/// Parse `for <var> in <iterable>:` followed by an indented block.
fn parse_for_stmt(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<ASTNodeContainer> {
    let statement_id = ctx.next_id();
    let start_span = stream.expect(&Token::For)?;
    let (var, _) = expect_identifier(stream, "loop variable")?;
    stream.expect(&Token::In)?;
    let iterable = parse_expr(stream, ctx)?;
    let body = parse_colon_block(stream, ctx)?;

    let end = body.last().map(|n| n.span.end).unwrap_or(start_span.end);
    let span = Span {
        start: start_span.start,
        end,
        line: start_span.line,
        column: start_span.column,
        source: start_span.source,
    };
    Ok(ASTNodeContainer {
        node: ASTNode::ForStmt {
            var,
            iterable,
            body,
        },
        span,
        statement_id,
    })
}

fn parse_return_stmt(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<ASTNodeContainer> {
    let id = ctx.next_id();
    let ret_span = stream.expect(&Token::Return)?;

    // A bare `return` ends at a statement boundary; anything else starts a value expression.
    let value = match stream.peek().map(|t| t.node) {
        Some(Token::Newline) | Some(Token::Dedent) | None => None,
        _ => Some(parse_expr(stream, ctx)?),
    };
    expect_statement_end(stream)?;

    let end = value.as_ref().map(|e| e.span.end).unwrap_or(ret_span.end);
    let span = Span {
        start: ret_span.start,
        end,
        line: ret_span.line,
        column: ret_span.column,
        source: ret_span.source,
    };

    Ok(ASTNodeContainer {
        node: ASTNode::Return(value),
        span,
        statement_id: id,
    })
}

fn parse_fn_def(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
    decorators: Vec<Decorator>,
) -> ParseResult<ASTNodeContainer> {
    let id = ctx.next_id();
    let fn_span = stream.expect(&Token::Def)?;
    let (name, _) = expect_identifier(stream, "function name")?;

    let type_params = parse_type_params(stream, ctx)?;

    stream.expect(&Token::LParen)?;
    let params = parse_params(stream, ctx)?;
    stream.expect(&Token::RParen)?;

    let ret = if consume_if(stream, &Token::Arrow).is_some() {
        Some(parse_type(stream, ctx))
    } else {
        None
    };

    let (body, is_stub) = parse_fn_body(stream, ctx)?;

    let end = body.last().map(|n| n.span.end).unwrap_or(fn_span.end);
    let span = Span {
        start: fn_span.start,
        end,
        line: fn_span.line,
        column: fn_span.column,
        source: fn_span.source,
    };

    Ok(ASTNodeContainer {
        node: ASTNode::FunctionDef {
            name,
            type_params,
            params,
            ret,
            body,
            decorators,
            is_stub,
        },
        span,
        statement_id: id,
    })
}

/// A function body: either an ordinary indented block, or the `...` stub meaning the
/// implementation lives out of band (valid only with an intrinsic-binding decorator, enforced in
/// the analysis pass where the pairing can be reported with both spans in hand).
fn parse_fn_body(
    stream: &mut TokenStream<'_>,
    ctx: &mut ParseContext,
) -> ParseResult<(Vec<ASTNodeContainer>, bool)> {
    stream.expect(&Token::Colon)?;
    stream.expect(&Token::Newline)?;
    stream.skip_comment_lines();
    let indent_span = stream.expect(&Token::Indent)?;
    if consume_if(stream, &Token::Ellipsis).is_some() {
        skip_newlines(stream);
        stream.expect(&Token::Dedent)?;
        skip_newlines(stream);
        return Ok((Vec::new(), true));
    }
    let body = parse_block_body(stream, ctx, indent_span)?;
    Ok((body, false))
}

/// Zero or more decorator lines: `@dotted.name` or `@dotted.name(args)`, each ending in a newline,
/// immediately above the declaration they annotate.
fn parse_decorators(
    stream: &mut TokenStream<'_>,
    _ctx: &mut ParseContext,
) -> ParseResult<Vec<Decorator>> {
    let mut decorators = Vec::new();
    while matches!(stream.peek().map(|t| t.node), Some(Token::At)) {
        let at_span = stream.expect(&Token::At)?;
        let (mut name, mut name_span) = expect_identifier(stream, "decorator name")?;
        while consume_if(stream, &Token::Dot).is_some() {
            let (part, part_span) = expect_identifier(stream, "decorator name part")?;
            name.push('.');
            name.push_str(&part);
            name_span = part_span;
        }
        let args = if consume_if(stream, &Token::LParen).is_some() {
            let args = parse_decorator_args(stream)?;
            stream.expect(&Token::RParen)?;
            args
        } else {
            Vec::new()
        };
        stream.expect(&Token::Newline)?;
        decorators.push(Decorator {
            name,
            args,
            span: Span {
                start: at_span.start,
                end: name_span.end,
                line: at_span.line,
                column: at_span.column,
                source: at_span.source,
            },
        });
    }
    Ok(decorators)
}

/// Decorator arguments: positional string literals first, then `key = value` pairs whose value is
/// kept as raw text. Stops at the closing paren without consuming it.
fn parse_decorator_args(stream: &mut TokenStream<'_>) -> ParseResult<Vec<DecoratorArg>> {
    /// What the next token holds, copied to owned data so the stream can advance afterwards.
    enum Head {
        Str(String),
        Key(String),
        Other(Span, String),
    }

    let mut args = Vec::new();
    if matches!(stream.peek().map(|t| t.node), Some(Token::RParen)) {
        return Ok(args);
    }
    loop {
        let head = match stream.peek() {
            Some(tok) => match tok.node {
                Token::String(s) => Head::Str(s.to_string()),
                Token::Identifier(key) => Head::Key(key.to_string()),
                other => Head::Other(tok.span, other.err_display()),
            },
            None => return Err(ParseError::eof("decorator argument")),
        };
        match head {
            Head::Str(s) => {
                stream.next();
                args.push(DecoratorArg::Str(s));
            }
            Head::Key(key) => {
                stream.next();
                stream.expect(&Token::Assign)?;
                let value = match stream.peek() {
                    Some(tok) => match tok.node {
                        Token::String(v) | Token::Identifier(v) | Token::Int(v) => v.to_string(),
                        other => {
                            return Err(ParseError::new(
                                tok.span,
                                format!("expected a decorator argument value, found {}", other.err_display()),
                            ));
                        }
                    },
                    None => return Err(ParseError::eof("decorator argument value")),
                };
                stream.next();
                args.push(DecoratorArg::Named { key, value });
            }
            Head::Other(span, found) => {
                return Err(ParseError::new(
                    span,
                    format!("expected a string literal or key = value decorator argument, found {found}"),
                ));
            }
        }
        if consume_if(stream, &Token::Comma).is_none() {
            break;
        }
    }
    Ok(args)
}

/// Parse an optional generic parameter list, `[T, U: Ord]`. Each parameter is a name with an
/// optional `: Bound1 + Bound2` protocol bound list. Returns an empty list when there is no bracket.
fn parse_type_params(
    stream: &mut TokenStream<'_>,
    _ctx: &mut ParseContext,
) -> ParseResult<Vec<TypeParam>> {
    let mut params = Vec::new();
    if consume_if(stream, &Token::LBracket).is_none() {
        return Ok(params);
    }
    loop {
        let (name, span) = expect_identifier(stream, "type parameter name")?;
        let mut bounds = Vec::new();
        if consume_if(stream, &Token::Colon).is_some() {
            loop {
                let (bound, _) = expect_identifier(stream, "protocol bound")?;
                bounds.push(bound);
                if consume_if(stream, &Token::Plus).is_none() {
                    break;
                }
            }
        }
        params.push(TypeParam { name, bounds, span });
        if consume_if(stream, &Token::Comma).is_none() {
            break;
        }
    }
    stream.expect(&Token::RBracket)?;
    Ok(params)
}

/// Comma-separated `name: Type` parameters. Stops at the closing paren without consuming
/// it, and tolerates a trailing comma.
fn parse_params(stream: &mut TokenStream<'_>, ctx: &mut ParseContext) -> ParseResult<Vec<Param>> {
    let mut params = Vec::new();

    if matches!(stream.peek().map(|t| t.node), Some(Token::RParen)) {
        return Ok(params);
    }

    loop {
        let (name, name_span) = expect_identifier(stream, "parameter name")?;
        // A method's first parameter may be a bare `self` with no annotation; its type is the
        // enclosing type, filled in when the method is hoisted out of the type body.
        let ty = if name == "self" && !matches!(stream.peek().map(|t| t.node), Some(Token::Colon)) {
            IntermediateType::Indeterminate
        } else {
            stream.expect(&Token::Colon)?;
            parse_type(stream, ctx)
        };
        params.push(Param {
            name,
            ty,
            span: name_span,
        });

        if consume_if(stream, &Token::Comma).is_none() {
            break;
        }
        if matches!(stream.peek().map(|t| t.node), Some(Token::RParen)) {
            break;
        }
    }

    Ok(params)
}

#[inline(always)]
fn skip_newlines(stream: &mut TokenStream<'_>) {
    while let Some(Spanned {
        node: Token::Newline,
        ..
    }) = stream.peek()
    {
        stream.next();
    }
}

#[cfg(test)]
mod tests {
    use crate::ast::{ASTNode, IntermediateType};
    use crate::parser::TokenStream;
    use crate::parser::lexer::lex;
    use crate::parser::statement::parse_program;
    use crate::preprocessor::preprocess_indentation;

    fn parse_src(input: &str) -> Vec<crate::ast::ASTNodeContainer> {
        let pre = preprocess_indentation(input).unwrap();
        let tokens: Vec<_> = lex(&pre.transformed)
            .into_iter()
            .map(Result::unwrap)
            .collect();
        let mut stream = TokenStream::new(tokens);
        let (nodes, errors) = parse_program(&mut stream);
        assert!(errors.is_empty(), "unexpected parse errors: {errors:?}");
        nodes
    }

    #[test]
    fn parses_generic_type_header() {
        let nodes = parse_src("type Box[T]:\n    value: T\n");
        let def = nodes
            .iter()
            .find_map(|n| match &n.node {
                ASTNode::StructDef { name, type_params, fields, .. } if name == "Box" => {
                    Some((type_params.clone(), fields.clone()))
                }
                _ => None,
            })
            .expect("Box type not found");
        assert_eq!(def.0.len(), 1);
        assert_eq!(def.0[0].name, "T");
        assert_eq!(def.1[0].ty, IntermediateType::Custom { name: "T".to_string() });
    }

    #[test]
    fn parses_generic_type_with_bound_and_conformance() {
        let nodes = parse_src("type Wrap[T: Show](Show):\n    inner: T\n");
        let params = nodes
            .iter()
            .find_map(|n| match &n.node {
                ASTNode::StructDef { name, type_params, conformances, .. } if name == "Wrap" => {
                    Some((type_params.clone(), conformances.clone()))
                }
                _ => None,
            })
            .expect("Wrap type not found");
        assert_eq!(params.0[0].bounds, vec!["Show".to_string()]);
        assert_eq!(params.1.len(), 1);
        assert_eq!(params.1[0].name, "Show");
        assert!(params.1[0].args.is_empty());
    }

    #[test]
    fn parses_conformance_reference_with_type_arguments() {
        let nodes = parse_src("type Nums(Iterator[Int]):
    n: Int
");
        let refs = nodes
            .iter()
            .find_map(|n| match &n.node {
                ASTNode::StructDef { name, conformances, .. } if name == "Nums" => {
                    Some(conformances.clone())
                }
                _ => None,
            })
            .expect("Nums type not found");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].name, "Iterator");
        assert_eq!(refs[0].args.len(), 1);
    }

    #[test]
    fn parses_generic_protocol_header() {
        let nodes = parse_src("protocol Iterator[T]:\n    def next(self) -> T\n");
        let params = nodes
            .iter()
            .find_map(|n| match &n.node {
                ASTNode::ProtocolDef { name, type_params, .. } if name == "Iterator" => {
                    Some(type_params.clone())
                }
                _ => None,
            })
            .expect("Iterator protocol not found");
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name, "T");
    }
}
