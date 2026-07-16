# Syntax polish backlog

Cosmetic and consistency second-guesses about the surface syntax that carry no semantic weight, parked
so they survive and can be batched into a single deliberate polish pass rather than churning the whole
example and test corpus one keyword at a time. Nothing here is committed work, and none of it blocks
features. Meant to be read cold.

## `fn` to `def` (DONE)

Functions and methods are declared with `def`, matching the Python-flavored surface (colon-and-indent
blocks, `case`, `@decorator` lines). The keyword was `fn` until the migration pass; `def` is now the only
spelling and `fn` is an ordinary identifier with no special handling anywhere. The project has no users
and no released version, so nothing carries a compatibility alias or a legacy diagnostic: the language is
simply defined with `def`.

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
