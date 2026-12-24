use std::future::Future;
use std::pin::Pin;

mod net_executor;
mod net_task;
mod reactor;

pub(crate) use reactor::Registration;

pub use net_executor::NetExecutor;
pub use net_task::NetTask;
pub type BoxFuture = Pin<Box<dyn Future<Output = ()> + 'static>>;
