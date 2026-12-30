//! Run with `cargo run --locked --example wake_once`.

use repovia_executor::NetExecutor;
use std::future::poll_fn;
use std::task::Poll;
use std::time::Duration;

fn run(mut log: impl FnMut(&'static str) + 'static) {
    let executor = NetExecutor::new();
    let mut first = true;

    // poll_fn makes a future whose poll calls this closure.
    executor.clone().spawn(poll_fn(move |cx| {
        if first {
            first = false;
            log("first poll");
            log("decide Pending");
            // Request a later poll while this poll is still running.
            cx.waker().wake_by_ref();
            log("wake requested");
            Poll::Pending
        } else {
            log("second poll");
            log("Ready");
            Poll::Ready(())
        }
    }));

    executor.run_for(Duration::from_secs(2));
}

fn main() {
    run(|event| println!("{event}"));
}

#[test]
fn self_wake_schedules_exactly_one_more_poll() {
    use std::{cell::RefCell, rc::Rc};

    let events = Rc::new(RefCell::new(Vec::new()));
    let recorded = events.clone();
    run(move |event| recorded.borrow_mut().push(event));
    assert_eq!(
        *events.borrow(),
        [
            "first poll",
            "decide Pending",
            "wake requested",
            "second poll",
            "Ready",
        ]
    );
}
