#![feature(local_waker)]

use repovia_executor::{AsyncTcpListener, AsyncTcpStream, NetExecutor};
use std::cell::RefCell;
use std::future::{poll_fn, Future};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::pin::pin;
use std::rc::Rc;
use std::sync::mpsc::{channel, RecvTimeoutError, TryRecvError};
use std::task::{LocalWaker, Poll};
use std::thread;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(2);
const LONG_BUDGET: Duration = Duration::from_secs(30);

fn assert_returns(f: impl FnOnce() + Send + 'static) {
    // Create the !Send executor on the worker. On timeout, do not join a
    // worker that could be stuck in an unbounded poller wait.
    let (finished_tx, finished_rx) = channel();
    let worker = thread::spawn(move || {
        f();
        let _ = finished_tx.send(());
    });
    assert_ne!(
        finished_rx.recv_timeout(LIMIT),
        Err(RecvTimeoutError::Timeout),
        "executor did not return within {LIMIT:?}"
    );
    worker.join().unwrap();
}

#[test]
fn run_returns_when_empty() {
    assert_returns(|| NetExecutor::new().run());
}

#[test]
fn run_drains_after_wake_and_can_be_reused() {
    assert_returns(|| {
        let executor = NetExecutor::new();
        let (wake_tx, wake_rx) = channel::<std::task::Waker>();
        let sender = thread::spawn(move || {
            let waker = wake_rx.recv_timeout(LIMIT).unwrap();
            waker.wake_by_ref();
            waker
        });
        let (done_tx, done_rx) = channel();
        let mut wake_tx = Some(wake_tx);
        executor.clone().spawn(poll_fn(move |cx| {
            if let Some(tx) = wake_tx.take() {
                tx.send(cx.waker().clone()).unwrap();
                Poll::Pending
            } else {
                done_tx.send("first").unwrap();
                Poll::Ready(())
            }
        }));
        executor.clone().run();
        assert_eq!(done_rx.try_recv().unwrap(), "first");

        let stale_waker = sender.join().unwrap();
        stale_waker.wake();
        let (done_tx, done_rx) = channel();
        executor.clone().spawn(async move {
            done_tx.send("second").unwrap();
        });
        executor.run();
        assert_eq!(done_rx.try_recv().unwrap(), "second");
    });
}

#[test]
fn run_for_returns_early_when_empty_or_drained() {
    assert_returns(|| {
        let executor = NetExecutor::new();
        executor.run_for(LONG_BUDGET);
        let (done_tx, done_rx) = channel();
        executor
            .clone()
            .spawn(async move { done_tx.send(()).unwrap() });
        executor.run_for(LONG_BUDGET);
        done_rx.try_recv().unwrap();
    });
}

#[test]
fn run_for_keeps_pending_task_after_deadline() {
    assert_returns(|| {
        let executor = NetExecutor::new();
        let (wake_tx, wake_rx) = channel();
        let (done_tx, done_rx) = channel();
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

        let budget = Duration::from_millis(100);
        let started = Instant::now();
        executor.run_for(budget);
        assert!(started.elapsed() >= budget, "returned with a pending task");
        assert_eq!(done_rx.try_recv(), Err(TryRecvError::Empty));

        wake_rx.try_recv().unwrap().wake();
        executor.run_for(LONG_BUDGET);
        done_rx.try_recv().unwrap();
    });
}

#[test]
fn run_for_does_not_interrupt_a_poll_at_the_deadline() {
    assert_returns(|| {
        let executor = NetExecutor::new();
        let budget = Duration::from_millis(100);
        let (done_tx, done_rx) = channel();
        executor.clone().spawn(async move {
            // Intentionally block one poll until after the drive deadline.
            thread::sleep(budget);
            done_tx.send(()).unwrap();
        });
        executor.run_for(budget);
        done_rx.try_recv().unwrap();
    });
}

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

#[test]
fn dropping_executor_drops_task_with_armed_read() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (_client, server) = tcp_pair(&listener);
    let executor = NetExecutor::new();
    let mut stream = AsyncTcpStream::new(server, executor.clone()).unwrap();
    let probe = Rc::new(());
    let task_lifetime = Rc::downgrade(&probe);
    stream.set_timeout(Some(LONG_BUDGET));
    let (pending_tx, pending_rx) = channel();

    executor.clone().spawn(async move {
        let _probe = probe;
        let mut read = pin!(stream.read_line());
        poll_fn(|cx| {
            let result = read.as_mut().poll(cx);
            assert!(result.is_pending());
            pending_tx.send(()).unwrap();
            result
        })
        .await
        .unwrap();
    });

    executor.run_for(Duration::from_millis(50));
    pending_rx.try_recv().expect("read never reached Pending");
    assert!(task_lifetime.upgrade().is_some());
    drop(executor);
    assert!(task_lifetime.upgrade().is_none());
}

#[test]
fn stream_outlives_executor_but_cannot_arm_another_read() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (mut client, server) = tcp_pair(&listener);
    client.set_read_timeout(Some(LIMIT)).unwrap();
    let executor = NetExecutor::new();
    let mut stream = AsyncTcpStream::new(server, executor.clone()).unwrap();
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(pin!(stream.read_line()).poll(&mut cx).is_pending());
    drop(executor);

    stream.set_timeout(Some(LIMIT));
    assert_eq!(stream.write(b"x").unwrap(), 1);
    let mut byte = [0];
    client.read_exact(&mut byte).unwrap();
    assert_eq!(byte, *b"x");
    assert!(matches!(
        pin!(stream.read_line()).poll(&mut cx),
        Poll::Ready(Err(_))
    ));
    drop(stream);
    assert_eq!(client.read(&mut byte).unwrap(), 0);
}

#[test]
fn accept_then_read_each_need_a_readiness_wake() {
    let executor = NetExecutor::new();
    let listener = AsyncTcpListener::new(0, executor.clone()).unwrap();
    let address = listener.listener().local_addr().unwrap();
    let (tx, rx) = channel();
    executor.clone().spawn(async move {
        let mut accept = pin!(listener.accept());
        let mut client = None;
        let socket = poll_fn(|cx| {
            let result = accept.as_mut().poll(cx);
            if result.is_pending() && client.is_none() {
                client = Some(TcpStream::connect_timeout(&address, LIMIT).unwrap());
            }
            result
        })
        .await
        .unwrap();
        tx.send((socket, client.unwrap())).unwrap();
    });
    executor.run_for(LIMIT);
    let (socket, mut client) = rx.try_recv().unwrap();
    client.set_write_timeout(Some(LIMIT)).unwrap();
    let mut stream = AsyncTcpStream::new(socket, executor.clone()).unwrap();
    let (tx, rx) = channel();
    executor.clone().spawn(async move {
        let mut read = pin!(stream.read_line());
        let mut polls = 0;
        let line = poll_fn(|cx| {
            polls += 1;
            let result = read.as_mut().poll(cx);
            if polls == 1 {
                assert!(result.is_pending());
                // No self-wake or timer. Only the socket can schedule a repoll.
                client.write_all(b"hello\n").unwrap();
            }
            result
        })
        .await
        .unwrap();
        assert!(polls >= 2);
        tx.send(line).unwrap();
    });
    executor.run_for(LIMIT);
    assert_eq!(rx.try_recv().unwrap(), "hello\n");
}

fn stream_pair(executor: &NetExecutor) -> (TcpStream, AsyncTcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let (peer, socket) = tcp_pair(&listener);
    peer.set_read_timeout(Some(LIMIT)).unwrap();
    (peer, AsyncTcpStream::new(socket, executor.clone()).unwrap())
}

fn read_error(error: Box<dyn std::error::Error>) -> ErrorKind {
    error.downcast::<io::Error>().unwrap().kind()
}

#[test]
fn run_wakes_partial_read_on_timeout_then_reuses_stream() {
    assert_returns(|| {
        let executor = NetExecutor::new();
        let (mut peer, mut stream) = stream_pair(&executor);
        // The short deadline must win even with another socket asleep.
        let (mut signal, mut other) = stream_pair(&executor);
        other.set_timeout(Some(LONG_BUDGET));
        executor.clone().spawn(async move {
            assert_eq!(other.read_line().await.unwrap(), "done\n");
        });
        peer.write_all(b"discard").unwrap();
        stream.set_timeout(Some(Duration::from_millis(60)));
        executor.clone().spawn(async move {
            let mut polls = 0;
            let error = {
                let mut read = pin!(stream.read_line());
                poll_fn(|cx| {
                    polls += 1;
                    let result = read.as_mut().poll(cx);
                    if polls == 1 {
                        assert!(result.is_pending());
                    }
                    result
                })
                .await
                .unwrap_err()
            };
            assert_eq!(read_error(error), ErrorKind::TimedOut);
            assert!(polls >= 2);
            signal.write_all(b"done\n").unwrap();
            stream.set_timeout(None);
            peer.write_all(b"ok\nlast").unwrap();
            peer.shutdown(std::net::Shutdown::Write).unwrap();
            assert_eq!(stream.read_line().await.unwrap(), "ok\n");
            assert_eq!(stream.read_line().await.unwrap(), "last");
            assert_eq!(stream.read_line().await.unwrap(), "");
        });
        executor.run();
    });
}

#[test]
fn paused_deadline_beats_new_readiness_on_resume() {
    assert_returns(|| {
        let executor = NetExecutor::new();
        let (mut peer, mut stream) = stream_pair(&executor);
        let limit = Duration::from_millis(150);
        stream.set_timeout(Some(limit));
        let (tx, rx) = channel();
        executor.clone().spawn(async move {
            let error = stream.read_line().await.unwrap_err();
            assert_eq!(read_error(error), ErrorKind::TimedOut);
            tx.send(stream.read_line().await.unwrap()).unwrap();
        });
        executor.run_for(Duration::from_millis(30));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        // Let real time elapse with the driver stopped.
        thread::sleep(limit);
        peer.write_all(b"still here\n").unwrap();
        executor.run();
        assert_eq!(rx.try_recv().unwrap(), "still here\n");
    });
}

#[test]
fn invalid_and_zero_limits_do_no_io() {
    let executor = NetExecutor::new();
    let (mut peer, mut stream) = stream_pair(&executor);
    peer.write_all(b"\xff\nok\n").unwrap();
    let (tx, rx) = channel();
    executor.clone().spawn(async move {
        for (limit, kind) in [
            (Duration::ZERO, ErrorKind::TimedOut),
            (Duration::MAX, ErrorKind::InvalidInput),
        ] {
            stream.set_timeout(Some(limit));
            assert_eq!(read_error(stream.read_line().await.unwrap_err()), kind);
            assert_eq!(stream.write_all(b"x").await.unwrap_err().kind(), kind);
            assert_eq!(stream.write_all(b"").await.unwrap_err().kind(), kind);
        }
        stream.set_timeout(None);
        assert!(stream
            .read_line()
            .await
            .unwrap_err()
            .is::<std::string::FromUtf8Error>());
        assert_eq!(stream.read_line().await.unwrap(), "ok\n");
        stream.write_all(b"y").await.unwrap();
        tx.send(()).unwrap();
    });
    executor.run_for(LIMIT);
    rx.try_recv().unwrap();
    let mut data = Vec::new();
    peer.read_to_end(&mut data).unwrap();
    assert_eq!(data, b"y");
}

// Withhold all peer reads until the write actually pends. A payload larger
// than typical Linux loopback queues gives us a partial write to resume.
fn backpressure(timeout: bool) {
    let executor = NetExecutor::new();
    let (mut peer, mut stream) = stream_pair(&executor);
    let mut payload = vec![0; 16 * 1024 * 1024];
    for (i, block) in payload.as_chunks_mut::<1024>().0.iter_mut().enumerate() {
        block[..8].copy_from_slice(&(i as u64).to_le_bytes());
    }
    let payload = Rc::new(payload);
    let (start, drain) = channel();
    let reader = thread::spawn(move || {
        drain.recv_timeout(LIMIT).unwrap();
        let mut data = Vec::new();
        peer.read_to_end(&mut data).unwrap();
        data
    });
    if timeout {
        stream.set_timeout(Some(Duration::from_millis(100)));
    }
    let expected = payload.clone();
    executor.clone().spawn(async move {
        let mut pending = false;
        let result = {
            let mut write = pin!(stream.write_all(&payload));
            poll_fn(|cx| {
                let result = write.as_mut().poll(cx);
                if result.is_pending() && !pending {
                    pending = true;
                    if !timeout {
                        start.send(()).unwrap();
                    }
                }
                result
            })
            .await
        };
        assert!(pending, "payload did not force backpressure");
        if timeout {
            assert_eq!(result.unwrap_err().kind(), ErrorKind::TimedOut);
            start.send(()).unwrap();
            stream.set_timeout(None);
        } else {
            result.unwrap();
        }
        stream.write_all(b"end").await.unwrap();
    });
    executor.run();
    let mut data = reader.join().unwrap();
    assert!(data.ends_with(b"end"));
    data.truncate(data.len() - 3);
    assert!(expected.starts_with(&data));
    if timeout {
        assert!(!data.is_empty() && data.len() < expected.len());
    } else {
        assert_eq!(data.len(), expected.len());
    }
}

#[test]
fn write_resumes_after_backpressure() {
    assert_returns(|| backpressure(false));
}

#[test]
fn run_wakes_blocked_write_on_timeout_and_stream_recovers() {
    assert_returns(|| backpressure(true));
}

#[derive(Clone, Copy, PartialEq)]
enum Finish {
    Ready,
    Timeout,
    Cancel,
}

// Poll once before allowing any peer I/O. Cancellation takes place on the
// next executor pass, after both tasks have installed their own wakers.
async fn stalled<F: Future>(future: F, cancel: bool) -> Option<F::Output> {
    let mut future = pin!(future);
    let mut first = true;
    poll_fn(|cx| {
        if first {
            first = false;
            assert!(future.as_mut().poll(cx).is_pending());
            if cancel {
                cx.waker().wake_by_ref();
            }
            Poll::Pending
        } else if cancel {
            Poll::Ready(None)
        } else {
            future.as_mut().poll(cx).map(Some)
        }
    })
    .await
}

fn split_pair(read_first: bool, finish: Finish) {
    let executor = NetExecutor::new();
    let (peer, stream) = stream_pair(&executor);
    let mut drain = AsyncTcpStream::new(peer.try_clone().unwrap(), executor.clone()).unwrap();
    let (mut reader, mut writer) = stream.into_split().unwrap();
    let short = Some(Duration::from_millis(100));
    if finish == Finish::Timeout {
        if read_first {
            reader.set_timeout(short);
        } else {
            writer.set_timeout(short);
        }
    }
    let (done, results) = channel();
    let read_done = done.clone();
    let size = 16 * 1024 * 1024;
    let drained = done.clone();
    let drain_peer = async move {
        let line = drain.read_line().await.unwrap();
        assert_eq!(line.len(), size);
        assert!(line.ends_with('\n'));
        drained.send("drained").unwrap();
    };
    let mut reply = peer.try_clone().unwrap();

    // The first task to finish releases the other by sending a line or
    // draining the peer. Neither task polls the other task's future.
    let read_end = if read_first { finish } else { Finish::Ready };
    let write_end = if read_first { Finish::Ready } else { finish };
    let (after_read, initial_drain) = if read_first {
        (Some(drain_peer), None)
    } else {
        (None, Some(drain_peer))
    };
    executor.clone().spawn(async move {
        let result = stalled(reader.read_line(), read_end == Finish::Cancel).await;
        match read_end {
            Finish::Ready => assert_eq!(
                result.unwrap().unwrap(),
                if read_first { "" } else { "reply\n" }
            ),
            Finish::Timeout => assert_eq!(
                read_error(result.unwrap().unwrap_err()),
                ErrorKind::TimedOut
            ),
            Finish::Cancel => assert!(result.is_none()),
        }
        drop(reader);
        read_done.send("read").unwrap();
        if let Some(drain) = after_read {
            drain.await;
        }
    });
    executor.clone().spawn(async move {
        let mut data = vec![b'x'; size];
        data[size - 1] = b'\n';
        let result = stalled(writer.write_all(&data), write_end == Finish::Cancel).await;
        match write_end {
            Finish::Ready => result.unwrap().unwrap(),
            Finish::Timeout => assert_eq!(result.unwrap().unwrap_err().kind(), ErrorKind::TimedOut),
            Finish::Cancel => assert!(result.is_none()),
        }
        drop(writer);
        done.send("write").unwrap();
        if !read_first {
            reply.write_all(b"reply\n").unwrap();
        }
    });
    // Spawn last so both directions hit Pending before triggering readiness.
    executor.clone().spawn(async move {
        if finish == Finish::Ready {
            if let Some(drain) = initial_drain {
                drain.await;
            } else {
                peer.shutdown(std::net::Shutdown::Write).unwrap();
            }
        }
    });
    executor.run_for(Duration::from_secs(5));
    let mut results = results.try_iter().collect::<Vec<_>>();
    if write_end == Finish::Ready {
        assert!(results.contains(&"drained"));
        results.retain(|event| *event != "drained");
    }
    let expected = if read_first {
        ["read", "write"]
    } else {
        ["write", "read"]
    };
    assert_eq!(results, expected);
}

#[test]
fn split_read_finishes_while_write_is_backpressured() {
    split_pair(true, Finish::Ready);
    split_pair(true, Finish::Timeout);
    split_pair(true, Finish::Cancel);
}

#[test]
fn split_write_finishes_while_read_is_pending() {
    split_pair(false, Finish::Ready);
    split_pair(false, Finish::Timeout);
    split_pair(false, Finish::Cancel);
}
