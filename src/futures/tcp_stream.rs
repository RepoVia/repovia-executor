//! Accepts one TCP connection after the listener can make progress.

use std::error::Error;
use std::future::Future;
use std::io::ErrorKind;
use std::net::TcpStream;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Poll::Ready;

use crate::{executor::Operation, AsyncTcpListener};

/// Future for one accept on a registered nonblocking listener.
///
/// The output stream is not registered. Multiple pending accepts would
/// compete for the same waiter slot, even if they are clones of this future.
pub struct AsyncTcpStreamFuture<'a> {
    listener: &'a AsyncTcpListener,
    operation: Operation<'a>,
}
impl Clone for AsyncTcpStreamFuture<'_> {
    fn clone(&self) -> Self {
        // Only the original owns its pending registration.
        Self::new(self.listener)
    }
}
impl<'a> AsyncTcpStreamFuture<'a> {
    /// Borrow the listener without accepting a connection yet.
    pub fn new(listener: &'a AsyncTcpListener) -> Self {
        Self {
            listener,
            operation: Operation::new(&listener.registration, None),
        }
    }
}
impl Future for AsyncTcpStreamFuture<'_> {
    type Output = Result<TcpStream, Box<dyn Error>>;

    fn poll(self: Pin<&mut Self>, ctx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        loop {
            this.operation.check()?;
            match this.listener.listener().accept() {
                Ok((stream, _)) => return Ready(Ok(stream)),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    this.operation.wait_readable(ctx.local_waker().clone())?;
                    return Poll::Pending;
                }
                Err(e) => return Ready(Err(Box::new(e))),
            }
        }
    }
}
