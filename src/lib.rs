//! A small, single-threaded executor for learning how Rust futures wait for TCP I/O.
//!
//! # From `async` to `poll`
//!
//! Calling an `async fn` or evaluating an `async` block creates a lazy future.
//! Its body does not run until something polls it. The compiler builds a state
//! machine that remembers where to resume and which values to keep. When the
//! parent future reaches `.await`, it polls the child future with the current
//! task's context. If the child returns `Pending`, the parent suspends at the
//! `.await`. If the child returns `Ready(value)`, the `.await` yields `value`
//! and the parent can continue in the same poll. Thus `.await` composes futures
//! without starting a thread or spawning a separate task for each child.
//! Marking code `async` does not make a blocking call nonblocking.
//!
//! [`Future::poll`](std::future::Future::poll) takes a pinned mutable reference
//! and a [`Context`](std::task::Context) with the task's waker. When a future
//! returns [`Poll::Pending`](std::task::Poll::Pending), it must arrange for the
//! task to be woken when it can try again, directly or through a child future.
//! [`Poll::Ready`](std::task::Poll::Ready) carries the final output, which can be
//! an error. A wake requests another poll; it does not run the future or supply
//! its output.
//!
//! ```
//! use repovia_executor::NetExecutor;
//! use std::{cell::Cell, rc::Rc, time::Duration};
//!
//! async fn answer() -> u32 {
//!     42
//! }
//!
//! let executor = NetExecutor::new();
//! let result = Rc::new(Cell::new(0));
//! let task_result = Rc::clone(&result);
//! executor.clone().spawn(async move {
//!     task_result.set(answer().await);
//! });
//! assert_eq!(result.get(), 0); // Spawning stores the future; it does not poll it.
//! executor.run_for(Duration::from_secs(1));
//! assert_eq!(result.get(), 42);
//! ```
//!
//! # Executor, waker, and socket readiness
//!
//! - **Executor:** [`NetExecutor::spawn`] boxes and pins the future in a task
//!   and stores that task in a `Vec`. A new task starts ready. There is no
//!   separate ready queue: each pass checks the tasks' ready flags and clears
//!   a flag before polling its task. The executor keeps unfinished tasks and
//!   removes completed tasks, dropping their futures.
//!   [`NetExecutor::run`] and [`NetExecutor::run_for`] return when no tasks
//!   remain. A pending task still counts even if it is not ready to poll.
//!   `run_for` can also return when its time budget expires.
//! - **Waker:** The task's standard [`Waker`](std::task::Waker) can be called
//!   from another thread. It shares an atomic ready flag and a weak reference
//!   to the poller, not the future. It sets the flag and notifies the poller
//!   on a false-to-true transition. Several wakes can result in one poll. The
//!   context's thread-local `LocalWaker` schedules the same task from socket code.
//! - **Socket readiness:** Between passes the executor waits for OS events with
//!   `polling::Poller`. It takes and wakes the local waiter for each reported
//!   key. If any task is ready, the executor checks for events without blocking.
//!   Registrations hold a weak reference to the executor and keep the poller
//!   alive to remove their descriptors safely after shutdown.
//!
//! # Follow one localhost TCP read
//!
//! Run `cargo run --locked --example tcp_wake` from the repository root. The
//! lesson in `examples/tcp_wake.rs` expects `poll`, `Pending`, `readiness wake`,
//! `repoll`, and `Ready("hello, executor!\n")` in that order.
//!
//! 1. The example connects and accepts on `127.0.0.1` before driving tasks.
//!    [`AsyncTcpStream::new`] makes the accepted socket nonblocking and registers
//!    a duplicate descriptor under a unique key, with no interest armed yet.
//! 2. The executor polls the `async move` task. Its `poll_fn` adapter polls the
//!    [`AsyncTcpStream::read_line`] future with the task context. The buffered
//!    reader has no bytes and the socket returns `WouldBlock`. The future arms
//!    one-shot read interest, saves the current local waker under the socket
//!    key, and returns `Pending`.
//! 3. The adapter sees `Pending` and signals the client thread to send the line.
//!    The client keeps the connection open until the reader finishes. The
//!    executor receives the readable event, removes the saved waker by key,
//!    and logs `readiness wake` just before calling it. The waker marks the
//!    task ready for another poll.
//! 4. The executor polls the task again. The read future retries I/O, consumes
//!    bytes through the newline, and decodes them as UTF-8. `Ready(Ok(line))`
//!    lets the task resume after `.await`. If it gets only part of the line
//!    before `WouldBlock`, it keeps those bytes, rearms interest, and returns
//!    `Pending` again.
//!
//! Readiness means **try the nonblocking I/O again**, not **the operation is
//! complete**. The next attempt can produce bytes, EOF, an error, or another
//! `WouldBlock`. A readable event does not promise a full line.
//!
//! # Limits
//!
//! This learning crate uses nightly `LocalWaker`. It has one waiter per socket
//! registration, not separate read and write waiters. It does not provide a
//! timer driver, general cancellation, or production scheduling. Spawned
//! futures must be `'static` but need not be `Send`; their polls must not block
//! the executor thread. [`NetExecutor::run_for`] does not interrupt a poll or
//! cancel pending tasks. The legacy [`AsyncTcpStream::set_timeout`] setting
//! can discard a waiter without returning a timeout error to the future.

#![feature(local_waker)]

mod executor;
use crate::executor::BoxFuture;
pub use crate::executor::NetExecutor;
use crate::executor::NetTask;

mod r#async;
pub use crate::r#async::tcp_listener::AsyncTcpListener;
pub use crate::r#async::tcp_stream::AsyncTcpStream;

mod futures;
use crate::futures::AsyncReadLineFuture;
use crate::futures::AsyncTcpStreamFuture;
use crate::futures::AsyncWriteAllFuture;
