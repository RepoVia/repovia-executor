# TCP operations and cleanup

After [one read](tcp-read.md), follow what changes when the resource,
direction or reason for waking changes.

## Accept a connection

[`listener.accept().await`](../src/futures/tcp_stream.rs#L28-L55) retries
interruptions and waits for readability on `WouldBlock`. Here the resource
is the listener. The result is a raw TCP stream. Wrap it with
[AsyncTcpStream::new](../src/async/tcp_stream.rs#L28-L39) to enable
nonblocking I/O and register the new socket separately.

Keep one accept outstanding, even if you clone the future. Another arm
replaces the same waiter. There is no accept deadline. The
[delayed connection test](../tests/executor.rs#L359-L380) connects only
after accept yields.

## Write under backpressure

A slow peer can let the send buffer fill. [write](../src/async/tcp_stream.rs#L124-L133)
tries once and can return a short count or `WouldBlock`.
[write_all](../src/futures/write_all.rs#L38-L62) borrows the buffer,
advances past each accepted prefix and retries interruptions. On
`WouldBlock` it arms writability and yields. A wake lets it resume with
the unwritten suffix. Zero progress on a nonempty write gives `WriteZero`.
Success means the local socket accepted everything. The peer might still
have unread data.

The [backpressure tests](../tests/executor.rs#L516-L583) withhold peer
reads until the write stalls. Compare draining immediately after that
stall with draining only after timeout. The second peer gets a prefix.

## Which clock expired?

- **Operation deadline.** [set_timeout](../src/async/tcp_stream.rs#L79-L92)
  supplies a duration for subsequent line reads and async writes. Default
  `None` disables it. Manual registration and synchronous writes ignore it.
  [Operation::check](../src/executor/net_executor.rs#L284-L297) first clears
  any previous wait. On first poll it computes one absolute deadline.
  Overflow gives `InvalidInput`. Before each attempt, even a buffered read
  or empty write, `now >= deadline` gives `TimedOut`. Zero expires immediately.
  An attempt already underway can finish. Progress and wakes never reset
  the clock. See [zero and overflow](../tests/executor.rs#L483-L514).
- **Run budget.** [run_for](../src/executor/net_executor.rs#L114-L167)
  checks the budget before each task pass. Expiry leaves pending tasks
  available for a later run. It cannot interrupt a pass. Both run methods
  [bound the poller wait](../src/executor/net_executor.rs#L180-L212) by the
  earliest waiter deadline. Dispatch takes ready keys first, then expired
  waiters still in the map. Either wake leads to the same deadline check
  before I/O. Even if data arrives, an expired operation loses its chance
  to read it. In the [pause and resume test](../tests/executor.rs#L460-L481)
  the clock keeps running while the executor is stopped and the next read
  gets the untouched line.

`write_all().await` returns `io::Result<()>` (formerly `Option<()>`).
For a boxed read error, [downcast to io::Error](../tests/executor.rs#L414-L416)
to inspect the kind when applicable. Invalid UTF-8 has a different type.

## Cancel a wait or close the socket

- **Future lifetime.** Dropping a pending future [clears its waiter](../src/executor/net_executor.rs#L313-L325)
  including the deadline. This leaves the registration in place. An event
  with no matching waiter is ignored. Avoid overlapping manual `register`
  calls with operations because they share the slot. See [accept and read
  cleanup](../src/executor/net_executor.rs#L348-L387) and [write cleanup](../src/executor/net_executor.rs#L389-L426).
- **Data lifetime.** After cancellation or timeout you can reuse the socket.
  [Bytes consumed into an unfinished line](../tests/executor.rs#L418-L458)
  are lost. Already accepted writes can still reach the peer. Neither
  operation reports a partial count on timeout. Retrying a whole message
  can duplicate a prefix. Check how your protocol recovers before retrying.
- **Registration lifetime.** Each [registration](../src/executor/net_executor.rs#L63-L81)
  owns a duplicate descriptor and keeps the poller alive for cleanup.
  [Drop](../src/executor/net_executor.rs#L327-L337) deletes the descriptor
  from the poller before closing it and clears any live waiter. If deletion
  fails it logs and leaves the duplicate open for poller safety.
  The executor reference is weak. [After executor drop](../tests/executor.rs#L335-L357)
  direct I/O can still succeed, but arming a new wait fails. Async operations
  return an error and explicit `register` calls panic.

## Read and write at the same time

Move the two results of `let (mut reader, mut writer) = stream.into_split()?;`
into separate tasks on the same executor. The [split implementation](../src/async/tcp_stream.rs#L41-L77)
keeps the original buffered reader and registration. The writer gets a
socket clone and its own registration duplicate, two extra descriptors
on the same connection. Splitting consumes the stream and can fail.

Each half inherits the timeout and can change it independently. Separate
keys and one-shot interests let one direction wake, time out or cancel
while the other remains armed. Dropping a half sends no TCP shutdown.
Each operation borrows its half exclusively. There are no same-direction
queues. The compile-fail examples above show the borrow errors.

Compare [both completion orders](../tests/executor.rs#L706-L718) in the
[shared test](../tests/executor.rs#L614-L704). Both tasks stall before the
peer acts. Watch how the first task to finish releases the other.
