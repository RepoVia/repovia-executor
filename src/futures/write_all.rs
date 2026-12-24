use std::future::Future;
use std::io::ErrorKind;
use std::pin::Pin;
use std::task::{Context, Poll};

use crate::AsyncTcpStream;

pub struct AsyncWriteAllFuture<'a> {
    stream: &'a mut AsyncTcpStream,
    buf: &'a [u8],
    cursor: usize,
}

impl<'a> AsyncWriteAllFuture<'a> {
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
        while self.cursor < self.buf.len() {
            match self.stream.write(&self.buf[self.cursor..]) {
                Ok(0) => return Poll::Ready(None),
                Ok(written) => self.cursor += written,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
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
