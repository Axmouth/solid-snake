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

/// Parse the prelude into AST nodes to prepend to a user program. The prelude is fixed and valid, so
/// parse failures yield an empty prelude rather than aborting; its own tests guard its correctness.
pub fn prelude_ast() -> Vec<ASTNodeContainer> {
    let Ok(pre) = preprocess_indentation(PRELUDE) else {
        return Vec::new();
    };
    // Prelude spans carry the prelude's well-known id, so a diagnostic anchored in prelude code
    // renders against the prelude's own text instead of underlining unrelated user code. The
    // runner registers the prelude first in the source map, which is what makes this id agree.
    let tokens: Vec<_> = lex_with_source(&pre.transformed, crate::ast::SourceId::PRELUDE)
        .into_iter()
        .filter_map(Result::ok)
        .collect();
    let mut stream = TokenStream::new(tokens);
    let (nodes, _errors) = parse_program(&mut stream);
    nodes
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The prelude is embedded at build time and prepended to every program, and `prelude_ast`
    /// tolerates parse errors by returning partial nodes. A parse error here therefore surfaces
    /// as dozens of nonsense downstream errors (duplicate definitions, core functions undefined)
    /// in every compile, which once misdirected debugging for a whole session. This test is the
    /// loud failure: any prelude edit that does not parse clean fails here first, by name.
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
        let nodes = prelude_ast();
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
