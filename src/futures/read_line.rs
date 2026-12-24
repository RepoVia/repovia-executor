use std::error::Error;
use std::future::Future;
use std::io::{BufRead, ErrorKind};
use std::pin::Pin;
use std::task::{Context, Poll};

use crate::AsyncTcpStream;

pub struct AsyncReadLineFuture<'a> {
    stream: &'a mut AsyncTcpStream,
    bytes: Vec<u8>,
}

impl<'a> AsyncReadLineFuture<'a> {
    pub fn new(stream: &'a mut AsyncTcpStream) -> Self {
        Self {
            stream,
            bytes: Vec::new(),
        }
    }
}

impl Future for AsyncReadLineFuture<'_> {
    type Output = Result<String, Box<dyn Error>>;

    fn poll(self: Pin<&mut Self>, ctx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let reader = this.stream.reader();
        loop {
            match reader.fill_buf() {
                Ok([]) => break,
                Ok(buf) => {
                    let newline = buf.iter().position(|&byte| byte == b'\n');
                    let count = newline.map_or(buf.len(), |index| index + 1);
                    this.bytes.extend_from_slice(&buf[..count]);
                    reader.consume(count);
                    if newline.is_some() {
                        break;
                    }
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    this.stream.wait_readable(ctx.local_waker().clone())?;
                    return Poll::Pending;
                }
                Err(error) => return Poll::Ready(Err(error.into())),
            }
        }
        // A UTF-8 code point can span two reads. Decode only after the line or EOF.
        Poll::Ready(String::from_utf8(std::mem::take(&mut this.bytes)).map_err(Into::into))
    }
}
