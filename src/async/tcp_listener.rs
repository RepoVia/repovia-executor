//! A localhost listener and the readiness hook used by its accept future.

use std::io;
use std::net::TcpListener;
use std::task::LocalWaker;

use crate::executor::Registration;
use crate::{AsyncTcpStreamFuture, NetExecutor};

/// A nonblocking listener on IPv4 loopback, registered with one executor.
///
/// Only one readiness waker can be stored at a time. Do not wait on multiple
/// accepts on the same listener at once.
pub struct AsyncTcpListener {
    registration: Registration,
    listener: TcpListener,
}

impl AsyncTcpListener {
    /// Bind to `127.0.0.1` at `port` and register with `executor`.
    /// Use port `0` to let the OS choose a port.
    ///
    /// # Errors
    ///
    /// Returns an error if binding, enabling nonblocking mode, or registration fails.
    pub fn new(port: u16, executor: NetExecutor) -> Result<Self, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        listener.set_nonblocking(true)?;
        let registration = executor.add(&listener)?;
        Ok(Self {
            registration,
            listener,
        })
    }

    /// Arm one-shot read readiness, replacing any saved waiter.
    /// [`Self::accept`] handles this itself when the socket would block.
    ///
    /// # Panics
    ///
    /// Panics if arming readiness fails, including after the executor is dropped.
    pub fn register(&self, waker: LocalWaker) {
        self.wait_readable(waker)
            .expect("could not arm accept readiness");
    }

    pub(crate) fn wait_readable(&self, waker: LocalWaker) -> io::Result<()> {
        self.registration.readable(waker)
    }

    /// Borrow the underlying listener, for example to obtain its local address.
    /// Do not change its nonblocking mode while using this wrapper.
    pub fn listener(&self) -> &TcpListener {
        &self.listener
    }

    /// Create a lazy future that accepts one connection and returns a raw
    /// `TcpStream`. Use [`crate::AsyncTcpStream::new`] to register that stream
    /// for asynchronous reads or writes on the executor.
    pub fn accept(&self) -> AsyncTcpStreamFuture<'_> {
        AsyncTcpStreamFuture::new(self)
    }
}
