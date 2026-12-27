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
//! # Loopback echo on one thread
//!
//! Run `cargo run --locked --example tcp_wake`. The example uses a bounded,
//! blocking [connect](std::net::TcpStream::connect_timeout) during setup.
//! It awaits [accept](AsyncTcpListener::accept), then runs client and server
//! tasks on the same executor. Both use [write_all](AsyncTcpStream::write_all)
//! and [read_line](AsyncTcpStream::read_line).
//!
//! On `WouldBlock`, a future arms one-shot interest and saves the local waker
//! before returning `Pending`. A wake schedules another poll. Readiness only
//! means to retry. A read may still find a partial line and a write may only
//! send a prefix. Each future remembers its progress and rearms if needed.
//!
//! With [stream timeouts](AsyncTcpStream::set_timeout), the executor also
//! wakes tasks at their deadlines, even in [run](NetExecutor::run). The
//! earliest pending deadline bounds the poller wait. Each future checks its
//! own deadline before retrying, even when readiness triggered the wake.
//!
//! # Limits
//!
//! This learning crate uses nightly `LocalWaker` and one waiter per registration.
//! [AsyncTcpStream::into_split] gives each direction its own registration
//! for one concurrent reader and writer. Do not overlap manual registrations
//! with reads or run multiple accepts on a listener.
//! Spawned futures must be `'static` but need not be `Send`. Polls must not
//! block the executor thread. [run_for](NetExecutor::run_for) does not
//! interrupt a poll, cancel tasks or pause their operation deadlines.
//! Accept has no implicit timeout. There is no general timer or task
//! cancellation API.

#![feature(local_waker)]

mod executor;
use crate::executor::BoxFuture;
pub use crate::executor::NetExecutor;
use crate::executor::NetTask;

mod r#async;
pub use crate::r#async::tcp_listener::AsyncTcpListener;
pub use crate::r#async::tcp_stream::{AsyncTcpStream, ReadHalf, WriteHalf};

mod futures;
use crate::futures::AsyncReadLineFuture;
use crate::futures::AsyncTcpStreamFuture;
use crate::futures::AsyncWriteAllFuture;
