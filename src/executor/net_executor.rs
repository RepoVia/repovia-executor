//! The single-threaded loop that alternates task polls with poller waits.

use polling::{Event, Events, Poller};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::task::LocalWaker;
use std::time::{Duration, Instant};

use super::net_task::TaskWake;
use crate::NetTask;

struct NetExecutorInner {
    poller: Arc<Poller>,
    next_key: Cell<usize>,
    waiters: RefCell<HashMap<usize, LocalWaker>>,
    timeouts: RefCell<HashMap<usize, (Instant, Duration)>>,
    tasks: RefCell<Vec<NetTask>>,
    running: Cell<bool>,
}

/// A handle to a single-threaded task executor and its TCP poller.
///
/// Clones share the same task list and poller. A pending future that owns a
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
            poller: Arc::new(Poller::new().expect("could not create the poller")),
            next_key: Cell::new(0),
            waiters: RefCell::new(HashMap::new()),
            timeouts: RefCell::new(HashMap::new()),
            tasks: RefCell::new(Vec::new()),
            running: Cell::new(false),
        }))
    }

    pub(super) fn poller(&self) -> &Arc<Poller> {
        &self.0.poller
    }

    /// Register a duplicate of the source descriptor without arming interest yet.
    pub(crate) fn add(&self, source: &impl AsFd) -> io::Result<Registration> {
        let key = self.0.next_key.get();
        let next = key
            .checked_add(1)
            .ok_or_else(|| io::Error::other("poller keys exhausted"))?;
        // A new key for each registration keeps stale events from hitting a reused descriptor.
        self.0.next_key.set(next);
        let fd = source.as_fd().try_clone_to_owned()?;
        // SAFETY: Registration owns this exact descriptor and deletes it before closing it.
        // If deletion fails, Drop leaves the descriptor open instead.
        unsafe { self.0.poller.add(&fd, Event::none(key))? };
        Ok(Registration {
            executor: Rc::downgrade(&self.0),
            poller: self.0.poller.clone(),
            key,
            fd: Some(fd),
        })
    }

    /// Store a task for the drive loop, replacing its wake state if it came
    /// from a different poller. This does not move any socket registrations.
    pub fn enqueue(self, mut task: NetTask) {
        let poller = self.poller();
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
            self.0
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

impl NetExecutorInner {
    /// Process one batch of readiness events, then check legacy expirations.
    fn wait(&self, events: &mut Events, timeout: Option<Duration>) -> io::Result<()> {
        events.clear();
        self.poller.wait(events, timeout)?;
        for event in events.iter() {
            // Take the one-shot waiter and release the map borrow before
            // invoking it. A dropped registration has no waiter to dispatch.
            let waker = self.waiters.borrow_mut().remove(&event.key);
            if let Some(waker) = waker {
                log::trace!(target: "repovia_executor::readiness", "readiness wake");
                waker.wake();
            }
        }

        // The caller supplies the poller wait duration; legacy expirations
        // do not shorten it and are checked only after the poller returns.
        // Legacy timeout behavior: discard the waiter, not a timeout result for its future.
        let mut expired = Vec::new();
        self.timeouts
            .borrow_mut()
            .retain(|&key, (start, duration)| {
                if start.elapsed() >= *duration {
                    expired.push(key);
                    false
                } else {
                    true
                }
            });
        for key in expired {
            let waiter = self.waiters.borrow_mut().remove(&key);
            drop(waiter);
        }
        Ok(())
    }
}

/// Owns the registered descriptor. Keep the poller alive for deletion even
/// during executor teardown, when a cross-thread wake may still hold it.
/// Each registration has a single slot for either a read or a write waiter.
pub(crate) struct Registration {
    executor: Weak<NetExecutorInner>,
    poller: Arc<Poller>,
    key: usize,
    fd: Option<OwnedFd>,
}

impl Registration {
    /// Arm one-shot read interest and store the current local waker.
    pub(crate) fn readable(&self, waker: LocalWaker) -> io::Result<()> {
        self.arm(Event::readable(self.key), waker)
    }

    /// Arm one-shot write interest and store the current local waker.
    pub(crate) fn writable(&self, waker: LocalWaker) -> io::Result<()> {
        self.arm(Event::writable(self.key), waker)
    }

    fn arm(&self, event: Event, waker: LocalWaker) -> io::Result<()> {
        let executor = self
            .executor
            .upgrade()
            .ok_or_else(|| io::Error::other("executor has been dropped"))?;
        self.poller.modify(self.fd.as_ref().unwrap(), event)?;
        // Dispatch runs on this same thread, so it cannot take the event
        // between modify and insert. Drop the replaced waker outside the borrow.
        let previous = executor.waiters.borrow_mut().insert(self.key, waker);
        drop(previous);
        Ok(())
    }

    /// Set or clear an expiry measured from this call, not from an I/O attempt.
    pub(crate) fn set_timeout(&self, duration: Option<Duration>) {
        let Some(executor) = self.executor.upgrade() else {
            return;
        };
        let mut timeouts = executor.timeouts.borrow_mut();
        match duration {
            Some(duration) => {
                timeouts.insert(self.key, (Instant::now(), duration));
            }
            None => {
                timeouts.remove(&self.key);
            }
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let fd = self.fd.take().unwrap();
        if let Err(error) = self.poller.delete(&fd) {
            // Do not close a descriptor that the poller might still reference.
            std::mem::forget(fd);
            log::error!("Could not remove socket registration: {error}");
        }
        let Some(executor) = self.executor.upgrade() else {
            return;
        };
        executor.timeouts.borrow_mut().remove(&self.key);
        let waiter = executor.waiters.borrow_mut().remove(&self.key);
        drop(waiter);
    }
}
