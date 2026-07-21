# Coroutine infrastructure: the green-thread milestone

**Status: BUILT, adversarially reviewed, all review fixes landed.** The review verdicts and the
fix ledger are in the "Adversarial review outcomes" section at the end of this doc.

**Status: BUILT.** All six acceptance criteria hold. The VM gained contexts in the handle table
(`Context` kind, biased packing so no handle collides with the reserved main zero), `CtxNew`/
`CtxSwitch`/`CtxLive`, global cells (plain and retaining reference cells with occupancy bits,
since section zero is a legitimate heap id), and the return-to-zero completion rule. The scheduler
is prelude code over the cells, state created lazily at first spawn so spawn order versus
`scheduler_run` does not matter. `spawn f(args)` lowers to CtxNew (arguments retained, owned by
the task) plus `__sched_enqueue`. The seam parks a task on its op and yields to zero when the
thread belongs to a task (cell 4), and stays poll-one for main. `examples/web_server.ss` (since replaced by `examples/http_server.ss` on `std.http`) serves
concurrently with `serve` unchanged, proven against real racing clients and by the scripted
out-of-order test `green_thread_server_serves_out_of_order`. Two-wave spawn tests pin resource
balance. The plan below was written before the build and stands as designed.

The colorless concurrency payoff the I/O design has been building toward: tasks as saved execution
contexts, a userland scheduler over the existing op substrate, and `spawn`. Read
`plans/IO_DESIGN.md` first, especially "The wakeup path, precisely" and "The minimal VM footprint".
This doc adds the acceptance criteria, the concrete design decisions the sketches left open, and
the build order. Meant to be read cold.

## Acceptance criteria

1. **VM neutrality holds.** The VM gains context primitives and global cells, nothing
   scheduler-shaped: no ready queue, no parked set, no task states in Rust. The scheduler is
   prelude code, verifiable by reading the diff.
2. **The one-word delta.** `examples/web_server.ss` becomes concurrent by restructuring its main
   into the documented shape and adding `spawn` where a connection is handled. `serve` itself and
   the `Connection` methods change by zero lines: colorless, as promised.
3. **Interleaving proven twice.** The spawned server passes the same scripted out-of-order test as
   the event-loop PoC (slow-first connection finishes last, order asserted from the sent log), and
   the same two-real-clients race. The PoC server stays in the tree as the contrast.
4. **Nothing else moves.** Non-concurrent programs never touch the machinery: the full suite and
   every golden stay identical, both fold modes agree everywhere, and the seam without an active
   scheduler is byte-for-byte today's poll-one.
5. **Resources balance.** Completed tasks leave nothing behind: heap section counts stay bounded
   across many spawned tasks, the handle table ends empty, and context frames of a finished task
   hold no live references (guaranteed by its own return-path drops having run).
6. **Honest limits recorded.** V1 is cooperative (a task parks only at I/O or an explicit yield),
   traps still kill the whole VM (containment is a recorded open question), tasks must run to
   completion (no abandonment), and a task entry function takes at most the argument limit.

## Design decisions (fixing what the sketches left open)

**Contexts live in the handle table.** `HandleKind::Context` holding the saved execution state
(frame stack, stack top, program counter). Generation-tagged like every handle, so a stale context
handle fails recoverably. A fresh context's frame stack starts small (a few frames, the existing
grow-on-demand machinery extends it), not at main's initial capacity, so tasks are cheap.

**Main is context zero.** The reserved handle `0` names the main context. The first switch away
stashes main's state in a dedicated executor slot, and `__ctx_switch(0)` restores it. The
scheduler loop runs in main, so "yield to the scheduler" is switching to zero, and no context ever
needs a parent link: the design's symmetric switch, with zero as the well-known rendezvous.

**A finished context switches itself home.** When a `Return` empties a context's frame stack, the
VM marks the context finished, removes it from the table (its handle dies), and control returns to
context zero. This is the one place the VM knows anything about lifecycles, and it is
thread-exit-neutral, not scheduler-shaped. The scheduler observes completion with `__ctx_live`.

**`spawn f(args)` is a statement, lowered by the compiler.** There are no first-class functions,
so the function reference is resolved at compile time: the lowering flattens the arguments,
retains reference arguments exactly like a call (the task owns its parameters and its return-path
drops release them), creates the context with a `CtxNew` builtin taking the resolved function id,
and then calls the prelude's `__sched_enqueue` with the new handle. When function values land,
`spawn` can become an expression over them; the statement form is compatible sugar.

**Scheduler state lives in global cells, kept alive by main.** The blocking wart: prelude
functions cannot see main's locals, and the seam (`wait_op`) cannot take the scheduler as a
parameter without coloring every I/O path. The thin neutral primitive: a small array of global
cells on the executor with `__global_set(slot, v)` / `__global_get(slot) -> Int`, plus typed
trusted reads (`__global_get_list(slot) -> List[Int]`) for the scheduler's lists. Cells store
plain values and never own references: whatever a cell names must be kept alive by an ordinary
binding, which the scheduler satisfies naturally because `scheduler_run()` in main holds its lists
for the program's lifetime. Global cells are independently useful (the future test registry) and
are the seed of a real module-level-globals story later.

**The scheduler itself** (prelude, ordinary code): a ready list of contexts, parallel parked
lists (op handle, context handle), and a current-task cell. `wait_op(op)`, scheduler inactive:
today's poll-one, untouched. Active: push (op, current task) onto the parked lists and switch to
zero. The loop in main: resume ready tasks; when none are ready and tasks are parked,
`__poll(parked_ops, forever)`, move the completed op's task to ready. The resumed task fetches its
op's buffered result itself, inside the I/O method it never left, which is why completed ops
staying fetchable was the right contract.

## Build order

1. **VM primitives**: `Context` resources in the handle table, executor `current_ctx` plus the
   main stash, `CtxNew` (function id plus seeded arguments), `CtxSwitch`, `CtxLive`, global cells
   with `GlobalSet`/`GlobalGet`/`GlobalGetList`, and the return-to-zero completion rule in the
   `Return` path. VM-level tests: create, switch, complete, stale-handle failure, argument
   seeding.
2. **Compiler**: `spawn` keyword, statement parse, lowering (retains, `CtxNew`, enqueue call),
   builtin table entries. A yield-ping-pong e2e test driving raw `__ctx_switch` between two
   spawned tasks and main, proving interleaved output deterministically.
3. **Scheduler in the prelude**: cells, enqueue, the loop, the seam's active branch.
   `scheduler_run()` as the entry idiom. E2e: N tasks doing scripted pending I/O complete in
   readiness order, heap and handle table clean.
4. **The payoff**: restructure `examples/web_server.ss` (main spawns an acceptor task, handlers
   spawned per connection, `serve` untouched), the scripted out-of-order test, the two-client real
   race, goldens re-blessed only where output legitimately changed.
5. **Docs**: IO_DESIGN deferred-list updates, HANDOFF, README example row. Then the adversarial
   review pass over the whole arc, and fixes from it.


## Adversarial review outcomes (2026-07-17)

An adversarial review agent audited the whole arc. Verbatim verdicts, and what happened to each:

1. **CONFIRMED, FIXED: `__poll` gave up while ops could still progress.** A read pending more than
   once progresses only through re-advancing (a scripted pend is consumed per advance), never
   through the poller, but poll consulted the poller after one advance round and reported timeout
   when the backend could not wait, stranding completable ops and their tasks. Fix: `advance_op`
   now reports Completed/Progressed/Stuck, and poll loops advance rounds while anything
   progresses, only parking (or timing out) when every op is stuck. Regression test
   `multi_pend_read_completes_by_readvancing` covers the poll-one seam and the scheduler path.
2. **CONFIRMED, GUARDED: finalizer re-entrancy was not switch-safe.** A `Delete` finalizer doing
   pending I/O inside a task would context-switch under `invoke_finalizer`'s drive loop, which
   watches the triggering context's stack depth, corrupting execution. Fix: `finalizer_depth` on
   the executor, switches refused (recoverable error) while nonzero. The matching prelude-side
   recovery (unpark the just-pushed entries when the switch is refused, so the parked lists stay
   honest) is PENDING, see below.
3. **PLAUSIBLE, HARDENED: `CtxNew` failure leaked the task-ownership retains.** Unreachable from
   compiled source (the lowering resolves ids and caps arity), so the failure arm now traps loudly
   (`InvalidFunctionId`) instead of leaking behind a silent status.
4. **CONFIRMED, FIXED: handle generation could cross the sign bit.** Generations are masked to 31
   bits at pack and increment, keeping handles positive Ints, with the wrap-at-2^31 ABA residual
   documented honestly.
5. **CONFIRMED, FIXED: `scheduler_run` is not re-entrant.** A task calling it dequeues siblings
   and strands itself outside every list when one parks. Fix: the loop early-returns when cell 4
   is nonzero, so the call is a no-op for tasks, pinned by `scheduler_run_from_a_task_is_a_no_op`.
6. **Noted: dequeue order is not FIFO** beyond two queued tasks (swap-remove-from-front). The test
   was renamed to `spawned_tasks_run_and_complete` and the comment no longer overpromises.
   Scheduling order is officially unspecified.

The other two prelude hardenings from the pass are also in: the scheduler prints a diagnostic
before abandoning parked tasks on a poll failure, and a `wait_op` whose park is refused (finding
2's finalizer guard) unparks its entries and waits inline on the one op, keeping the lists honest.

Landing these exposed a real parser bug worth recording here because it burned a whole session:
whole-line comments between a block header and the first statement lex to tokens sitting before
the block's `Indent` (the preprocessor measures indentation from the first code line), so any
block whose body opened with a comment failed to parse, and because prelude parse errors were
silently dropped, the failure surfaced as dozens of nonsense downstream errors (duplicate
definitions, `wait_op` undefined). Fixed in the token stream (`skip_comment_lines` before every
indent expectation), pinned by `comment_lines_may_open_a_block_body`. Bare `return` was briefly
suspected and is innocent: it parsed fine all along.

Scrutinized and found correct by the review, so future readers know these were checked:
last_op/last_status across context switches (prelude wrappers copy to locals before parking),
retaining global cell accounting, switch_context error-path ordering (all early returns precede
the frame-stack take), the finish/main_stash invariant, poll versus list reallocation (cells hold
the stable list header), cell-4 staleness windows, and spawn argument register placement. One
comment-worthy footnote: `error_code`/`prev_error_code` are per-executor like `last_status`, safe
today only because codegen checks them on the immediately following instruction.
