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

struct Waiter {
    waker: LocalWaker,
    deadline: Option<Instant>,
}

struct NetExecutorInner {
    poller: Arc<Poller>,
    next_key: Cell<usize>,
    waiters: RefCell<HashMap<usize, Waiter>>,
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
    fn wait(&self, events: &mut Events, timeout: Option<Duration>) -> io::Result<()> {
        events.clear();
        let nearest = self
            .waiters
            .borrow()
            .values()
            .filter_map(|w| w.deadline)
            .min();
        let timeout = timeout
            .into_iter()
            .chain(nearest.map(|d| d.saturating_duration_since(Instant::now())))
            .min();
        self.poller.wait(events, timeout)?;

        // Both paths consume the same one-shot slot. Collect the whole batch
        // before calling user wakers, which may change registrations.
        let mut wakes = Vec::new();
        let mut waiters = self.waiters.borrow_mut();
        for event in events.iter() {
            if let Some(waiter) = waiters.remove(&event.key) {
                wakes.push(waiter.waker);
            }
        }
        let now = Instant::now();
        for (_, waiter) in waiters.extract_if(|_, w| w.deadline.is_some_and(|d| d <= now)) {
            wakes.push(waiter.waker);
        }
        drop(waiters);
        for waker in wakes {
            waker.wake();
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
    // Separate keys and descriptors give the two directions independent
    // one-shot arms. Dispatching one leaves the other armed in the OS.
    pub(crate) fn sibling(&self, source: &impl AsFd) -> io::Result<Self> {
        NetExecutor(self.executor()?).add(source)
    }

    fn executor(&self) -> io::Result<Rc<NetExecutorInner>> {
        self.executor
            .upgrade()
            .ok_or_else(|| io::Error::other("executor has been dropped"))
    }

    pub(crate) fn readable(&self, waker: LocalWaker) -> io::Result<()> {
        self.arm(Event::readable(self.key), waker, None)
    }

    fn arm(&self, event: Event, waker: LocalWaker, deadline: Option<Instant>) -> io::Result<()> {
        let executor = self.executor()?;
        self.poller.modify(self.fd.as_ref().unwrap(), event)?;
        // Dispatch runs on this same thread, so it cannot take the event
        // between modify and insert. Drop the replaced waker outside the borrow.
        let previous = executor
            .waiters
            .borrow_mut()
            .insert(self.key, Waiter { waker, deadline });
        drop(previous);
        Ok(())
    }

    fn clear(&self) {
        if let Some(executor) = self.executor.upgrade() {
            let waiter = executor.waiters.borrow_mut().remove(&self.key);
            drop(waiter);
        }
    }
}

/// One future owns the retry state. A wake only schedules another attempt,
/// so the absolute deadline must survive removal from the poller's map.
pub(crate) struct Operation<'a> {
    registration: &'a Registration,
    timeout: Option<Duration>,
    deadline: Option<Instant>,
    // Dispatch may already have taken the waiter. This flag means we still
    // owe a cleanup check, even if the key is now absent.
    armed: bool,
}

impl<'a> Operation<'a> {
    pub(crate) fn new(registration: &'a Registration, timeout: Option<Duration>) -> Self {
        Self {
            registration,
            timeout,
            deadline: None,
            armed: false,
        }
    }

    pub(crate) fn check(&mut self) -> io::Result<()> {
        // A parent can repoll us even without a socket wake. Retire the old
        // waiter before any success or error can finish this operation.
        self.cancel_wait();
        if let Some(limit) = self.timeout.take() {
            self.deadline = Some(Instant::now().checked_add(limit).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "TCP deadline overflow")
            })?);
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    pub(crate) fn wait_readable(&mut self, waker: LocalWaker) -> io::Result<()> {
        self.wait(Event::readable(self.registration.key), waker)
    }

    pub(crate) fn wait_writable(&mut self, waker: LocalWaker) -> io::Result<()> {
        self.wait(Event::writable(self.registration.key), waker)
    }

    fn wait(&mut self, event: Event, waker: LocalWaker) -> io::Result<()> {
        self.registration.arm(event, waker, self.deadline)?;
        self.armed = true;
        Ok(())
    }

    fn cancel_wait(&mut self) {
        if self.armed {
            self.registration.clear();
            self.armed = false;
        }
    }
}

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        self.cancel_wait();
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
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AsyncTcpListener, AsyncTcpStream};
    use std::io::Write;
    use std::net::{Shutdown, TcpStream};
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};

    #[test]
    fn progress_keeps_first_poll_deadline_and_drop_removes_waiters() {
        let executor = NetExecutor::new();
        let waiters = &executor.0.waiters;
        let mut cx = Context::from_waker(Waker::noop());
        let listener = AsyncTcpListener::new(0, executor.clone()).unwrap();
        let mut accept = listener.accept();
        assert!(Pin::new(&mut accept).poll(&mut cx).is_pending());
        assert_eq!(waiters.borrow().len(), 1);
        drop(accept);
        assert!(waiters.borrow().is_empty());

        let limit = Duration::from_secs(5);
        let mut peer =
            TcpStream::connect_timeout(&listener.listener().local_addr().unwrap(), limit).unwrap();
        peer.set_write_timeout(Some(limit)).unwrap();
        let (socket, _) = listener.listener().accept().unwrap();
        let mut stream = AsyncTcpStream::new(socket, executor.clone()).unwrap();
        stream.set_timeout(Some(limit));
        let deadline = || waiters.borrow().values().next().unwrap().deadline.unwrap();
        let mut read = stream.read_line();
        let earliest = Instant::now() + limit;
        assert!(Pin::new(&mut read).poll(&mut cx).is_pending());
        let first = deadline();
        assert!(first >= earliest);
        peer.write_all(b"partial").unwrap();
        assert!(Pin::new(&mut read).poll(&mut cx).is_pending());
        assert_eq!(deadline(), first);
        drop(read);
        assert!(waiters.borrow().is_empty());

        // Completion on a manual repoll must clean up even before future drop.
        let mut read = stream.read_line();
        assert!(Pin::new(&mut read).poll(&mut cx).is_pending());
        peer.write_all(b"next\n").unwrap();
        assert!(
            matches!(Pin::new(&mut read).poll(&mut cx), Poll::Ready(Ok(line)) if line == "next\n")
        );
        assert!(waiters.borrow().is_empty());
    }

    #[test]
    fn cancelled_write_releases_deadline_and_next_write_reports_socket_error() {
        let executor = NetExecutor::new();
        let listener = AsyncTcpListener::new(0, executor.clone()).unwrap();
        let limit = Duration::from_secs(5);
        let _peer =
            TcpStream::connect_timeout(&listener.listener().local_addr().unwrap(), limit).unwrap();
        let (socket, _) = listener.listener().accept().unwrap();
        let control = socket.try_clone().unwrap();
        let mut stream = AsyncTcpStream::new(socket, executor.clone()).unwrap();
        stream.set_timeout(Some(limit));
        let mut cx = Context::from_waker(Waker::noop());
        let payload = vec![0; 16 * 1024 * 1024];
        let mut write = stream.write_all(&payload);
        let deadline = || {
            executor
                .0
                .waiters
                .borrow()
                .values()
                .next()
                .unwrap()
                .deadline
                .unwrap()
        };
        assert!(Pin::new(&mut write).poll(&mut cx).is_pending());
        let first = deadline();
        assert!(Pin::new(&mut write).poll(&mut cx).is_pending());
        assert_eq!(deadline(), first);
        drop(write);
        assert!(executor.0.waiters.borrow().is_empty());

        control.shutdown(Shutdown::Write).unwrap();
        let mut write = stream.write_all(b"x");
        assert!(
            matches!(Pin::new(&mut write).poll(&mut cx), Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::BrokenPipe)
        );
    }
}
