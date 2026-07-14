# Syntax polish backlog

Cosmetic and consistency second-guesses about the surface syntax that carry no semantic weight, parked
so they survive and can be batched into a single deliberate polish pass rather than churning the whole
example and test corpus one keyword at a time. Nothing here is committed work, and none of it blocks
features. Meant to be read cold.

## `fn` versus `def`

The function keyword is `fn` (added in `6902ebf`, "Add fn, return, -> tokens", 2026-06-28, the same
commit that gave functions their own token, so no `def` ever existed to migrate from). This cuts against
the grain a little. The language is a Python-flavored surface (colon-and-indent blocks, `case`,
`@decorator` lines), where `def` would read more at home, while `fn` is the Rust and Swift spelling that
suits the low-level VM half of the project but sits oddly against the Python surface. So the
inconsistency is real, not imagined.

Assessment: not worth churning on its own. It is a pure lexer-and-docs rename with no semantic effect,
but it touches the prelude, every example, and a large amount of test source, and buys only taste. Lean
is to leave `fn` as is. If it keeps nagging, batch it here into a single polish pass. A dual-spelling
period (lexer accepts both, corpus migrates opportunistically) is possible but carries its own "which is
canonical" cost and is probably not worth it. Because functions have had exactly one spelling since day
one, a future swap stays a clean one-token rename.

## How to use this doc

Add an entry when a keyword or surface choice feels off but changing it is cosmetic and disruptive out of
proportion to the gain. When enough accumulate, do one polish pass that rewrites the corpus once. Keep
semantic or grammar-shaping questions out of here; those belong in their own plan docs.
