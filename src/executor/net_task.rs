use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::task::{Context, Poll, Wake, Waker};

use polling::Poller;

use crate::{BoxFuture, NetExecutor};

pub struct NetTask {
    future: Option<BoxFuture>,
    pub(super) wake: Arc<TaskWake>,
}

impl NetTask {
    pub fn new(future: BoxFuture, executor: NetExecutor) -> Self {
        Self {
            future: Some(future),
            wake: TaskWake::new(&executor.reactor().poller),
        }
    }

    /// Poll with exclusive access. Once complete, do not poll the future again.
    pub fn poll(&mut self, ctx: &mut Context<'_>) -> Poll<()> {
        if let Some(future) = &mut self.future {
            if future.as_mut().poll(ctx).is_pending() {
                return Poll::Pending;
            }
            self.future = None;
        }
        Poll::Ready(())
    }

    pub(super) fn poll_if_ready(&mut self) -> Poll<()> {
        if !self.wake.ready.swap(false, Ordering::AcqRel) {
            return Poll::Pending;
        }
        let waker = Waker::from(self.wake.clone());
        self.poll(&mut Context::from_waker(&waker))
    }
}

// The waker can be cloned and sent to other threads. It can schedule a poll,
// but it cannot access the future or keep the executor alive.
pub(super) struct TaskWake {
    ready: AtomicBool,
    poller: Weak<Poller>,
}

impl TaskWake {
    pub(super) fn new(poller: &Arc<Poller>) -> Arc<Self> {
        Arc::new(Self {
            ready: AtomicBool::new(true),
            poller: Arc::downgrade(poller),
        })
    }

    pub(super) fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub(super) fn uses(&self, poller: &Arc<Poller>) -> bool {
        self.poller.ptr_eq(&Arc::downgrade(poller))
    }
}

impl Wake for TaskWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if !self.ready.swap(true, Ordering::AcqRel) {
            if let Some(poller) = self.poller.upgrade() {
                poller.notify().expect("could not notify the executor");
            }
        }
    }
}
