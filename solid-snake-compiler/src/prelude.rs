//! The prelude: library types and functions written in the language itself, made available to every
//! program. Keeping these out of the compiler (only the syntax that uses them, such as `for`, is
//! compiler-side) is the intended split: behavior lives in normal code, intrinsics stay minimal.
//!
//! The prelude is parsed and prepended to the user program during analysis. Today it provides the
//! iteration machinery `for` desugars to: a `Range` with `iter`/`has_next`/`next`, and `range(n)`.

use crate::ast::ASTNodeContainer;
use crate::parser::TokenStream;
use crate::parser::lexer::lex;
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
    let tokens: Vec<_> = lex(&pre.transformed)
        .into_iter()
        .filter_map(Result::ok)
        .collect();
    let mut stream = TokenStream::new(tokens);
    let (nodes, _errors) = parse_program(&mut stream);
    nodes
}
