//! One-shot OS readiness and local waker dispatch for registered TCP sockets.

use polling::{Event, Events, Poller};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::rc::Rc;
use std::sync::Arc;
use std::task::LocalWaker;
use std::time::{Duration, Instant};

/// Maps unique poller keys to the current local waiter for each socket.
///
/// The executor drives this reactor on the task thread. Only the underlying
/// poller is shared with standard task wakers for notifications.
pub(crate) struct Reactor {
    pub(super) poller: Arc<Poller>,
    next_key: Cell<usize>,
    waiters: RefCell<HashMap<usize, LocalWaker>>,
    timeouts: RefCell<HashMap<usize, (Instant, Duration)>>,
}

impl Reactor {
    pub(super) fn new() -> io::Result<Self> {
        Ok(Self {
            poller: Arc::new(Poller::new()?),
            next_key: Cell::new(0),
            waiters: RefCell::new(HashMap::new()),
            timeouts: RefCell::new(HashMap::new()),
        })
    }

    /// Register a duplicate of the source descriptor without arming interest yet.
    pub(crate) fn add(self: &Rc<Self>, source: &impl AsFd) -> io::Result<Registration> {
        let key = self.next_key.get();
        let next = key
            .checked_add(1)
            .ok_or_else(|| io::Error::other("poller keys exhausted"))?;
        // A new key for each registration keeps stale events from hitting a reused descriptor.
        self.next_key.set(next);
        let fd = source.as_fd().try_clone_to_owned()?;
        // SAFETY: Registration owns this exact descriptor and deletes it before closing it.
        // If deletion fails, Drop leaves the descriptor open instead.
        unsafe { self.poller.add(&fd, Event::none(key))? };
        Ok(Registration {
            reactor: self.clone(),
            key,
            fd: Some(fd),
        })
    }

    /// Process one batch of readiness events, then check legacy expirations.
    pub(super) fn wait(&self, events: &mut Events, timeout: Option<Duration>) -> io::Result<()> {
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

/// Keeps the exact registered descriptor and its reactor alive until cleanup.
/// Each registration has a single slot for either a read or a write waiter.
pub(crate) struct Registration {
    reactor: Rc<Reactor>,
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
        self.reactor
            .poller
            .modify(self.fd.as_ref().unwrap(), event)?;
        // Dispatch runs on this same thread, so it cannot take the event
        // between modify and insert. Drop the replaced waker outside the borrow.
        let previous = self.reactor.waiters.borrow_mut().insert(self.key, waker);
        drop(previous);
        Ok(())
    }

    /// Set or clear an expiry measured from this call, not from an I/O attempt.
    pub(crate) fn set_timeout(&self, duration: Option<Duration>) {
        let mut timeouts = self.reactor.timeouts.borrow_mut();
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
        if let Err(error) = self.reactor.poller.delete(&fd) {
            // Do not close a descriptor that the poller might still reference.
            std::mem::forget(fd);
            log::error!("Could not remove socket registration: {error}");
        }
        self.reactor.timeouts.borrow_mut().remove(&self.key);
        let waiter = self.reactor.waiters.borrow_mut().remove(&self.key);
        drop(waiter);
    }
}
