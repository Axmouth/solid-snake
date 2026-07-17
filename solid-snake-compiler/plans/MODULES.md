# Static imports: assessment and design

**Status: ASSESSED, design chosen, not yet built.** This is Step 0 of the HTTP arc (`plans/HTTP.md`)
and the seed of standard library assembly. It fixes how `import std.http` should work, what
"correctly" demands from the compiler, and the order to build it in. Meant to be read cold.

## How compilation is shaped today, and why it matters here

One source string flows through preprocess (indentation), lex, parse, then analysis. The prelude
is the existing precedent for library code: `prelude.ss` is embedded at build time, parsed
separately into its own AST, and prepended to the user's AST inside `analyze_ast_with_opts` before
any pass runs. Everything downstream (method hoisting, declaration collection, conformance checks,
scope maps, monomorphization) operates on that one combined AST in one flat namespace. Duplicate
declarations are already detected during collection.

Two consequences matter for modules:

- **Inclusion by AST concatenation is proven.** The prelude shows that separately parsed sources
  combine cleanly at the AST level, with generics monomorphizing across the boundary for free
  because there is no boundary after concatenation. Modules can ride the identical path.
- **Diagnostics assume a single file, and that assumption is already broken.** `Span` carries line,
  column, and byte offsets but no notion of which source they index. Rendering maps every span
  onto the user's preprocessed source. Prelude nodes carry spans into `prelude.ss`, so any
  diagnostic anchored on a prelude span underlines unrelated user text today. It has stayed a
  fringe annoyance only because the prelude is small and its errors rare. A standard library
  changes that: a user handing the wrong type to `http_serve` should see an error that points into
  their code and, where relevant, into `std/http.ss` by name, not garbage. File attribution is not
  polish, it is the load-bearing half of this step.

## Approaches considered

**Text splicing (concatenate module sources before preprocessing): rejected.** It is the moral
equivalent of `#include`: spans collapse into one synthetic file, duplicate inclusion needs string
level guards, and a parse error in one module smears across the whole compilation. The prelude
cascade bug (Bug 8 in `plans/KNOWN_BUGS.md`, where one bad comment produced fifty nonsense errors)
is exactly what this approach institutionalizes.

**Namespace-aware modules (qualified names, per-module scopes): deferred.** Correct endgame, but it
rebuilds name resolution, and nothing in the HTTP arc needs it. The v1 surface is chosen so it can
arrive later without breaking `import std.http`.

**AST-level inclusion over a source map: chosen.** Imports resolve to embedded module sources,
each parsed once into its own AST, concatenated in deterministic order ahead of the user AST,
prelude first. Analysis is untouched. The new work concentrates where it belongs: resolving the
import graph, and making every span know its file.

## The design

### Source identity

A compilation carries a source map: an ordered list of entries (name, source text), such as
`prelude`, `std/http.ss`, `main`. Each source is assigned a base byte offset and a base line in a
single virtual coordinate space, sized so ranges never overlap. When a module (or the prelude) is
lexed, its token spans are shifted by its base, which is one adjustment in the lexer extras rather
than a change to `Span` itself. `Span` stays a plain `Copy` struct, and all existing span
arithmetic keeps working blindly.

Rendering reverses the mapping: find the entry whose range contains the span's offset, subtract
the base, and report against that entry's text under that entry's name. The single-file fast path
(no imports) degenerates to today's behavior with the prelude finally attributed correctly, which
fixes the standing misattribution for free. The plain-text diagnostic path (`plain_message`, used
by tests and WASM) gains the file name in its prefix.

This is the classic compiler source-map shape (one global offset space, per-file bases), picked
over adding a file id to `Span` because `Span` appears in every AST node and error, is `Copy`,
`Ord`, and `Default`, and threading a file id through every construction site is a large diff with
no additional power.

### Module registry and resolution

Standard modules live as `.ss` files in the compiler tree (`src/std/http.ss`), embedded at build
time in a static registry mapping dotted name to source, `std.http` to `std/http.ss`. Resolution
walks the user AST's top-level `Import` nodes depth-first, parsing each module once (a visited set
keyed by module name), collecting each module's own imports the same way, and emitting a
post-order inclusion list, dependencies ahead of dependents, order fully determined by import
order in the sources. Cycles are broken by the visited set and are legal, since a flat namespace
gives inclusion-once the same meaning regardless of order. Unknown module names are a compile
error on the import's span.

Module files obey one structural rule the prelude already follows by convention: the top level
holds only imports, declarations (`def`, `type`, `protocol`, `enum`, `extend`), and comments.
Executable top-level statements in a module are a compile error, because a program must have
exactly one main and no import-order-dependent side effects.

A lex or parse error inside a module is a hard compile failure naming the module, never partial
inclusion. The prelude's silent tolerance of its own parse errors (the sharp edge behind Bug 8)
gets removed in the same stroke: the prelude joins the registry as the implicit always-included
member, and every registry member gets a parses-clean test in the style of
`prelude_parses_without_errors`.

### Surface syntax

`import` becomes a keyword token. `import std.http` is a statement whose argument is a dotted
path, valid only at the top level of a file, rejected inside any block with a specific error.
Selective import (`from std.http import Request`) and qualified access (`http.serve`) are
syntactically foreclosed on nothing: `from` and dotted expression access can be added later
without touching v1 programs.

### What v1 explicitly does not do

- No qualified names, no aliasing, no selective import. Flat namespace, collision errors naming
  both defining files (the source map makes the attribution nearly free).
- No privacy enforcement. Convention: a leading underscore marks a name internal to its module,
  enforced later when namespaces exist. Intrinsic declarations (double underscore) stay prelude
  only.
- No user-filesystem module search path. The registry is compiled in. The import syntax and
  resolver are written so a search path is an additive backend later, which is also the seam where
  separate compilation could eventually land.

## Things to verify during the build, recorded so they are not lost

- **Statement id uniqueness.** The prelude AST and the user AST are parsed with independent
  counters, so their statement ids already collide before concatenation, and modules add more
  colliding ranges. Either downstream passes provably never require global uniqueness (in which
  case document that at the concatenation site), or ids get renumbered when the combined AST is
  assembled. Do not assume the current prelude arrangement is sound by accident of usage.
- **Preprocessing per module.** Each module preprocesses independently (indentation is per file),
  so the reverse offset map used by rich rendering becomes per source entry. The `CompileFailure`
  carrier grows from one preprocessed source to the source map.
- **Golden invariance.** Import-free compilation must stay byte-for-byte identical, including
  function ids and constant pool order. The existing goldens are the proof harness, run in both
  fold modes.

## Build order

1. **Source map under diagnostics.** Introduce the entry list and base-offset scheme, shift
   prelude spans onto it, and teach both renderers (rich and plain) to attribute files. No syntax
   yet. Payoff on day one: prelude-span diagnostics become correct for the first time, with a test
   pinning a prelude-attributed error.
2. **Import syntax and resolution.** Token, parse, AST node, top-level-only enforcement, the
   registry with a trivial `std.testmod` fixture, DFS resolution with include-once and cycle
   tolerance, declarations-only enforcement for modules, loud module parse failures. Source tests
   for each rule and for collision errors naming both files.
3. **Promote the prelude into the registry** as the implicit member, removing its silent error
   path.
4. **Ship it under the HTTP arc**, whose `std.http` is the first real module and whose acceptance
   criterion 0 (`plans/HTTP.md`) is the completion gate.
