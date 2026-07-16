# Test harness: tests written in Solid Snake, run by the toolchain

Tests as ordinary Solid Snake functions marked with a decorator, discovered and executed by the
CLI, so the prelude and the eventual standard library are tested in the language itself instead of
through Rust-side source strings. Design persisted ahead of implementation. Meant to be read cold.

## Shape

```
@test
def splits_on_separator():
    let parts = split("a,b,c", ",")
    assert_eq(len(parts), 3)
    assert_eq(parts[0], "a")

@test
def missing_file_is_not_found():
    match read_file("absent.txt"):
        case Ok(c):
            fail("expected an error")
        case Err(e):
            assert(e.is_not_found(), "expected NotFound")
```

- `@test` is the first member of the flat hint-decorator family that `plans/DECORATORS.md`
  reserved (unknown decorators error today, so adding it is a strict widening).
- Assertions are prelude functions (`assert(cond, msg)`, `assert_eq` overloads per scalar type,
  `fail(msg)`), not syntax.
- The runner is host-side: `solid-snake test file.ss` (or a `--test` flag) compiles once, then runs
  each `@test` function instead of main. Full self-hosting of the runner itself needs first-class
  function values to enumerate and invoke tests from language code, so that half waits; "tests in
  the language" does not.

## How a failure is signaled

There are no exceptions, and errors-as-values would make every test signature `-> Result` noise.
Decision: a deliberate abort. A failing assertion prints what failed (with the values, for
`assert_eq`) and stops the test through a dedicated `__abort` builtin that returns a VM execution
error. The runner treats any execution error as that test failing, an unexpected trap included,
which is exactly the semantics wanted: a test that corrupts memory fails rather than passing
silently.

## Isolation

One compile, one fresh executor per test. Bytecode, constants, function metas, and descriptors are
reusable artifacts, so a fresh `VmInterpretedExecutor` per test costs almost nothing and buys full
isolation: a trapped or leaky test cannot poison the next one. The runner invokes the test's
function id directly (the function table already maps names to entries), with top-level
statements... run once before each test? No: a test file's top level is not executed at all under
the runner, matching how main is skipped. Shared fixtures are ordinary functions tests call.

## Capabilities

Tests default to `Denied` everything, like every embedding. Seeding goes through decorator
arguments, which already parse (`key = value`):

```
@test(files = "fixtures")
def reads_config(): ...
```

The exact seeding surface is open (named fixture sets registered host-side, or a convention like a
`fixtures/` directory mapped into the virtual filesystem). Scripted network connections the same
way when a test needs them. Until decided, tests that need capabilities stay Rust-side.

## What this replaces and what it does not

Language-behavior tests currently written as Rust source strings in `bytecode_gen.rs` (the
`run_src` family) migrate over time: string library edge cases, `Result`/`Option` behavior,
prelude wrappers. What stays Rust-side: compiler-internal assertions (register allocation shapes,
IR structure, fold behavior between modes), VM unit tests, the golden example harness, and
anything asserting on host-side state (heap section counts, handle table emptiness), until the
language can observe those through some deliberate introspection surface.

The both-fold-modes discipline carries over: the runner runs each test under folding on and off
and requires agreement, the same invariant `run_src` enforces today.

## The evolution: @test as library code

Once the language has first-class function values and module-level globals reachable from
functions, `@test` stops being a compiler feature at all. A decorator evaluates at startup, and a
registration decorator needs no wrapping semantics: the desugar of a decorated definition becomes
"define, then call the decorator with the declared name (as a string, handed over mechanically,
which solves reporting without reflection) and the function value", and `test` is an ordinary
prelude function appending to a global registry. The runner's core is then a for-loop over the
registry in the language. This is the same registration mechanism the eventual `@route("/path")`
needs, so the two features (function values, globals) get two customers the day they land.

What self-hosting cannot fix by itself: surviving a genuinely trapping test. A trap kills the VM
run, runner included. The options, in increasing ambition: the host keeps supervising isolation
(fresh executor per test, everything else in the language), assertions stay recorded values so
only true corruption kills the run, or coroutine contexts gain trap-containment semantics (a trap
kills the task, not the world, Erlang's let-it-crash), which would make a fully self-hosted runner
honest. That last option is registered as an open question for the coroutine milestone in
`plans/IO_DESIGN.md`.

## Steps, when picked up

1. `__abort(msg)` builtin (prints the message, returns an execution error), prelude `assert`,
   `assert_eq` overloads, `fail`.
2. `@test` accepted by declaration collection (hint family: no stub body, ordinary function,
   must take no parameters and return nothing), recorded in a test registry on the context.
3. CLI `test` mode: compile, list tests, run each on a fresh executor under both fold modes,
   report per-test pass/fail with the abort message, exit nonzero on any failure.
4. Migrate a first batch of prelude tests from Rust source strings as proof.
5. Capability seeding design when a migrated test first needs it.
