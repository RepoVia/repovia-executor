//! A registered TCP stream with buffered reads and direct nonblocking writes.

use std::cell::Cell;
use std::io::{self, BufReader, Write};
use std::net::TcpStream;
use std::task::LocalWaker;
use std::time::Duration;

use crate::executor::{Operation, Registration};
use crate::{AsyncReadLineFuture, AsyncWriteAllFuture, NetExecutor};

/// A nonblocking TCP stream associated with one executor.
///
/// Read futures share a buffered reader across lines. Write operations use
/// the underlying socket directly. The registration has one readiness slot.
pub struct AsyncTcpStream {
    registration: Registration,
    timeout: Cell<Option<Duration>>,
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
            timeout: Cell::new(None),
            reader: BufReader::new(stream),
        })
    }

    /// Set the whole-operation limit for each subsequent [read](Self::read_line)
    /// or [write](Self::write_all). The clock starts on first poll. Progress,
    /// wakes and pauses between executor runs do not reset it. Default `None`
    /// disables the limit. This does not affect synchronous [writes](Self::write).
    ///
    /// Before each attempt (including buffered reads and empty writes), expiry
    /// wins over readiness and returns `io::ErrorKind::TimedOut` (boxed for reads).
    /// Zero expires immediately. An unrepresentable deadline returns
    /// `InvalidInput`. An attempt already underway can finish. Timeout or
    /// dropping the future removes its waiter but cannot restore consumed
    /// bytes or retract a written prefix. No partial count is returned.
    pub fn set_timeout(&self, duration: Option<Duration>) {
        self.timeout.set(duration);
    }

    /// Arm one-shot read readiness, replacing any saved waiter.
    /// [`Self::read_line`] handles this itself when the socket would block.
    ///
    /// # Panics
    ///
    /// Panics if arming readiness fails, including after the executor is dropped.
    pub fn register(&self, waker: LocalWaker) {
        self.registration
            .readable(waker)
            .expect("could not arm read readiness");
    }

    // Split the borrow so the operation guard can clean up independently
    // of the buffered I/O. Never expose socket replacement to callers.
    pub(crate) fn operation(&mut self) -> (Operation<'_>, &mut BufReader<TcpStream>) {
        (
            Operation::new(&self.registration, self.timeout.get()),
            &mut self.reader,
        )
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
    /// as necessary. Returns `io::Result<()>` to distinguish [timeouts](Self::set_timeout),
    /// socket and registration errors, and `WriteZero`. Success means the socket
    /// accepted the bytes. The peer may still have to read them.
    pub fn write_all<'a>(&'a mut self, buf: &'a [u8]) -> AsyncWriteAllFuture<'a> {
        AsyncWriteAllFuture::new(self, buf)
    }
}
