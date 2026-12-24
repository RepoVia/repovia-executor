use std::io;
use std::net::TcpListener;
use std::task::LocalWaker;

use crate::executor::Registration;
use crate::{AsyncTcpStreamFuture, NetExecutor};

pub struct AsyncTcpListener {
    registration: Registration,
    listener: TcpListener,
}

impl AsyncTcpListener {
    pub fn new(port: u16, executor: NetExecutor) -> Result<Self, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        listener.set_nonblocking(true)?;
        let registration = executor.reactor().add(&listener)?;
        Ok(Self {
            registration,
            listener,
        })
    }

    pub fn register(&self, waker: LocalWaker) {
        self.wait_readable(waker)
            .expect("could not arm accept readiness");
    }

    pub(crate) fn wait_readable(&self, waker: LocalWaker) -> io::Result<()> {
        self.registration.readable(waker)
    }

    pub fn listener(&self) -> &TcpListener {
        &self.listener
    }

    pub fn accept(&self) -> AsyncTcpStreamFuture<'_> {
        AsyncTcpStreamFuture::new(self)
    }
}
