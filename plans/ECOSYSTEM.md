# Ecosystem and demo backlog

Captured ideas for outward-facing surface and tooling. The web demo, the clickable examples
gallery, the GitHub Pages workflow, and the Lisp interpreter example are now BUILT (see below);
the rest remain ideas. Priority is lower than the language and runtime arcs, but they are cheap wins for
visibility once the pieces they need exist.

- **Web demo on GitHub Pages.** The compiler already has a WASM-friendly path (`run_to_string`
  and `run_streaming` in `runner.rs`, output through a host callback sink). Build a static page
  that compiles and runs Solid Snake in the browser, host it on GitHub Pages, and link it from the
  README. The streaming sink already exists for live output.
- **Runnable examples in the demo.** A clickable list down the side of the page, one entry per
  `examples/*.ss` program. Clicking an entry loads that example's source into the editor or prompt
  and runs it, so the examples double as an interactive gallery. The golden harness already keeps
  them correct, so they are a trustworthy source, and the list can be generated from the examples
  directory rather than hand-maintained.
- **A Lisp interpreter example.** A small Lisp (or similar) interpreter written in Solid Snake, as
  a showcase program that exercises recursion, enums or tagged data, string parsing, and the
  collections. Good stress test for the language surface and a compelling demo entry. Wants the
  growable buffer or decent string handling first (parsing and printing s-expressions), so it
  pairs naturally with the Bytes/buffer arc.
- **A tested language guide (a book).** A tutorial and reference for the language, in the shape of
  the Rust book: prose chapters with runnable code snippets. The snippets must be compiled and run
  by the test suite (each with its expected output, like the golden examples), so the guide cannot
  drift ahead of or behind the compiler. Extract the snippets from the book source and run them
  through the same runner the goldens use, failing the build when a snippet stops compiling or its
  output changes. This keeps documentation honest by construction and doubles as broad coverage of
  the language surface. Wants a stable-enough surface to be worth writing against, so it trails the
  core language arcs, but the harness (extract, compile, run, compare) is cheap and can start small
  with a handful of chapters.

Related non-plan item: the working branch `parser-refactor` should merge to `main` eventually
(the name is long obsolete). Everything is committed and green. Do it as a clean checkpoint,
squashing early verbose commit bodies at merge time per the HANDOFF note.
