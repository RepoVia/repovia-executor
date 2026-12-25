//! Accepts one TCP connection after the listener can make progress.

use std::error::Error;
use std::future::Future;
use std::io::ErrorKind;
use std::net::TcpStream;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Poll::Ready;

use crate::AsyncTcpListener;

#[allow(unused_imports)]
use log::{debug, error, info, trace, warn};

/// Future for one accept on a registered nonblocking listener.
///
/// The output stream is not registered. Multiple pending accepts would
/// compete for the same waiter slot, even if they are clones of this future.
#[derive(Clone)]
pub struct AsyncTcpStreamFuture<'a> {
    listener: &'a AsyncTcpListener,
}
impl<'a> AsyncTcpStreamFuture<'a> {
    /// Borrow the listener without accepting a connection yet.
    pub fn new(listener: &'a AsyncTcpListener) -> Self {
        AsyncTcpStreamFuture { listener }
    }
}
impl Future for AsyncTcpStreamFuture<'_> {
    type Output = Result<TcpStream, Box<dyn Error>>;

    fn poll(self: Pin<&mut Self>, ctx: &mut Context<'_>) -> Poll<Self::Output> {
        trace!("Poll called for AsyncTcpStreamFuture");
        // Try the real accept first. A readable event only asks us to retry;
        // it does not reserve a connection for this future.
        match self.listener.listener().accept() {
            Ok((stream, _)) => {
                trace!("Poll accepted a TcpStream");
                Ready(Ok(stream))
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                trace!("Poll returned WouldBlock");
                // Only return Pending if the current task has a wake path.
                self.listener.wait_readable(ctx.local_waker().clone())?;
                Poll::Pending
            }
            Err(e) => Ready(Err(Box::new(e))),
        }
    }
}
