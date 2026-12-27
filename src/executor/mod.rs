//! Task storage, wake scheduling, and the socket readiness driver.

use std::future::Future;
use std::pin::Pin;

mod net_executor;
mod net_task;

pub(crate) use net_executor::{Operation, Registration};

pub use net_executor::NetExecutor;
pub use net_task::NetTask;
/// Pinned storage for task futures with different concrete types and unit output.
pub type BoxFuture = Pin<Box<dyn Future<Output = ()> + 'static>>;
