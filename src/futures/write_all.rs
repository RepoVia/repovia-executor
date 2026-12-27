//! Writes a buffer to a TCP stream, resuming at the first unwritten byte.

use std::future::Future;
use std::io::{self, ErrorKind, Write};
use std::net::TcpStream;
use std::pin::Pin;
use std::task::{Context, Poll};

use crate::{executor::Operation, AsyncTcpStream};

/// Future that writes a borrowed buffer to the exclusively borrowed write side.
pub struct AsyncWriteAllFuture<'a> {
    operation: Operation<'a>,
    stream: &'a TcpStream,
    remaining: &'a [u8],
}

impl<'a> AsyncWriteAllFuture<'a> {
    /// Borrow the stream and buffer without writing to the socket yet.
    pub fn new(stream: &'a mut AsyncTcpStream, buf: &'a [u8]) -> Self {
        let (operation, reader) = stream.operation();
        Self::from_parts(operation, reader.get_ref(), buf)
    }

    pub(crate) fn from_parts(
        operation: Operation<'a>,
        stream: &'a TcpStream,
        buf: &'a [u8],
    ) -> Self {
        Self {
            operation,
            stream,
            remaining: buf,
        }
    }
}

impl Future for AsyncWriteAllFuture<'_> {
    type Output = io::Result<()>;

    fn poll(self: Pin<&mut Self>, ctx: &mut Context<'_>) -> Poll<Self::Output> {
        // Retain only the unwritten suffix across polls.
        let this = self.get_mut();
        loop {
            this.operation.check()?;
            if this.remaining.is_empty() {
                return Poll::Ready(Ok(()));
            }
            match this.stream.write(this.remaining) {
                Ok(0) => return Poll::Ready(Err(ErrorKind::WriteZero.into())),
                Ok(n) if n == this.remaining.len() => return Poll::Ready(Ok(())),
                Ok(n) => this.remaining = &this.remaining[n..],
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    this.operation.wait_writable(ctx.local_waker().clone())?;
                    return Poll::Pending;
                }
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
    }
}
