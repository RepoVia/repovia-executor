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

#[derive(Clone)]
pub struct NetExecutor(Rc<NetExecutorInner>);

impl Default for NetExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl NetExecutor {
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

    pub fn enqueue(self, mut task: NetTask) {
        let poller = &self.reactor().poller;
        if !task.wake.uses(poller) {
            task.wake = TaskWake::new(poller);
        }
        self.0.tasks.borrow_mut().push(task);
    }

    pub fn spawn(self, future: impl Future<Output = ()> + 'static) {
        let task = NetTask::new(Box::pin(future), self.clone());
        self.enqueue(task);
    }

    /// Drive the executor indefinitely. Do not call it from one of its tasks.
    pub fn run(self) {
        self.drive(None);
    }

    /// Drive tasks until they finish or the time budget expires. A poll cannot
    /// be interrupted. Pending tasks can continue in a later call.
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

            // Do not hold the task-list borrow while polling user code. Wakers
            // can mark a task ready, but only this loop can poll its future.
            let tasks = self.0.tasks.take();
            for mut task in tasks {
                if task.poll_if_ready().is_pending() {
                    self.0.tasks.borrow_mut().push(task);
                }
            }

            let tasks = self.0.tasks.borrow();
            if budget.is_some() && tasks.is_empty() {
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

struct Running<'a>(&'a Cell<bool>);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}
