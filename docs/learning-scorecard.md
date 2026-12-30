# Executor learning scorecard

This pilot checks whether learners can explain a wake, trace a pending TCP read, apply the lesson to a new case, and run the examples and tests. Agent results can find problems in the lesson. They do not measure human learning.

## How to repeat the evaluation

Use independent agents. Do not show them this scorecard, the answer key, or other agents' answers. Disable injected project memories and solutions if possible. If not, record what the agents received. Record the revision, toolchain, and environment. Do not count reference material in the repository as a hint; do record hints from the evaluator or another agent. For the navigation comparison, assign fresh learners to the old and new revisions. Start both groups at the README and count distinct repository files opened for that task, including the README. Log the file order and any confusing points. Count reading a file once even if the learner reads it again. Do not count a listing or a search that shows only file names.

| Measure | Task and scoring rule |
| --- | --- |
| Concept knowledge (0–6) | Ask before the lesson and again after it without a new lookup: (1) What does `Pending` mean, and what happens next in a wake-driven executor? (2) Does invoking a `Waker` complete a future? What changes, and who checks completion? (3) How can a single-thread executor resume a nonblocking TCP read with no data, without busy polling? Award one point each for: no result on this poll; a wake makes the task eligible to poll again; a wake is not completion; the executor polls and the future reports `Ready`; wait for OS readability; use the event to wake the task so it can retry. Report both scores and their difference. |
| Navigation (0–3) | Starting at the README, trace how one pending local TCP line read leads to another poll. Award one point each for a correct file and function reference, with a short explanation, for: handling `WouldBlock` and arming/storing the waiter; dispatching the readiness event to the waker; setting/checking the task's ready state and polling again. Report files opened and hints separately. |
| Explanation (0–3) | In the learner's own words, explain the output of the non-network example and why TCP wakes differently. Award one point each for: the five events in order; the wake is requested inside the first poll before it returns `Pending` and does not poll inline; a TCP readiness event instead causes a wake after the read has yielded. |
| Transfer (0–2) | Ask what happens if the non-network example does not request the wake, and what happens to a split stream's pending write when its read times out. Award one point each for: no second poll from this example, so the task is still pending at the end of the `run_for` budget; the write remains independent because it has its own registration and deadline (it can later complete, time out, or fail for its own reason). |
| Usability (0–4) | From the README alone, run both examples, the all-target tests, and the doctests. One point per command that exits zero and has the expected output. Record exact commands, exit codes, and output or test counts. Do not give a point for an inferred run. |

The explanation key for the first example is `first poll` → `decide Pending` → `wake requested` → `second poll` → `Ready`. The `decide Pending` message is not the return from `poll`.

## Pilot results

Pilot environment: one Linux aarch64 container, Rust `nightly-2026-12-24`, cached Cargo dependencies. There were two independent learners per revision. The two new-version learners also took the concept pre-test. The old-version learners did navigation only.

| Learner | Concepts pre → post | Navigation | Files reported | Explanation | Transfer | Usability | Interactive hints |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Old A (researcher) | — | 3/3 | 6 | — | — | — | 0 |
| Old B (default) | — | 3/3 | 7 | — | — | — | 0 |
| New A (researcher) | 6/6 → 6/6 | 3/3 | 9 | 3/3 | 2/2 | 4/4 | 0 |
| New B (default) | 6/6 → 6/6 | 3/3 | 10 | 3/3 | 2/2 | 4/4 | 0 |

- **Navigation evidence:** Both groups found `AsyncReadLineFuture::poll` and `Registration::arm`, `NetExecutorInner::wait`, and `TaskWake::wake_by_ref` / `NetTask::poll_if_ready`. The old group opened the README, TCP example and four source files; Old B also opened `src/futures/tcp_stream.rs`. Both new learners reported the README, `docs/tcp-read.md`, TCP example and four source files, then also listed the non-network example and advanced guide. New B also listed `tests/executor.rs`. The reported counts include files outside the new group's trace and do not establish a difference in navigation effort. Both old learners noted that the wake sets a flag rather than polling the task immediately.
- **Explanation and transfer evidence:** Both new learners distinguished the request for a wake during the first poll from the OS readiness wake after a TCP read yields. Both predicted that removing the self-wake leaves the task pending when `run_for` returns and that a split read timeout does not cancel the independent write.
- **Usability evidence:** Both new learners reported exit 0 for `cargo run --locked --example wake_once` (all five events), `cargo run --locked --example tcp_wake` (`Client received: hello, executor!`), `cargo test --locked --all-targets` (24 passed), and `cargo test --locked --doc` (3 passed). They also ran the focused wake and TCP regression tests. Both had to locate Cargo because it was not on `PATH`. The README now has a setup note; this clarification was added after the pilot and was not retested with fresh learners.
- **Limits:** Injected project context described the topic and, in the new runs, included prior TCP trace material. The pre-test was already at its maximum, the new group had seen those questions before, and the sample was small. The trial shows successful task completion in this environment, not a learning gain or proof of improved readability. Next time, isolate the navigation task in its own turn, use fresh agents without injected context, and use harder concept and transfer questions.

## Structural signal: one successful TCP read

The old content is the tree at `adbc449a8002c23a5a8921060c94a98ead3eeb43`, identical to the old branch snapshot `4c238606e0699571b97b56913cda7a382ab53f3d`. The new content is the local `executor-layered-learning-path` work based on that revision. The basic path uses **21 distinct bodies in 4 library source files before and after**. Count each body once along the first `WouldBlock`, readiness dispatch, successful retry, and cleanup. Include the named `remaining` closure. Omit inline callbacks, connection setup, the outer run entry and teardown, unrelated tasks, deadline and error branches, and code in dependencies or the standard library.

| Source file | Counted bodies |
| --- | --- |
| `src/async/tcp_stream.rs` (2) | `AsyncTcpStream::{read_line, operation}` |
| `src/futures/read_line.rs` (2) | `AsyncReadLineFuture::{new, poll}` |
| `src/executor/net_task.rs` (5) | `NetTask::{poll_if_ready, poll}`, `TaskWake::{is_ready, wake, wake_by_ref}` |
| `src/executor/net_executor.rs` (12) | `NetExecutor::drive` and its `remaining` closure, `NetExecutorInner::wait`, `Registration::{executor, arm, clear}`, `Operation::{new, check, wait_readable, wait, cancel_wait, drop}` |

This count describes the code path. It does not measure how easy that path is to learn. Keep it separate from learner scores and automated check results.
