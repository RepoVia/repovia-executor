# repovia-executor

A small Rust executor for learning how futures wait for TCP I/O. The example
runs a loopback echo server and client on one OS thread.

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

The example prints `Client received: hello, executor!` on success. It uses
standard blocking `TcpStream::connect_timeout` only for bounded setup on
`127.0.0.1`. Async connect is outside this example. A first executor run
awaits `accept`. A second runs both tasks using `write_all` and `read_line`.
Each phase has a five-second budget. The example checks task results and
reports errors or unfinished work.

## What causes another poll?

On `WouldBlock`, the future saves the task's local waker, arms one-shot
read or write interest and returns `Pending`. The executor takes the waiter
when the OS reports readiness and wakes the task. On the next poll, the
future retries I/O. It might have to wait again. The tests delay a connection
and a line until the respective futures return `Pending`, and hold back peer
reads until a large write actually stalls.

## Reading and writing concurrently

Use `into_split()` to move the two directions into separate tasks on the
same executor. For example, given a registered `stream` and its `executor`:

```rust
let (mut reader, mut writer) = stream.into_split()?;
executor.clone().spawn(async move {
    println!("{:?}", reader.read_line().await);
});
executor.clone().spawn(async move {
    writer.write_all(b"hello\n").await.unwrap();
});
executor.run_for(std::time::Duration::from_secs(5));
```

The reader keeps any buffered bytes. The writer uses a cloned TCP descriptor
and a separate poller registration on the same connection. This costs two
extra descriptors (the clone and its registration duplicate) and can fail.
Each direction has its own one-shot interest, so a read event leaves a
blocked writer armed and vice versa. Each half inherits the stream timeout
and has its own `set_timeout`. Dropping one half leaves the other usable
and does not send a TCP shutdown.

## Stream deadlines

`stream.set_timeout(Some(duration))` gives each subsequent `read_line` or
`write_all` one deadline starting at its first poll. This covers the entire
line or buffer. Partial progress and repeated wakes never extend the limit.
`None` (the default) disables it. Synchronous `write`, manual registration
and listener `accept` have no such timeout.

- Before each attempt, expiry takes priority over readiness, even for buffered
  reads or empty writes. Zero immediately returns `TimedOut`. A deadline that
  overflows `Instant` returns `InvalidInput`. An attempt in progress can finish.
- The executor scans waiters for the earliest deadline and limits its poller
  wait even during `run`. A shorter `run_for` budget leaves the operation
  pending. Time continues to count while the executor is stopped.
- Dropping a pending future cancels its wait. After cancellation or timeout,
  the socket can be reused, but consumed bytes are lost and already written
  bytes may reach the peer. No partial count is returned. Retrying an entire
  message can duplicate a prefix.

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
  operation would block, arming readiness fails. Async operations return an
  error and explicit `register` calls panic.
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
- Each half allows one pending operation through an exclusive mutable
  borrow. There is no queue. Unsplit streams still operate sequentially.
  Use one accept per listener and avoid overlapping manual registrations.
  General cancellation and production scheduling are outside this example.
  Futures that require another runtime's I/O or timer driver do not work here.
- **Breaking change:** `write_all().await` now returns `io::Result<()>` in
  place of `Option<()>` so callers can distinguish `TimedOut`, `WriteZero`,
  socket errors and registration failures. Reads retain their boxed error
  type. Downcast to `std::io::Error` to inspect the timeout kind.
