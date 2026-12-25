//! Demonstrates a socket-readiness wake on a localhost TCP connection.
//!
//! Run with `cargo run --locked --example tcp_wake`.

use repovia_executor::{AsyncTcpStream, NetExecutor};
use std::cell::RefCell;
use std::future::{poll_fn, Future};
use std::io::{self, Write};
use std::net::{TcpListener, TcpStream};
use std::pin::pin;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const LINE: &str = "hello, executor!\n";
const LIMIT: Duration = Duration::from_secs(5);

thread_local! {
    static TRACE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn report(event: impl Into<String>) {
    let event = event.into();
    println!("{event}");
    TRACE.with_borrow_mut(|events| events.push(event));
}

// Record the executor's wake trace, not a message from the sending thread.
struct ReadinessLog;

impl log::Log for ReadinessLog {
    fn enabled(&self, meta: &log::Metadata<'_>) -> bool {
        meta.target() == "repovia_executor::readiness"
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            report(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

fn run_lesson() -> Vec<String> {
    log::set_logger(&ReadinessLog).unwrap();
    log::set_max_level(log::LevelFilter::Trace);

    let deadline = Instant::now() + LIMIT;
    let remaining = move || deadline.saturating_duration_since(Instant::now());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client =
        TcpStream::connect_timeout(&listener.local_addr().unwrap(), remaining()).unwrap();
    // The connection is already in the listen queue. Do not block to accept it.
    listener.set_nonblocking(true).unwrap();
    let (stream, _) = listener.accept().unwrap();
    let executor = NetExecutor::new();
    let mut stream = AsyncTcpStream::new(stream, executor.clone()).unwrap();
    let (pending_tx, pending_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();

    let sender = thread::spawn(
        move || -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            // Wait for the first actual Pending result, not a sleep or a guess.
            pending_rx.recv_timeout(remaining())?;
            let timeout = remaining();
            if timeout.is_zero() {
                return Err(io::Error::from(io::ErrorKind::TimedOut).into());
            }
            client.set_write_timeout(Some(timeout))?;
            client.write_all(LINE.as_bytes())?;
            // Keep the connection open until the reader completes; do not wake it with EOF.
            done_rx.recv_timeout(remaining())?;
            Ok(())
        },
    );

    executor.clone().spawn(async move {
        let mut read_line = pin!(stream.read_line());
        let mut first = Some(pending_tx);
        // Observe the read future's real Poll result without changing its waker.
        // Returning that result lets the outer .await suspend or resume as usual.
        let line = poll_fn(|cx| {
            report(if first.is_some() { "poll" } else { "repoll" });
            let result = read_line.as_mut().poll(cx);
            if result.is_pending() {
                report("Pending");
                if let Some(tx) = first.take() {
                    tx.send(()).unwrap();
                }
            }
            result
        })
        .await
        .unwrap();
        report(format!("Ready({line:?})"));
        assert_eq!(line, LINE);
        done_tx.send(()).unwrap();
    });

    executor.run_for(remaining());
    drop(executor);
    sender.join().unwrap().unwrap();
    assert!(Instant::now() < deadline, "lesson exceeded the deadline");
    TRACE.with_borrow_mut(std::mem::take)
}

fn main() {
    run_lesson();
}

#[test]
fn tcp_read_pends_wakes_and_completes_once() {
    // The watchdog also bounds the test if the executor fails to respect run_for.
    let (exit_tx, exit_rx) = mpsc::channel();
    let worker = thread::spawn(move || exit_tx.send(run_lesson()).unwrap());
    let trace = exit_rx
        .recv_timeout(LIMIT + Duration::from_secs(1))
        .unwrap();
    worker.join().unwrap();
    assert_eq!(
        trace,
        [
            "poll",
            "Pending",
            "readiness wake",
            "repoll",
            "Ready(\"hello, executor!\\n\")"
        ]
    );
}
