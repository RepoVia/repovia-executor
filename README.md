# repovia-executor

A small Rust executor for learning how a future waits for TCP data. The lesson
uses one local client, one server stream, and one `AsyncTcpStream::read_line()`
future. It does not need an external server.

## Build, test, and run on Linux

Use Rustup and a Linux linker. `rust-toolchain.toml` selects
`nightly-2026-12-24` and `rustfmt`. The crate uses nightly `LocalWaker` for its
socket API. `Cargo.lock` pins the dependencies. Linux pull requests run the
format check, tests, and example with these same pins.

```sh
cargo build --locked
cargo fmt --all -- --check
cargo test --locked
cargo run --locked --example tcp_wake
```

Expected example output:

```text
poll
Pending
readiness wake
repoll
Ready("hello, executor!\n")
```

## What causes the second poll?

1. `spawn` makes the task ready for its first poll. `read_line` tries a
   nonblocking read. With no data yet, the socket returns `WouldBlock`.
2. The future arms one-shot read interest, saves the current waker, and returns
   `Pending`. The example observes this result before it lets the client send.
3. The OS reports read readiness. The executor takes the saved waker and emits
   `readiness wake` where it calls that waker. The client does not emit this event.
4. The wake marks the task ready to poll. It does not run the future. The executor
   polls again, and the future returns `Ready` with the line. In general, a
   readiness event can still lead to another `Pending`.

The example test checks this exact trace and one completion. It also checks that
both the executor and the client finish before the deadline. The example and the
regression tests use signals, not fixed sleeps, to order the reads and writes.

## Design and trade-offs

- The executor owns each pinned future and polls it through an exclusive mutable
  reference on one thread. A waker owns only a ready flag and a weak reference
  to the poller. Standard wakers can notify the poller from another thread.
  Futures need not be `Send`, but must be `'static` and must not block in `poll`.
- The executor scans the task list for ready flags. This is simple to follow, but
  it does more work per turn than a ready-task queue. Multiple wakes can set the
  same flag; completed tasks are removed even if someone still owns a waker.
- A socket registration owns a duplicate of the socket descriptor and uses a
  unique event key. It holds a weak reference to the executor and shares the
  poller for cleanup. On drop it clears any live waiter and deletes the descriptor
  from the poller before closing it. If deletion fails, it logs an error and
  leaves the duplicate open to preserve the poller's lifetime contract.
  After the last executor handle drops, direct socket I/O still works. If an
  operation would block, arming readiness fails. Reads and accepts return an
  error, `write_all` returns `None`, and explicit `register` calls panic.
  `set_timeout` has no effect after shutdown.
- `read_line` retains bytes across polls and decodes UTF-8 only when it has a
  full line or reaches EOF. It includes the newline, returns an empty string at
  EOF with no bytes left, and has no maximum line length.

## Limits and API changes

- `run` and `run_for` return when no tasks remain, including when the executor
  starts empty. Pending tasks still count. `run_for` also returns when its time
  budget expires, without interrupting a running poll or cancelling pending
  tasks. Do not call either method from inside a task on the same executor.
  A pending task that owns a clone of its executor can keep it alive.
- Use `AsyncTcpStream::new` or `AsyncTcpListener::new` to register a source.
  Raw registration and raw timeout methods on `NetExecutor` are no longer
  public. The stream's mutable `reader` accessor is now internal so callers
  cannot replace the socket behind the registration. `NetTask::poll` is now safe
  and requires `&mut self`.
- There is one readiness waiter per socket. Concurrent operations on one
  socket, general cancellation, and production scheduling are not supported.
  Futures that require another runtime's I/O or timer driver do not work here.
- Async accept and write remain available but are not part of the lesson.
  `write_all` now waits for write readiness, but the milestone does not verify
  behavior under write backpressure. Do not use `set_timeout` as an operation
  deadline: the legacy method can discard a waiter without returning a timeout
  to the future. The example uses its own overall deadline instead.
