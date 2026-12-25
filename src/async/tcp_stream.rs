//! A registered TCP stream with buffered reads and direct nonblocking writes.

use std::io::{self, BufReader, Write};
use std::net::TcpStream;
use std::task::LocalWaker;
use std::time::Duration;

use crate::executor::Registration;
use crate::{AsyncReadLineFuture, AsyncWriteAllFuture, NetExecutor};

/// A nonblocking TCP stream associated with one executor.
///
/// Read futures share a buffered reader across lines. Write operations use
/// the underlying socket directly. The registration has one readiness slot.
pub struct AsyncTcpStream {
    registration: Registration,
    reader: BufReader<TcpStream>,
}

impl AsyncTcpStream {
    /// Make an existing stream nonblocking and register it with `executor`.
    ///
    /// # Errors
    ///
    /// Returns an error if enabling nonblocking mode or registration fails.
    pub fn new(
        stream: TcpStream,
        executor: NetExecutor,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        stream.set_nonblocking(true)?;
        let registration = executor.add(&stream)?;
        Ok(Self {
            registration,
            reader: BufReader::new(stream),
        })
    }

    /// Set a legacy waiter expiry measured from this call, or clear it with `None`.
    ///
    /// This does not set an operation deadline. After a poller wait, expiry
    /// can discard the socket's waiter without waking its task or returning a
    /// timeout error. It does not shorten the poller's wait. After the executor
    /// is dropped, this method has no effect.
    pub fn set_timeout(&self, duration: Option<Duration>) {
        self.registration.set_timeout(duration);
    }

    /// Arm one-shot read readiness, replacing any saved waiter.
    /// [`Self::read_line`] handles this itself when the socket would block.
    ///
    /// # Panics
    ///
    /// Panics if arming readiness fails, including after the executor is dropped.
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

    // Keep mutable access internal: replacing the reader's socket would leave
    // readiness tracking the old descriptor while reads use a different socket.
    pub(crate) fn reader(&mut self) -> &mut BufReader<TcpStream> {
        &mut self.reader
    }

    /// Create a lazy future for one UTF-8 line, including its newline if present.
    ///
    /// EOF returns the bytes collected so far, or an empty string if there are
    /// none. A read, readiness registration, or UTF-8 error ends the operation.
    /// There is no maximum line length.
    pub fn read_line(&mut self) -> AsyncReadLineFuture<'_> {
        AsyncReadLineFuture::new(self)
    }

    /// Try one nonblocking write without arming readiness. A successful call
    /// can write fewer bytes than requested. Use [`Self::write_all`] to handle
    /// partial writes and wait when the socket returns `WouldBlock`.
    ///
    /// # Errors
    ///
    /// Returns the socket's write error, including `WouldBlock`.
    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        self.reader.get_ref().write(buf)
    }

    /// Create a lazy future that writes the entire buffer across as many polls
    /// as necessary. The result is `Some(())` on success or `None` on a write
    /// failure or readiness registration failure. Failure does not undo bytes
    /// already written. Success does not mean the peer has read the bytes.
    pub fn write_all<'a>(&'a mut self, buf: &'a [u8]) -> AsyncWriteAllFuture<'a> {
        AsyncWriteAllFuture::new(self, buf)
    }
}
