//! Writes a buffer to a TCP stream, resuming at the first unwritten byte.

use std::future::Future;
use std::io::ErrorKind;
use std::pin::Pin;
use std::task::{Context, Poll};

use crate::AsyncTcpStream;

/// Future that writes a borrowed buffer to an exclusively borrowed stream.
///
/// It reports `Some(())` once the socket accepts all bytes. `None` reports a
/// failure and does not undo a partial write.
pub struct AsyncWriteAllFuture<'a> {
    stream: &'a mut AsyncTcpStream,
    buf: &'a [u8],
    cursor: usize,
}

impl<'a> AsyncWriteAllFuture<'a> {
    /// Borrow the stream and buffer without writing to the socket yet.
    pub fn new(stream: &'a mut AsyncTcpStream, buf: &'a [u8]) -> Self {
        Self {
            stream,
            buf,
            cursor: 0,
        }
    }
}

impl Future for AsyncWriteAllFuture<'_> {
    type Output = Option<()>;

    fn poll(mut self: Pin<&mut Self>, ctx: &mut Context<'_>) -> Poll<Self::Output> {
        // The cursor survives Pending so a retry never sends the prefix twice.
        while self.cursor < self.buf.len() {
            match self.stream.write(&self.buf[self.cursor..]) {
                Ok(0) => return Poll::Ready(None),
                Ok(written) => self.cursor += written,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    // Wait for send buffer space, not incoming data. If arming
                    // fails, finish with None rather than waiting for no wake.
                    if self.stream.wait_writable(ctx.local_waker().clone()).is_ok() {
                        return Poll::Pending;
                    }
                    return Poll::Ready(None);
                }
                Err(_) => return Poll::Ready(None),
            }
        }
        Poll::Ready(Some(()))
    }
}
