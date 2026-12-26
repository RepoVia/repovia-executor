//! A line reader that keeps bytes across readiness wake-ups.

use std::error::Error;
use std::future::Future;
use std::io::{BufRead, BufReader, ErrorKind};
use std::net::TcpStream;
use std::pin::Pin;
use std::task::{Context, Poll};

use crate::{executor::Operation, AsyncTcpStream};

/// Reads one UTF-8 line while holding an exclusive borrow of the read side.
///
/// Bytes consumed before `Pending` stay in this future. Dropping it at that
/// point does not put those bytes back into the stream's buffer.
pub struct AsyncReadLineFuture<'a> {
    operation: Operation<'a>,
    reader: &'a mut BufReader<TcpStream>,
    bytes: Vec<u8>,
}

impl<'a> AsyncReadLineFuture<'a> {
    /// Create a line future without reading from the socket yet.
    pub fn new(stream: &'a mut AsyncTcpStream) -> Self {
        let (operation, reader) = stream.operation();
        Self {
            operation,
            reader,
            bytes: Vec::new(),
        }
    }
}

impl Future for AsyncReadLineFuture<'_> {
    type Output = Result<String, Box<dyn Error>>;

    fn poll(self: Pin<&mut Self>, ctx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let reader = &mut this.reader;
        // Drain buffered data first. fill_buf reads from the socket only when
        // the buffer is empty; an empty successful result means EOF.
        loop {
            this.operation.check()?;
            match reader.fill_buf() {
                Ok([]) => break,
                Ok(buf) => {
                    let newline = buf.iter().position(|&byte| byte == b'\n');
                    let count = newline.map_or(buf.len(), |index| index + 1);
                    this.bytes.extend_from_slice(&buf[..count]);
                    // Leave bytes after the newline buffered for the next line.
                    reader.consume(count);
                    if newline.is_some() {
                        break;
                    }
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    // Keep partial bytes and rearm one-shot interest on each
                    // WouldBlock. If arming fails, `?` returns Ready with the error.
                    this.operation.wait_readable(ctx.local_waker().clone())?;
                    return Poll::Pending;
                }
                Err(error) => return Poll::Ready(Err(error.into())),
            }
        }
        // A UTF-8 code point can span two reads. Decode only after the line or EOF.
        Poll::Ready(String::from_utf8(std::mem::take(&mut this.bytes)).map_err(Into::into))
    }
}
