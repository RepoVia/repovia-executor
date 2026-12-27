//! Run with `cargo run --locked --example tcp_wake`.

use repovia_executor::{AsyncTcpListener, AsyncTcpStream, NetExecutor};
use std::error::Error;
use std::future::Future;
use std::io;
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(5);
type Result<T> = std::result::Result<T, Box<dyn Error>>;

async fn echo(mut server: AsyncTcpStream) -> Result<()> {
    let request = server.read_line().await?;
    server.write_all(request.as_bytes()).await?;
    Ok(())
}

async fn request(mut client: AsyncTcpStream) -> Result<()> {
    let message = "hello, executor!\n";
    client.write_all(message.as_bytes()).await?;
    let reply = client.read_line().await?;
    if reply != message {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected echo").into());
    }
    print!("Client received: {reply}");
    Ok(())
}

// Executor tasks return (). Pass each result back to main on the same thread.
fn spawn<T: 'static>(
    executor: &NetExecutor,
    task: impl Future<Output = Result<T>> + 'static,
) -> mpsc::Receiver<Result<T>> {
    let (sender, receiver) = mpsc::channel();
    executor.clone().spawn(async move {
        let _ = sender.send(task.await);
    });
    receiver
}

fn main() -> Result<()> {
    let executor = NetExecutor::new();
    let listener = AsyncTcpListener::new(0, executor.clone())?;
    // Only setup blocks. Both endpoints run on this thread.
    let client = TcpStream::connect_timeout(&listener.listener().local_addr()?, LIMIT)?;
    let client = AsyncTcpStream::new(client, executor.clone())?;

    // Finish accept separately so no suspended task owns its executor.
    let accepted = spawn(&executor, async move { listener.accept().await });
    executor.run_for(LIMIT);
    let socket = accepted
        .try_recv()
        .map_err(|_| io::Error::other("accept did not finish"))??;
    let server = AsyncTcpStream::new(socket, executor.clone())?;

    let server_done = spawn(&executor, echo(server));
    let client_done = spawn(&executor, request(client));
    executor.run_for(LIMIT);
    server_done
        .try_recv()
        .map_err(|_| io::Error::other("server did not finish"))??;
    client_done
        .try_recv()
        .map_err(|_| io::Error::other("client did not finish"))?
}

#[test]
fn loopback_echo() -> Result<()> {
    main()
}
