# Static imports: assessment and design

**Status: BUILT (v1). Steps 1 through 3 are DONE: source identity, import syntax and resolution, and loud prelude failures. Step 4, std.http as the first real module, proceeds under plans/HTTP.md.** This is Step 0 of the HTTP arc (`plans/HTTP.md`)
and the seed of standard library assembly. It fixes how `import std.http` should work, what
"correctly" demands from the compiler, and the order to build it in. Meant to be read cold.

## The design at a glance

Everything below argues the choices. This is the resulting shape, in pipeline order.

1. **Surface.** `import std.http`, a dotted path, legal only at the top level of a file. Version 1
   is one flat namespace: importing makes the module's names visible everywhere, a name defined
   twice anywhere in the included set is a hard compile error, and nothing shadows. Python's
   conventions are the north star for the import surface: the endgame `import std.http` binds the
   module for qualified access (`http.serve(...)`), with `as` aliases and `from std.http import
   Request` alongside. V1's flat visibility therefore corresponds to Python's `from module import
   *` and is explicitly transitional: when namespaces land, `import` tightens to Python
   semantics, a deliberate breaking change made while pre-alpha rather than a novel convention
   kept forever.
2. **Registry.** Module name maps to a list of embedded source files, one file per module in v1.
   The prelude is the implicit always-included member. Every registry file has a parses-clean
   test, and a lex or parse error in any included file is a hard compile failure naming the file,
   never partial inclusion.
3. **Resolution and inclusion.** After parsing the user program, walk its imports depth first,
   parse each module file once (visited set, cycles tolerated), and concatenate ASTs in
   deterministic post order: prelude, modules with dependencies first, user program last. Build
   the frontier table at the same moment: per file, its name, owning module, and contiguous
   top-level item range. Module files must contain only imports, declarations, and comments.
4. **Source identity.** A source map holds one shared entry per file (name, text behind an
   `Arc<str>`, preprocessing offset map). `Span` gains a `source: SourceId` integer stamped by the
   lexer, so every span is self-describing and file-local coordinates never shift. Id zero means
   synthesized, rendered spanless. Renderers resolve ids through the map and name the file.
5. **Analysis.** Unchanged in v1: one combined AST, flat global name maps, duplicate detection at
   collection now with file attribution. The forward-looking invariant is the resolver chokepoint,
   `resolve(file, name)` returning a symbol id with a constant scope function in v1, so
   namespacing later edits the scope function only. Per-file import lists are retained as the
   future scope-set input.
6. **Invariants.** An import-free program compiles byte for byte as today, proven by the goldens
   in both fold modes. Reachability-based lowering (compile only what main reaches) is a recorded
   follow-up, not part of v1.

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

`Span` gains a `source: SourceId` field, a small integer indexing a source registry the
compilation carries: one shared entry per file (`prelude`, `std/http.ss`, `main`) holding the
file's display name, its text behind an `Arc<str>`, and its preprocessing offset map. The
expensive shared data lives exactly once per file in the registry and is referenced by copyable
id from every span, so `Span` stays `Copy`, `Ord`, and cheap, while line, column, and byte
offsets stay file-local, meaning every existing site that prints or compares span coordinates
remains correct with no changes. The lexer stamps the id once per file (one field in the lexer
extras), and every derived span inherits it through ordinary copying.

`SourceId` zero is reserved for unattributed spans: compiler-synthesized nodes (desugaring,
default spans) render as spanless messages rather than underlining whichever file they happen to
collide with. Diagnostics look the entry up by id and report against that file's own text under
its own name. The no-import fast path degenerates to today's behavior with the prelude finally
attributed correctly, which fixes the standing misattribution for free. The plain-text diagnostic
path (`plain_message`, used by tests and WASM) gains the file name in its prefix.

A single virtual offset space with per-file base offsets (the rustc-style source map) was
considered and rejected: it keeps `Span` untouched, but every site that formats a span without
going through the reverse lookup silently leaks virtual coordinates, and synthesized default
spans silently attribute to whichever file owns offset zero. Those failures are runtime-silent
and discovered one confusing diagnostic at a time. The field approach inverts that: adding a
field to `Span` makes every struct-literal construction site a compile error until handled, so
the compiler itself enumerates the full audit surface, and a missed site is impossible rather
than invisible. `Arc` over `Rc` for the registry entries because the clone count is per file,
not per span, so the atomic cost is nil, and it stays neutral to future parallel compilation and
the WASM host.

### Precedents, and where the namespacing risk actually lives

The worry that merging ASTs bakes in an inherent namespacing flaw deserves a direct answer,
because there is a way to build this wrong, it is just not the merge. Collisions and visibility
are handled wherever name resolution happens. If resolution is one centralized step mapping
(file, name) to a symbol id, per-module collision handling falls out of per-file scope sets no
matter how the trees are stored. If resolution is string lookups against a global map scattered
across pass1 call sites, separate ASTs do not save it, every site still has to become scope
aware. The architectural commitment that matters is the resolver chokepoint, not the container.
Separate ASTs already exist here in the trivial sense, the prelude, each module, and the user
program parse independently, and merging is concatenating an item list, which loses nothing once
every span carries its file.

Mature compilers agree on the shape. Within a program or unit, per-file parse trees feed one
global analysis with scoped resolution over global symbol ids. Rustc analyzes a whole crate
together, resolution is crate-global over DefIds with per-module scopes, there is no per-module
lowering or intra-crate link step, and parallelism comes from codegen units partitioned after
analysis at roughly function granularity. Go merges all files of a package into one flat package
scope where cross-file collisions are compile errors, exactly this design's v1 at package
granularity. Zig analyzes the whole program with per-scope resolution and lazily compiles only
referenced declarations, the reachability idea above running in production. TypeScript checks a
program-wide symbol table with per-file scopes and no link step. Separate lowering with symbolic
references and a resolve step is the library-distribution boundary everywhere it appears, OCaml
compiles each unit against frozen .cmi interfaces, C++20 modules against BMIs, the JVM and C#
resolve symbolic references at load or link, and each pays with interface freezing and an
optimization wall at module edges that then needs recovery machinery (flambda, LTO) to inline
across. For std modules embedded in the compiler and compiled with the program at the measured
tens of thousands of lines per second, that trade buys nothing today.

The obligations that keep v1 free of workaround debt, stated as invariants: name resolution goes
through one chokepoint shaped `resolve(file, name)` returning a symbol id, with v1's scope
function constant so the namespacing upgrade edits the scope function and nothing else. Symbol
ids are the currency after resolution, which functions and type descriptors already nearly
satisfy. Import lists are parsed per file and retained even though v1 uses them only for
inclusion, since they are the future scope-set input.

### The compilation model: keep flattening, and why

Whether to keep combining everything into one AST deserves an explicit answer, because per-module
compilation units with a link step (lower each module against symbolic references, then a resolve
pass patching function and descriptor ids before optimization) is the road most compilers
eventually walk. The answer for now is to keep flattening, for a structural reason rather than
laziness: the natural parallelism unit here is the function, not the module. The pipeline is
already two-phase, cheap serial declaration collection followed by expensive per-body lowering,
and once global ids are assigned, function bodies lower independently of each other. Parallel
lowering therefore needs no module boundary at all, just a worker pool over function bodies and a
shared deduplicated worklist for monomorphization instances discovered mid-lowering. A relocation
layer would buy separate caching of compiled modules, not parallelism, and is worth revisiting
only if measured compile times demand it. Nothing in flattening forecloses it: the seam sits
exactly where the id tables freeze after collection.

### Collisions under the flat namespace

What happens when two included modules both define `derp`: a hard compile error, never shadowing
or last-one-wins. The declaration collectors already reject duplicates, the merge happens before
collection, and the span's `SourceId` attributes the error to the colliding definition's file.
Naming the first definition's site too needs the collectors to retain first-declaration spans
(the overload and layout registries do not today) plus a two-span diagnostic, so it rides with
the processing-stack milestone rather than v1; the v1 error is correctly attributed to the
second site and names the colliding symbol.
This covers every pairing the same way: user against module, module against module, module
against prelude, including collisions through a module the program never directly imported, since
wholesale inclusion puts every transitive name in the one namespace.

That last case is the flat model's real wart: two modules cannot even share a private helper
name. It is acceptable for v1 because the registry is closed, compiler-embedded std code only, so
we author both sides of every possible module collision and a test can assert the whole std
namespace is collision-free as a suite invariant. Users collide only their own names against std,
which the attributed error makes obvious and locally fixable. Public std names carry their module
flavor (`http_serve`) and internals take the underscore convention, discipline that is not wasted
later since public names must stay unique across std forever anyway or the namespacing transition
would break programs.

When namespacing lands, the flat rule is replaced by per-file visibility sets over one global
symbol table: every declaration gets a symbol id regardless of name, each file resolves names
through its own set (own declarations, imports' public names, the prelude), two modules may then
both define `derp`, a file importing both gets an ambiguity error at the use site rather than at
inclusion, and module privates stop occupying any shared space at all. Per-file resolution needs
to know which file each node came from, which the span's `SourceId` already answers, so the
source-identity work is also the first brick of namespacing.

### Visibility versus inclusion

Refined imports (`from std.http import Request`, or compiling only what a program uses) look like
one feature and are two. What names a file can see is a name-resolution feature, and when it
arrives it should be per-file visibility sets filtering one global symbol table, never per-module
scopes holding foreign AST. What code gets compiled is a reachability question, and import lists
are the wrong pruning mechanism for it anyway: a library function legitimately calls helpers its
importer never named. The correct split, which this design leaves open: inclusion stays wholesale
at the AST level, and a reachability pass at lowering time walks the call graph from main and
lowers only what is reached. Generic functions already behave exactly this way (instances lower
only when used), so the pass extends an existing behavior to non-generic functions rather than
inventing a mechanism, and it pays off even for wholesale imports of a large module. With that in
place, selective import syntax becomes a pure visibility feature whenever namespacing lands.

### Files versus modules, and the frontier table

A module and a file are different units and the design keeps them distinct. A module is the
import and name-resolution unit (`std.http`), and may eventually span several files that share
the module's namespace, the way Go packages do. A file is the lexical unit: one source text, one
`SourceId`, one clean scope boundary. The registry therefore maps module name to file list, one
file per module in v1, and nothing in the surface syntax changes when a module grows a second
file.

The merged program carries an explicit frontier table alongside the item list: per file, its
name, its owning module, and the contiguous range of top-level items that came from it. This is
the right home for item-granularity concerns, enforcing the declarations-only rule per module
file, feeding the future per-file scope sets, and letting method hoisting record origins when it
rewrites the list. A side table is preferred over in-band frontier marker nodes because hoisting
and any future item-list rewrite would invalidate in-band markers positionally, while a table is
updated at the one place the list is rebuilt.

The frontier table was also evaluated as a replacement for span-level attribution, stamping
errors with the file currently being processed instead of adding `SourceId` to `Span`. It nearly
works: a `current_source` on the analysis context, updated at frontier crossings, with
monomorphization worklist entries recording their origin at enqueue time. Rejected for
attribution because the stamp describes the processor's position while attribution needs the
datum's origin, and they diverge exactly where good diagnostics are headed: an error in user code
whose secondary label points into a std declaration crosses files inside one diagnostic, and
every future pass that processes items out of file order (parallel lowering, deferred checks)
must maintain the stamp or misattribute silently. The span field pays once, at construction
sites the compiler itself enumerates; the stamp pays forever, silently, at every restructure.
Rustc, Clang, and Roslyn all make the location datum self-describing, none attribute by
processing context, and they quote locations far from where the walker stands for the same
reason we will.

### The processing stack: the second layer, not an alternative

A file stack in the analysis context, pushed when processing crosses a frontier or enters a
lowered instance and popped on return, was evaluated as a replacement for span-level attribution
and turned out to be something better: the complementary half of a complete diagnostics story.
The span answers where a piece of text lives. The stack answers what the compiler was doing when
something broke. Neither can do the other's job: a stack (or any single stamp) cannot express a
diagnostic whose spans sit in two files, and misattributes errors raised from spans recorded in
another file, while a span cannot explain that an ICE with no usable span happened while
compiling a particular std instance.

The grown form of the stack is the instantiation backtrace, as in rustc's "required from here"
chains: a type error inside a monomorphized std body also pointing at the user call site that
requested the instantiation. That rendering quotes spans from two files in one diagnostic, which
is exactly what self-describing spans enable, so the layers compose. The stack costs no new
plumbing (the analysis context already threads everywhere, so it is a field, push sites at
frontier and instantiation boundaries, and a guard type enforcing the pop), and per-symbol origin
records fall out of the frontier table for the passes shaped like queries rather than walks.

Sequencing: v1 ships the span field, because attribution correctness is the live bug and the span
is the layer nothing else replaces. The processing stack is the named follow-up, landing with
monomorphization backtraces as the diagnostics-quality milestone, consuming the frontier table
and the self-describing spans already in place.

### Why provenance lives in the span, not in a context

An alternative to the `SourceId` field: thread a context carrying the current file down the
passes, consulted when constructing errors. Rejected because a context tracks the processing
position while attribution needs the provenance of the datum, and the two part ways constantly:
method hoisting relocates bodies before any pass runs, constant folding copies and merges spans
across statements, desugaring fabricates nodes around moved ones. Context-carried provenance must
be maintained through every such motion and misattributes silently when one site forgets, the
same failure class as the rejected offset scheme. A field in the span survives arbitrary code
motion because copying the data copies the attribution. The one place a passed-down handle is
right is rendering, where the registry is handed to the reporter to resolve ids into names and
text.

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

- **How far pass1 is from the resolver chokepoint.** Audit where names currently resolve to
  functions, types, and protocols. If lookups already funnel through a few sites, formalizing the
  chokepoint is cheap and v1 should do it. If they are scattered, v1 may keep the flat global
  maps and the audit list becomes the namespacing arc's opening work item, recorded rather than
  discovered twice.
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

1. **Source identity under diagnostics. DONE.** `SourceId` on `Span` stamped by
   `lex_with_source`, the `SourceMap` of Arc'd entries carried by `CompileFailure` (prelude
   registered first, user program second, so the well-known ids hold by construction), both
   renderers attribute through the map (`report_error_attributed`, `plain_message_in`), and
   unattributed spans render spanless. Verified live: the misattribution specimens now render as
   `prelude:434:9` against the prelude's own text. Pinned by
   `prelude_spans_carry_the_prelude_source_id` and `user_errors_attribute_to_the_named_user_file`.
2. **Import syntax and resolution.** Token, parse, AST node, top-level-only enforcement, the
   registry with a trivial `std.testmod` fixture, DFS resolution with include-once and cycle
   tolerance, declarations-only enforcement for modules, loud module parse failures. Source tests
   for each rule and for collision errors naming both files.
3. **Promote the prelude into the registry. DONE in effect:** the silent error path is removed
   (`prelude_ast` returns a loud single error naming the first prelude parse failure, surfaced
   as an internal compiler error), the prelude registers first in every compilation's source
   map, and parses-clean guards cover the prelude and every registry module. Folding the
   prelude's inclusion path into `include_module` itself can ride with a later cleanup.
4. **Ship it under the HTTP arc**, whose `std.http` is the first real module and whose acceptance
   criterion 0 (`plans/HTTP.md`) is the completion gate.

## Version 2 plan: per-file visibility (Python-faithful imports)

V1 is one flat namespace. V2 makes `import` behave like Python: a module is bound for qualified
access, only explicitly imported names enter a file unqualified, and a module's own names stop
leaking into every other file. This is the "get imports right" arc. It rests entirely on the
resolver becoming file-aware, which the design was shaped for (the `SourceId` on every span, the
frontier table, and the retained per-file import lists are the inputs).

### The opening move: the resolver-chokepoint audit

Before any feature, find where names resolve to symbols today. V1 resolution is scattered or
centralized, and which one decides whether V2 is a clean edit or an excavation (recorded as a
verify item earlier in this doc). The audit lists every site that maps a name to a function, type,
protocol, or variable, and classifies each as already-through-a-chokepoint or ad-hoc. The output is
either "formalize the chokepoint, it is nearly there" or "here is the list of sites to route
through it first." No V2 syntax lands until this is known.

### Acceptance criteria (v2)

1. **A file sees only what it should.** A name defined in module A is not visible unqualified in
   module B or in the user program unless imported. The prelude stays implicitly visible
   everywhere (it is the core). Proven by a test where two modules define the same private helper
   name and both compile, which is a hard error under v1 and must succeed under v2.
2. **Qualified access works.** After `import std.http`, the module's public names are reachable as
   `http.name`. The dotted access parses and resolves to the module's symbol. Unqualified use of an
   unimported module name is an undefined-name error attributed to the using file.
3. **Selective import works.** `from std.http import Request, Response` brings exactly those names
   into the file unqualified, and nothing else. Importing a name a module does not export is an
   error naming the module.
4. **Aliases work.** `import std.http as h` binds the qualifier to `h`. `from ... import X as Y`
   binds `Y`.
5. **Ambiguity is a use-site error, not an inclusion error.** Two modules both defining `derp`,
   both imported unqualified into one file, is not a collision at inclusion (v1's behavior) but an
   ambiguity error at the use of `derp`, or is disambiguated by qualification. This is the concrete
   payoff of per-file scopes over the flat namespace.
6. **Privacy has a rule.** A module's names are public unless marked internal (the leading
   underscore convention, or an explicit marker decided during the build). Internal names are
   never importable or qualified-accessible from outside the module.
7. **The break from v1 is deliberate and clean.** V1's flat visibility was `from module import *`.
   V2 tightens `import std.http` to Python semantics, which is a breaking change made while
   pre-alpha, recorded as intended. Every example and std module updates to the new import forms in
   the same arc, and the goldens re-bless where the change is legitimate.

### Design core: per-file scope sets over one global symbol table

Every declaration keeps its global symbol id (functions and type descriptors already have ids).
Resolution becomes `resolve(file, name)`: consult the file's own declarations, then the names its
imports make visible (qualified bindings, selectively imported names, aliases), then the prelude.
The combined AST stays one flat item list, and the frontier table says which file each item came
from, so the scope function is built per file from the retained import lists. Nothing about
inclusion changes; only name resolution gains the file dimension. This is the resolver chokepoint
with a non-constant scope function, exactly the invariant v1 was built to preserve.

### Build order (v2)

1. The resolver-chokepoint audit. Its result gates the rest.
2. Symbol ids as the post-resolution currency, and per-file scope sets constructed from the
   frontier table and import lists (still admitting everything, to prove the plumbing with no
   behavior change).
3. Qualified access (`import std.http` binds `http`, `http.name` resolves). Then unqualified use of
   an unimported module name becomes an error.
4. Selective import and aliases (`from ... import`, `as`).
5. Ambiguity as a use-site error, and the privacy rule.
6. Migrate examples and std modules to the new forms, re-bless goldens, multi-angle review, close.

### Honest limits and risks

The audit may reveal resolution is scattered enough that step 2 is itself a sizable refactor, in
which case it becomes its own sub-arc before any syntax. Qualified access needs dotted-name
resolution that does not collide with field access (`a.b` where `a` is a value versus a module
qualifier), which the resolver must disambiguate by whether the head is a bound module qualifier.
Recorded so the build starts with eyes open.
