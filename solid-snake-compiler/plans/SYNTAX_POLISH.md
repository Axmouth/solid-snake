# Syntax polish backlog

Cosmetic and consistency second-guesses about the surface syntax that carry no semantic weight, parked
so they survive and can be batched into a single deliberate polish pass rather than churning the whole
example and test corpus one keyword at a time. Nothing here is committed work, and none of it blocks
features. Meant to be read cold.

## `fn` to `def` (DECIDED: migrate)

The function keyword is `fn` (added in `6902ebf`, "Add fn, return, -> tokens", 2026-06-28, the same
commit that gave functions their own token, so no `def` ever existed to migrate from). The language is a
Python-flavored surface (colon-and-indent blocks, `case`, `@decorator` lines), where `def` reads more at
home; `fn` is the Rust and Swift spelling that suits the VM half but sits oddly against the surface.

Decision: migrate to `def` for functions and methods, like Python. Because functions have had exactly
one spelling since day one, the swap is a clean one-token rename: the lexer keyword, the prelude, the
examples, the test source corpus, and the plan docs' code samples, flipped in one pass. No dual-spelling
period; `fn` stops parsing when the pass lands, so there is never a "which is canonical" ambiguity.
Protocol method signatures and `extend` blocks use the same keyword and migrate with it. Not yet
executed; batch it with the next corpus-wide pass or run it standalone when convenient.

## Source file extension: `.ss` and `.solid`

The CLI never checks the extension (`fs::read_to_string` on whatever path is given), so any extension
already runs; "valid" is purely convention. `.ss` is the corpus convention today; `.solid` is more
distinctive and self-describing. Both are fine to accept informally. Keep exactly one canonical for the
repo corpus so tooling globs (the planned golden-test harness over `examples/*.ss`) stay simple. If the
canonical ever flips to `.solid`, that is a rename-only pass plus the README and harness glob.

## How to use this doc

Add an entry when a keyword or surface choice feels off but changing it is cosmetic and disruptive out of
proportion to the gain. When enough accumulate, do one polish pass that rewrites the corpus once. Keep
semantic or grammar-shaping questions out of here; those belong in their own plan docs.
