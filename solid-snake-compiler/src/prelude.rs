//! The prelude: library types and functions written in the language itself, made available to every
//! program. Keeping these out of the compiler (only the syntax that uses them, such as `for`, is
//! compiler-side) is the intended split: behavior lives in normal code, intrinsics stay minimal.
//!
//! The prelude is parsed and prepended to the user program during analysis. Today it provides the
//! iteration machinery `for` desugars to: a `Range` with `iter`/`has_next`/`next`, and `range(n)`.

use crate::ast::ASTNodeContainer;
use crate::parser::TokenStream;
use crate::parser::lexer::lex_with_source;
use crate::parser::statement::parse_program;
use crate::preprocessor::preprocess_indentation;

/// Source of the prelude, kept as a normal Solid Snake file (`prelude.ss`) and embedded at build
/// time. It can grow as ordinary library code, and could later be loaded from real files once a
/// module system exists.
pub const PRELUDE: &str = include_str!("prelude.ss");

/// Parse the prelude into AST nodes to prepend to a user program, failing loudly on any error.
/// The prelude used to tolerate its own parse errors by returning partial nodes, which turned
/// one misplaced line into dozens of nonsense downstream errors (Bug 8's cascade); a broken
/// embedded prelude is a compiler build defect and must say so in one clear message.
pub fn prelude_ast() -> Result<Vec<ASTNodeContainer>, String> {
    let pre = match preprocess_indentation(PRELUDE) {
        Ok(p) => p,
        Err(errors) => return Err(format!("the embedded prelude failed preprocessing: {errors:?}")),
    };
    // Prelude spans carry the prelude's well-known id, so a diagnostic anchored in prelude code
    // renders against the prelude's own text instead of underlining unrelated user code. The
    // runner registers the prelude first in the source map, which is what makes this id agree.
    let lexed = lex_with_source(&pre.transformed, crate::ast::SourceId::PRELUDE);
    let mut tokens = Vec::new();
    for item in lexed {
        match item {
            Ok(t) => tokens.push(t),
            Err(e) => return Err(format!("the embedded prelude failed to lex: {e:?}")),
        }
    }
    let mut stream = TokenStream::new(tokens);
    let (nodes, errors) = parse_program(&mut stream);
    if !errors.is_empty() {
        // One misplaced line cascades into many follow-on parse errors, so only the first is
        // worth reading: it is where the actual mistake lives.
        let first = errors
            .err_iter()
            .next()
            .map(|e| format!("{:?} at prelude line {}", e.kind, e.span.line))
            .unwrap_or_default();
        return Err(format!(
            "the embedded prelude failed to parse ({} errors), first: {}",
            errors.error_count(),
            first
        ));
    }
    Ok(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The prelude is embedded at build time and prepended to every program. `prelude_ast` now
    /// fails loudly on any error (partial inclusion once cascaded into dozens of nonsense
    /// diagnostics and misdirected debugging for a session), and this test makes any prelude
    /// edit that does not parse clean fail first, by name, at test time.
    #[test]
    fn prelude_parses_without_errors() {
        let pre = preprocess_indentation(PRELUDE).expect("prelude indentation preprocesses");
        let lexed: Vec<_> = lex_with_source(&pre.transformed, crate::ast::SourceId::PRELUDE);
        let lex_errors: Vec<_> = lexed.iter().filter_map(|r| r.as_ref().err()).collect();
        assert!(lex_errors.is_empty(), "prelude lex errors: {lex_errors:?}");
        let tokens: Vec<_> = lexed.into_iter().filter_map(Result::ok).collect();
        let mut stream = TokenStream::new(tokens);
        let (nodes, errors) = parse_program(&mut stream);
        assert!(errors.is_empty(), "prelude parse errors: {errors:?}");
        assert!(!nodes.is_empty(), "prelude parsed to no nodes");
    }

    /// Every prelude node's span must name the prelude, so a diagnostic anchored in prelude code
    /// renders against the prelude's own text. Before this attribution existed, such errors
    /// underlined unrelated user code (or reported coordinates past the user file's end).
    #[test]
    fn prelude_spans_carry_the_prelude_source_id() {
        let nodes = prelude_ast().expect("prelude parses");
        assert!(!nodes.is_empty());
        for node in &nodes {
            assert_eq!(
                node.span.source,
                crate::ast::SourceId::PRELUDE,
                "unattributed prelude node: {:?}",
                node.span
            );
        }
    }
}
