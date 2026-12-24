#![feature(local_waker)]

use repovia_executor::{AsyncTcpStream, NetExecutor};
use std::cell::RefCell;
use std::future::{poll_fn, Future};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::pin::pin;
use std::rc::Rc;
use std::sync::mpsc::channel;
use std::task::{LocalWaker, Poll};
use std::thread;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(2);

fn tcp_pair(listener: &TcpListener) -> (TcpStream, TcpStream) {
    let client = TcpStream::connect_timeout(&listener.local_addr().unwrap(), LIMIT).unwrap();
    client.set_write_timeout(Some(LIMIT)).unwrap();
    let (server, _) = listener.accept().unwrap();
    (client, server)
}

#[test]
fn executor_responsive_multiple_connections() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let executor = NetExecutor::new();
    let (pending_tx, pending_rx) = channel();
    let (line_tx, line_rx) = channel();
    let mut clients = Vec::new();

    for (id, message) in [(1, "one\n"), (2, "two\n")] {
        let (client, server) = tcp_pair(&listener);
        let mut stream = AsyncTcpStream::new(server, executor.clone()).unwrap();
        clients.push((client, message));
        let mut first_pending = Some(pending_tx.clone());
        let line_tx = line_tx.clone();
        executor.clone().spawn(async move {
            let mut read = pin!(stream.read_line());
            let line = poll_fn(|cx| {
                let result = read.as_mut().poll(cx);
                if result.is_pending() {
                    if let Some(tx) = first_pending.take() {
                        tx.send(id).unwrap();
                    }
                }
                result
            })
            .await
            .unwrap();
            line_tx.send((id, line)).unwrap();
        });
    }
    drop(pending_tx);
    drop(line_tx);

    // A ready task must still run when both readers are waiting for data.
    let (done_tx, done_rx) = channel();
    executor
        .clone()
        .spawn(async move { done_tx.send(()).unwrap() });
    let sender = thread::spawn(move || {
        let mut pending = [
            pending_rx.recv_timeout(LIMIT).unwrap(),
            pending_rx.recv_timeout(LIMIT).unwrap(),
        ];
        pending.sort();
        assert_eq!(pending, [1, 2]);
        done_rx.recv_timeout(LIMIT).unwrap();
        for (client, message) in &mut clients {
            client.write_all(message.as_bytes()).unwrap();
        }
    });

    executor.run_for(LIMIT);
    sender.join().unwrap();
    let mut lines: Vec<_> = line_rx.try_iter().collect();
    lines.sort_by_key(|(id, _)| *id);
    assert_eq!(lines, [(1, "one\n".into()), (2, "two\n".into())]);
}

#[test]
fn cloned_local_wakers_schedule_without_repolling_after_completion() {
    let executor = NetExecutor::new();
    let retained = Rc::new(RefCell::new(None::<LocalWaker>));
    let retained_by_task = retained.clone();
    let (done_tx, done_rx) = channel();
    let mut polls = 0;
    executor.clone().spawn(poll_fn(move |cx| {
        polls += 1;
        match polls {
            1 => {
                let waker = cx.local_waker().clone();
                *retained_by_task.borrow_mut() = Some(waker.clone());
                waker.wake_by_ref();
                waker.wake();
                Poll::Pending
            }
            2 => {
                done_tx.send(()).unwrap();
                Poll::Ready(())
            }
            _ => panic!("completed future was polled"),
        }
    }));
    executor.run_for(LIMIT);
    assert_eq!(done_rx.try_iter().count(), 1);

    let stale = retained.borrow_mut().take().unwrap();
    stale.wake();
    executor.run_for(LIMIT);
    assert_eq!(done_rx.try_iter().count(), 0);
}

#[test]
fn standard_waker_can_schedule_from_another_thread() {
    let executor = NetExecutor::new();
    let (wake_tx, wake_rx) = channel::<std::task::Waker>();
    let (done_tx, done_rx) = channel();
    let sender = thread::spawn(move || wake_rx.recv_timeout(LIMIT).unwrap().wake());
    let mut wake_tx = Some(wake_tx);
    executor.clone().spawn(poll_fn(move |cx| {
        if let Some(tx) = wake_tx.take() {
            tx.send(cx.waker().clone()).unwrap();
            Poll::Pending
        } else {
            done_tx.send(()).unwrap();
            Poll::Ready(())
        }
    }));
    executor.run_for(LIMIT);
    sender.join().unwrap();
    done_rx.try_recv().unwrap();
}

#[test]
fn read_line_keeps_split_utf8_and_bytes_after_the_newline() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let (mut client, server) = tcp_pair(&listener);
    client.write_all(b"caf\xc3").unwrap();
    let executor = NetExecutor::new();
    let mut stream = AsyncTcpStream::new(server, executor.clone()).unwrap();
    let (line_tx, line_rx) = channel();
    executor.clone().spawn(async move {
        let mut sent = false;
        let line = {
            let mut read = pin!(stream.read_line());
            poll_fn(|cx| {
                let result = read.as_mut().poll(cx);
                if !sent && result.is_pending() {
                    client.write_all(b"\xa9\nnext\n").unwrap();
                    client.shutdown(std::net::Shutdown::Write).unwrap();
                    sent = true;
                }
                result
            })
            .await
            .unwrap()
        };
        let next = stream.read_line().await.unwrap();
        let eof = stream.read_line().await.unwrap();
        line_tx.send((line, next, eof)).unwrap();
    });
    executor.run_for(LIMIT);
    assert_eq!(
        line_rx.try_recv().unwrap(),
        ("café\n".into(), "next\n".into(), "".into())
    );
}

#[test]
fn dropping_the_stream_closes_its_registered_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let (mut client, server) = tcp_pair(&listener);
    client.set_read_timeout(Some(LIMIT)).unwrap();
    let executor = NetExecutor::new();
    let stream = AsyncTcpStream::new(server, executor.clone()).unwrap();

    drop(stream);
    // The client sees EOF even though the poller is still alive.
    assert_eq!(client.read(&mut [0]).unwrap(), 0);
    drop(executor);
}
