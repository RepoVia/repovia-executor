# repovia-executor

Learn how a Rust future gives up the CPU while waiting for TCP data and
how the executor knows when to poll it again. Both examples use the same
single-threaded `NetExecutor`.

## Build and test on Linux

Use Rustup and a Linux linker. [The toolchain](rust-toolchain.toml) pins
`nightly-2026-12-24` with rustfmt. The socket code uses nightly `LocalWaker`.
If `cargo` is not on `PATH` after a standard Rustup install, start a new
shell or run `. "$HOME/.cargo/env"` if that file exists.

```sh
cargo build --locked
cargo fmt --all -- --check
cargo test --locked --all-targets
cargo test --locked --doc
```

## Learning path

1. Run `cargo run --locked --example wake_once`. In [this tiny future](examples/wake_once.rs#L8-L30),
   `decide Pending` logs a decision. The future wakes its own task **during
   the first poll**, before returning `Pending`. That sets a [ready flag](src/executor/net_task.rs#L40-L48)
   for a later pass. The second poll returns `Ready`. Check the order with
   `cargo test --locked --example wake_once`.
2. Run `cargo run --locked --example tcp_wake`. Expect
   `Client received: hello, executor!`. [Follow one server read](docs/tcp-read.md)
   to see how OS readiness triggers a wake **after** the read has yielded.
3. Optional [TCP operations and cleanup](docs/tcp-operations.md) covers accept,
   blocked writes, deadlines, cancellation and concurrent reads and writes.
   For the API reference, run `cargo doc --locked --no-deps --open`.

## Trade-offs and limits

- Tasks can share local state without `Send`. They must be `'static` and
  return `()`. Blocking inside a poll stalls every task. The executor scans
  ready flags each pass, so even sleeping tasks cost time. Wakes can coalesce.
- `run` waits for all tasks and can wait forever. `run_for` bounds driving
  without cancelling tasks. Never nest runs on the same executor. A task
  holding its own executor handle can keep it alive.
- Use one accept per listener. Streams operate sequentially unless split
  into one reader and one writer. Lines have no size limit.
- This teaching executor has no async connect helper, general timer or
  task cancellation API. Futures requiring another runtime's driver need
  that runtime.
