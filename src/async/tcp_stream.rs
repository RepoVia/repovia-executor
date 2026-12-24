use std::io::{self, BufReader, Write};
use std::net::TcpStream;
use std::task::LocalWaker;
use std::time::Duration;

use crate::executor::Registration;
use crate::{AsyncReadLineFuture, AsyncWriteAllFuture, NetExecutor};

pub struct AsyncTcpStream {
    registration: Registration,
    reader: BufReader<TcpStream>,
}

impl AsyncTcpStream {
    pub fn new(
        stream: TcpStream,
        executor: NetExecutor,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        stream.set_nonblocking(true)?;
        let registration = executor.reactor().add(&stream)?;
        Ok(Self {
            registration,
            reader: BufReader::new(stream),
        })
    }

    /// Legacy setting. Expiry can discard a socket's waiter; it does not
    /// complete a blocked operation with a timeout error.
    pub fn set_timeout(&self, duration: Option<Duration>) {
        self.registration.set_timeout(duration);
    }

    pub fn register(&self, waker: LocalWaker) {
        self.wait_readable(waker)
            .expect("could not arm read readiness");
    }

    pub(crate) fn wait_readable(&self, waker: LocalWaker) -> io::Result<()> {
        self.registration.readable(waker)
    }

    pub(crate) fn wait_writable(&self, waker: LocalWaker) -> io::Result<()> {
        self.registration.writable(waker)
    }

    pub(crate) fn reader(&mut self) -> &mut BufReader<TcpStream> {
        &mut self.reader
    }

    pub fn read_line(&mut self) -> AsyncReadLineFuture<'_> {
        AsyncReadLineFuture::new(self)
    }

    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        self.reader.get_ref().write(buf)
    }

    pub fn write_all<'a>(&'a mut self, buf: &'a [u8]) -> AsyncWriteAllFuture<'a> {
        AsyncWriteAllFuture::new(self, buf)
    }
}
