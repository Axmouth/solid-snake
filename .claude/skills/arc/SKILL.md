---
name: arc
description: The per-task development process for solid-snake. Use for any non-trivial code change (a feature, a refactor, a subsystem) to run it as an arc — acceptance criteria, plan, implementation, multi-angle adversarial review, then close-out. Also covers the fast path for mechanical or obvious changes so they skip the ceremony. Invoke when starting a piece of work and deciding how much process it warrants.
allowed-tools: Read, Edit, Write, Bash, Grep, Glob, Task, TaskCreate, TaskUpdate
---

# Arc: the per-task process

How work gets done in this repo. The size of the process matches the size of the change. First
triage, then either the fast path or the full arc.

## Triage: fast path or full arc

Judge the change, not the line count. A change is on the fast path when it carries no design
choice and its correctness is obvious on reading: a rename, a doc or comment fix, a mechanical
refactor with a single right shape, churn that follows a pattern already established elsewhere. A
change is a full arc when it makes a decision someone could reasonably make differently, touches an
ABI or a shared contract, spans more than one file with real coupling, or has failure modes that
are not obvious at a glance. When unsure, treat it as an arc. The cost of the ceremony is small and
the cost of a silent wrong turn is not.

## Fast path (mechanical or obvious)

Just make the change. Then a single quick simplification read of the diff (the `simplify` skill, or
the same lens by eye): is there a simpler equivalent, any dead ceremony, anything that fights the
surrounding code. Run the suites, commit with a terse message. No plan doc, no criteria, no review
fan-out. Do not inflate a mechanical change into an arc to look thorough. Being honest that
something is churn is the right call.

## Full arc (non-trivial)

Five steps, in order. Keep the user in the loop between them when a step's outcome could change the
next one.

1. **Acceptance criteria.** Write them first, before code. Each is concrete and checkable, states a
   behavior or invariant rather than an implementation, and names how it will be proven (a test, a
   golden, a suite staying green). Include the honest limits: what this deliberately does not do.
   Criteria written after the fact rationalize whatever got built, so they come first.

2. **Plan.** A short design in `plans/` (the single source of truth, see `plans/INDEX.md`). Say the
   approach, the alternatives considered and why they lost, the build order, and the review angles
   the change will warrant. Docs read cold: no conversational or session references, no semicolons,
   no em-dashes, why-focused. Add a line to `plans/INDEX.md` so it is not forgotten. For a small
   arc the plan can be a section in an existing doc rather than a new file.

3. **Implementation.** Follow the plan. Honor the repo contracts: no `unwrap`/`expect`/`panic` in
   non-test code (propagate `Result`, a panic traps and poisons the VM), source-level tests run
   both fold modes and assert identical output, comments say why not what and match the house
   style. Commit at each meaningful, green step rather than one giant commit.

4. **Multi-angle adversarial review.** This is the step that catches what one pass smooths over.
   Pick the angles the change actually warrants from the palette below, spawn one agent per angle
   in parallel (a single message with several Task calls, so they run concurrently), each with a
   single lens and told to try to break the change, report verified findings only, and not fix
   anything. Separate agents give separate sharp opinions instead of one diplomatic average. Then
   synthesize: apply the confirmed fixes, note what was verified sound, and record the outcomes in
   the plan doc. Re-run the suites after the fixes.

5. **Close-out.** Suites green in both crates and both fold modes, goldens identical unless output
   legitimately changed. Update the plan and `plans/INDEX.md` status. Mark the task complete.

## The review-angle palette

Pick the subset that fits. A dispatch or ABI change wants correctness and ABI-stability. A parser
change wants correctness, adversarial, and test-coverage. A cleanup wants simplification and
altitude. Do not run all eight by reflex, run the ones where this change can actually go wrong.

- **Correctness** — logic, edge cases, failure modes, re-entrancy and concurrency hazards. The core
  of `/code-review`.
- **Simplification** — is there a simpler equivalent, dead ceremony, redundancy. The `simplify`
  skill.
- **Altitude** — right abstraction level and placement. Not too low (a leaky mechanism), not too
  high (premature generality), and living on the right owner. Judges whether the shape is right.
- **Efficiency** — hot-path cost, allocations, algorithmic complexity, avoidable work.
- **Adversarial / misuse** — hostile or malformed input, invariant violations, what a caller can do
  wrong. This is the lens that finds injection and smuggling.
- **Consistency / idiom** — matches surrounding conventions, naming, error handling, house style.
- **Test coverage** — are the right behaviors pinned, what regression is missing, is a guardrail
  that used to be compiler-enforced now unchecked.
- **API surface / future-compat** — minimality, leakage, ABI or format stability, does it foreclose
  a future need.

Each review agent's prompt should carry: the change (commit or diff), the intent (the plan doc),
the exact files, its single angle, and the instruction to verify each hypothesis with a concrete
failure scenario or a precise code-path trace (a finding without one is at most plausible), and to
list what it checked and found sound so the effort is not repeated.

## Repo contracts the review checks against

- Two crates, two suites: `cargo test -p solid-snake-compiler` and `-p solid-snake-vm`, plus the
  golden examples. Both fold modes must agree.
- No `unwrap`/`expect`/`panic` outside tests.
- Diagnostics are descriptive, specific, and well-spanned.
- `plans/` is the one source of truth. New design goes there and into `plans/INDEX.md`.
- The VM stays language-neutral (see `plans/INSTRUCTION_SET_DOCTRINE.md`): shape belongs in the
  language and libraries, not baked into the machine.
