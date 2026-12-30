# Follow one loopback read

Start at [`server.read_line().await?`](../examples/tcp_wake.rs#L14-L18).
Run `cargo run --locked --example tcp_wake` from the repository root.
The printed reply confirms the round trip. Focus on the server receiving
the request, before it writes the echo.

[Setup](../examples/tcp_wake.rs#L43-L56) connects to the loopback listener
with a bounded blocking call, then drives async accept separately.
[The second run](../examples/tcp_wake.rs#L58-L66) starts with the server
task followed by the [client](../examples/tcp_wake.rs#L20-L28).
The executor visits them in insertion order on this pass. The client
hasn't written yet, so the server's first read really must yield.
Both runs have separate five-second budgets.

```text
server poll 1   empty socket -> WouldBlock -> arm + save waiter -> Pending
client poll     send request
executor        poller.wait -> server key -> take waiter -> wake task
server poll 2   retry read -> complete line -> Ready(Ok(line))
```

## What survives the first poll?

1. [read_line and operation](../src/async/tcp_stream.rs#L106-L122)
   give the [new future](../src/futures/read_line.rs#L22-L32) an exclusive
   borrow of the buffered reader, a guard borrowing the registration and
   its own byte vector. The parent task polls this future at the await.
2. [poll](../src/futures/read_line.rs#L37-L64) checks the operation and
   calls `fill_buf`. With no buffered bytes it tries the nonblocking socket.
   `WouldBlock` means there is nothing to read yet. The future clones the
   task's local waker and calls [wait_readable](../src/executor/net_executor.rs#L299-L311).
3. The stream [already has a unique key and a registered descriptor](../src/executor/net_executor.rs#L63-L81).
   [Registration::arm](../src/executor/net_executor.rs#L242-L253) modifies
   interest to one-shot readability and stores the waker under that key
   in the executor's waiter map. Only then does the read return `Pending`.
   The task retains the suspended future. The map holds the means to wake it.

## Who calls poll again?

4. [drive](../src/executor/net_executor.rs#L127-L167) retains pending tasks
   and finishes the pass, giving the client its turn. It checks for events
   with zero timeout if any task is ready. Otherwise it can block within
   the remaining budget. Data may already be waiting by then.
5. [wait](../src/executor/net_executor.rs#L180-L212) gets events from the
   OS through the poller, removes the waiter matching the server key and
   releases the map borrow before calling the local waker.
   [TaskWake](../src/executor/net_task.rs#L75-L89) sets the task's ready
   flag and notifies the poller on a transition to ready.
6. On the next pass [poll_if_ready](../src/executor/net_task.rs#L26-L48)
   clears that flag and polls the parent, which resumes at the same await.
   [Operation::check](../src/executor/net_executor.rs#L284-L297) retires the
   previous wait even if dispatch already removed it. The [read loop](../src/futures/read_line.rs#L42-L68)
   now copies through the newline, leaves later bytes buffered, decodes
   UTF-8 and returns `Ready(Ok(line))`. The completed future drops its
   [guard](../src/executor/net_executor.rs#L313-L325). The server can write.

**Readiness means try again.** A partial line stays in the future.
Another `WouldBlock` requires another one-shot arm. EOF completes the
remaining bytes, yielding an empty string if none remain. See the
[split UTF-8 and next-line test](../tests/executor.rs#L253-L287).

## Check the wake

Run `cargo test --locked --test executor accept_then_read_each_need_a_readiness_wake`.
In the [read phase](../tests/executor.rs#L380-L404), the test polls the
same pinned read, asserts `Pending` before sending any bytes, then checks
for at least two polls and the exact line. No self-wake or operation
timer helps it along. The run budget alone cannot schedule a retry.

Next, explore [TCP operations and cleanup](tcp-operations.md).
