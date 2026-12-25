//! The single-threaded loop that alternates task polls with reactor waits.

use polling::Events;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::net_task::TaskWake;
use super::reactor::Reactor;
use crate::NetTask;

struct NetExecutorInner {
    reactor: Rc<Reactor>,
    tasks: RefCell<Vec<NetTask>>,
    running: Cell<bool>,
}

/// A handle to a single-threaded task executor and its TCP reactor.
///
/// Clones share the same task list and reactor. A pending future that owns a
/// clone of its own executor can keep the executor alive.
#[derive(Clone)]
pub struct NetExecutor(Rc<NetExecutorInner>);

impl Default for NetExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl NetExecutor {
    /// Create an empty executor with its own socket poller.
    ///
    /// # Panics
    ///
    /// Panics if the poller cannot be created.
    pub fn new() -> Self {
        Self(Rc::new(NetExecutorInner {
            reactor: Rc::new(Reactor::new().expect("could not create the poller")),
            tasks: RefCell::new(Vec::new()),
            running: Cell::new(false),
        }))
    }

    pub(crate) fn reactor(&self) -> &Rc<Reactor> {
        &self.0.reactor
    }

    /// Store a task for the drive loop, replacing its wake state if it came
    /// from a different poller. This does not move any socket registrations.
    pub fn enqueue(self, mut task: NetTask) {
        let poller = &self.reactor().poller;
        if !task.wake.uses(poller) {
            task.wake = TaskWake::new(poller);
        }
        self.0.tasks.borrow_mut().push(task);
    }

    /// Pin and store a future that is ready for its first poll.
    ///
    /// This method does not poll the future. Use [`Self::run`] or
    /// [`Self::run_for`] to drive it. Clone the handle if you need it afterward.
    pub fn spawn(self, future: impl Future<Output = ()> + 'static) {
        let task = NetTask::new(Box::pin(future), self.clone());
        self.enqueue(task);
    }

    /// Drive the executor until no tasks remain.
    ///
    /// Returns immediately if there are no tasks. Pending tasks still count;
    /// this method has no time limit if they do not complete.
    ///
    /// # Panics
    ///
    /// Panics if the poller wait fails or this executor is already running.
    pub fn run(self) {
        self.drive(None);
    }

    /// Drive tasks until none remain or the time budget expires.
    ///
    /// Returns immediately if there are no tasks.
    /// The budget does not interrupt a task pass. A later call can resume
    /// tasks that are still pending; expiry does not cancel them.
    ///
    /// # Panics
    ///
    /// Panics if the poller wait fails or this executor is already running.
    pub fn run_for(&self, duration: Duration) {
        self.drive(Some(duration));
    }

    fn drive(&self, budget: Option<Duration>) {
        assert!(!self.0.running.replace(true), "executor is already running");
        let _running = Running(&self.0.running);
        let started = Instant::now();
        let mut events = Events::new();
        loop {
            let remaining = || budget.map(|limit| limit.saturating_sub(started.elapsed()));
            if remaining() == Some(Duration::ZERO) {
                break;
            }

            // Take the current task list before polling user code. A future
            // can spawn into the now-unborrowed list; new tasks wait for the
            // next turn rather than extending this pass.
            let tasks = self.0.tasks.take();
            for mut task in tasks {
                if task.poll_if_ready().is_pending() {
                    self.0.tasks.borrow_mut().push(task);
                }
            }

            let tasks = self.0.tasks.borrow();
            // The list now contains both unfinished tasks and any tasks
            // spawned during this pass. Only wait if some work remains.
            if tasks.is_empty() {
                break;
            }
            let ready = tasks.iter().any(|task| task.wake.is_ready());
            drop(tasks);
            // Check for I/O even when tasks wake themselves, but do not block
            // if another task can already run.
            let timeout = if ready {
                Some(Duration::ZERO)
            } else {
                remaining()
            };
            self.reactor()
                .wait(&mut events, timeout)
                .expect("poller wait failed");
        }
    }
}

// Clear the reentrancy guard on normal return or unwinding.
struct Running<'a>(&'a Cell<bool>);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}
