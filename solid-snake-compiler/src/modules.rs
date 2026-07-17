//! The standard module registry and import resolution. Modules are Solid Snake source files
//! embedded at build time (exactly like the prelude), named by dotted paths (`std.http` lives at
//! `src/std/http.ss`). Resolution walks a program's imports depth first, parses each module file
//! once, and returns the module ASTs in dependency-first order for inclusion ahead of the user
//! program. Design and rationale: `plans/MODULES.md`.

use std::collections::HashSet;
use std::sync::Arc;

use crate::ast::{ASTNode, ASTNodeContainer, SourceId, Span};
use crate::error_reporting::{CompileError, CompileErrorList};
use crate::parser::TokenStream;
use crate::parser::lexer::lex_with_source;
use crate::parser::statement::parse_program;
use crate::preprocessor::preprocess_indentation;
use crate::source_map::SourceMap;

/// Every embedded standard module: dotted name to source text. Closed in v1 (no filesystem
/// search path), so the whole std namespace is auditable and its collision freedom testable.
const STD_MODULES: &[(&str, &str)] = &[
    ("std.http", include_str!("std/http.ss")),
    ("std.testmod", include_str!("std/testmod.ss")),
    ("std.testmod_extra", include_str!("std/testmod_extra.ss")),
];

/// Look a module's source up by dotted name.
pub fn std_module_source(name: &str) -> Option<&'static str> {
    STD_MODULES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, src)| *src)
}

/// Names of every registered module, for registry-wide suite invariants.
pub fn std_module_names() -> impl Iterator<Item = &'static str> {
    STD_MODULES.iter().map(|(n, _)| *n)
}

/// The display name a module's diagnostics use: `std/http.ss` for `std.http`.
fn display_name(module: &str) -> String {
    format!("{}.ss", module.replace('.', "/"))
}

/// Collect the dotted paths of a parsed file's top-level imports.
fn imports_of(nodes: &[ASTNodeContainer]) -> Vec<(String, Span)> {
    nodes
        .iter()
        .filter_map(|n| match &n.node {
            ASTNode::Import { path } => Some((path.join("."), n.span)),
            _ => None,
        })
        .collect()
}

/// Resolve a program's imports to the module ASTs to include, dependency-first, each module
/// exactly once no matter how many import paths reach it. Every included module registers in the
/// source map, so its spans render against its own text under its own name. Any failure inside a
/// module (unknown name, preprocess, lex, parse, or a non-declaration at its top level) is a
/// hard error, never partial inclusion: the prelude cascade bug showed what silently including
/// partial library code does to downstream diagnostics.
pub fn resolve_imports(
    program: &[ASTNodeContainer],
    sources: &mut SourceMap,
) -> Result<Vec<ASTNodeContainer>, CompileErrorList> {
    let mut errors = CompileErrorList::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut included: Vec<ASTNodeContainer> = Vec::new();

    for (name, span) in imports_of(program) {
        include_module(&name, span, sources, &mut visited, &mut included, &mut errors);
    }

    if errors.is_empty() {
        Ok(included)
    } else {
        Err(errors)
    }
}

/// Depth-first inclusion: a module's own imports are included before its declarations, and the
/// visited set makes diamonds (and cycles) include-once. Recursion depth is bounded by the
/// registry size because every module enters `visited` before its imports are walked.
fn include_module(
    name: &str,
    import_span: Span,
    sources: &mut SourceMap,
    visited: &mut HashSet<String>,
    included: &mut Vec<ASTNodeContainer>,
    errors: &mut CompileErrorList,
) {
    if visited.contains(name) {
        return;
    }
    visited.insert(name.to_string());

    let Some(text) = std_module_source(name) else {
        errors.push_error(CompileError::unexpected_error(
            format!("unknown module '{name}': not in the standard module registry"),
            import_span,
        ));
        return;
    };

    let pre = match preprocess_indentation(text) {
        Ok(p) => p,
        Err(mut pre_errors) => {
            // The module registered anyway (below would be too late), so its errors render
            // against its own text.
            let id = sources.add(display_name(name), Arc::new(raw(text)));
            pre_errors.attribute_unowned(id);
            errors.extend(pre_errors.err_iter().cloned());
            return;
        }
    };
    let pre = Arc::new(pre);
    let id = sources.add(display_name(name), pre.clone());

    let mut lex_failed = false;
    let tokens: Vec<_> = lex_with_source(&pre.transformed, id)
        .into_iter()
        .filter_map(|r| match r {
            Ok(t) => Some(t),
            Err(e) => {
                errors.push_error(e.to_compile_error());
                lex_failed = true;
                None
            }
        })
        .collect();
    if lex_failed {
        return;
    }

    let mut stream = TokenStream::new(tokens);
    let (nodes, parse_errors) = parse_program(&mut stream);
    if !parse_errors.is_empty() {
        errors.extend(parse_errors.err_iter().cloned());
        return;
    }

    // Dependencies first, so the included list is in post order.
    for (dep, dep_span) in imports_of(&nodes) {
        include_module(&dep, dep_span, sources, visited, included, errors);
    }

    // A module's top level holds only imports, declarations, and comments: a program has exactly
    // one main, and inclusion order must never carry side effects.
    if let Some(span) = first_top_level_statement(&nodes) {
        errors.push_error(CompileError::unexpected_error(
            format!(
                "module '{name}' has an executable statement at its top level: modules hold only declarations, the program holds the main code"
            ),
            span,
        ));
        return;
    }

    included.extend(nodes);
}

/// The span of the first top-level node that is not an import, declaration, or comment, if any.
fn first_top_level_statement(nodes: &[ASTNodeContainer]) -> Option<Span> {
    nodes.iter().find_map(|node| match &node.node {
        ASTNode::Import { .. }
        | ASTNode::Comment(_)
        | ASTNode::FunctionDef { .. }
        | ASTNode::StructDef { .. }
        | ASTNode::EnumDef { .. }
        | ASTNode::ProtocolDef { .. }
        | ASTNode::ExtendDef { .. } => None,
        _ => Some(node.span),
    })
}

fn raw(text: &str) -> crate::preprocessor::PreprocessResult {
    crate::preprocessor::PreprocessResult {
        original: text.to_string(),
        transformed: text.to_string(),
        rev_offset_map: (0..=text.len()).map(Some).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intermediate_pass1::AnalysisOptions;
    use crate::runner::run_to_string_with_opts;

    /// Run through the full runner pipeline (the only path that resolves imports) in both fold
    /// modes, asserting they agree, per the project convention for source-level tests.
    fn run_both_modes(src: &str) -> String {
        let folded = run_to_string_with_opts(
            src,
            AnalysisOptions {
                fold_constants: true,
            },
        )
        .unwrap_or_else(|e| panic!("folded run failed: {e:?}"));
        let unfolded = run_to_string_with_opts(
            src,
            AnalysisOptions {
                fold_constants: false,
            },
        )
        .unwrap_or_else(|e| panic!("unfolded run failed: {e:?}"));
        assert_eq!(folded, unfolded, "fold modes disagree");
        folded
    }

    #[test]
    fn import_makes_module_declarations_available() {
        let out = run_both_modes(
            "import std.testmod\n\nprint(testmod_double(21))\nlet box = TestmodBox(5)\nprint(box.doubled())\n",
        );
        assert_eq!(out, "42\n10\n");
    }

    #[test]
    fn transitive_and_diamond_imports_include_once() {
        // std.testmod_extra imports std.testmod itself, and the program imports both: the
        // diamond must include std.testmod exactly once (a second inclusion would be a
        // duplicate-definition error), and transitive declarations are visible.
        let out = run_both_modes(
            "import std.testmod_extra\nimport std.testmod\n\nprint(testmod_quad(3))\nprint(testmod_double(3))\n",
        );
        assert_eq!(out, "12\n6\n");
    }

    #[test]
    fn unknown_module_is_a_compile_error() {
        let failure = crate::runner::compile("import std.nosuch\n\nprint(1)\n")
            .err()
            .expect("unknown module must not compile");
        let rendered = format!("{:?}", failure.errors);
        assert!(
            rendered.contains("unknown module 'std.nosuch'"),
            "got: {rendered}"
        );
    }

    #[test]
    fn import_inside_a_block_is_rejected() {
        let failure =
            crate::runner::compile("def f():\n    import std.testmod\n    return 1\n\nprint(f())\n")
                .err()
                .expect("block-level import must not compile");
        let rendered = format!("{:?}", failure.errors);
        assert!(
            rendered.contains("top level"),
            "expected a top-level-only error, got: {rendered}"
        );
    }

    #[test]
    fn user_collision_with_module_definition_errors() {
        // Flat v1 namespace: redefining an imported module's function is a hard error, anchored
        // at the user's definition (which file attribution names as the user file).
        let failure = crate::runner::compile(
            "import std.testmod\n\ndef testmod_double(x: Int) -> Int:\n    return x\n\nprint(1)\n",
        )
        .err()
        .expect("collision must not compile");
        let rendered = format!("{:?}", failure.errors);
        assert!(
            rendered.contains("already defined"),
            "expected a duplicate-definition error, got: {rendered}"
        );
    }

    #[test]
    fn module_top_level_statements_are_detected() {
        // The declarations-only rule for module files, tested through the extracted check since
        // registry fixtures are deliberately valid.
        let pre = preprocess_indentation("def ok():\n    return 1\n\nprint(1)\n")
            .expect("preprocess");
        let tokens: Vec<_> = lex_with_source(&pre.transformed, SourceId::UNATTRIBUTED)
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let mut stream = TokenStream::new(tokens);
        let (nodes, errors) = parse_program(&mut stream);
        assert!(errors.is_empty());
        assert!(
            first_top_level_statement(&nodes).is_some(),
            "the print statement must be detected as executable"
        );
    }

    /// Registry-wide invariant in the spirit of `prelude_parses_without_errors`: every embedded
    /// module preprocesses, lexes, and parses clean, and holds only declarations. A broken
    /// registry file must fail here by name, never as downstream nonsense in user compiles.
    #[test]
    fn every_std_module_parses_clean() {
        for name in std_module_names() {
            let mut sources = SourceMap::new();
            let mut visited = HashSet::new();
            let mut included = Vec::new();
            let mut errors = CompileErrorList::new();
            include_module(
                name,
                Span::default(),
                &mut sources,
                &mut visited,
                &mut included,
                &mut errors,
            );
            assert!(
                errors.is_empty(),
                "std module '{name}' failed inclusion: {errors:?}"
            );
            assert!(!included.is_empty(), "std module '{name}' included nothing");
        }
    }
}
