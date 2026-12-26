# 12. Async and networking

Threads are the simplest way to do several things at once, but each one
costs a stack and a little time to start and switch. A server that waits
for thousands of mostly idle connections would need thousands of threads.
*Async* functions solve that: many tasks share one thread, and each gives
the thread up while it waits.

## Async functions

An `async fn` can pause at an `.await` and continue later:

```xero
// async.xr
import std.task

async fn double(x: i32) -> i32 {
    task.yield_now().await           // let other tasks run first
    x * 2
}

async fn sum_of_doubles() -> i32 {
    let a = double(1).await
    let b = double(2).await
    a + b
}

fn main() {
    let future = sum_of_doubles()     // nothing runs yet
    println(task.block_on(future))    // runs it to completion
}
```

```text
6
```

Calling an async function does not run it. It returns a **future**, a value
that holds the function's local variables and the point where it stopped.
Something has to *poll* the future to make it run: `task.block_on` runs one
future on the current thread until it is done. Inside an async function,
`f.await` runs the future `f` and waits for its result; while `f` waits,
the whole chain of `.await`s pauses, and the thread can do something else.

The compiler turns each async function into a state machine. A future is an
ordinary value, as big as the variables it keeps across `.await`s: there is
no hidden allocation and no runtime that must be running. `.await` is only
allowed in an `async fn` or an `async` block.

An `async { ... }` block is a future made on the spot, like a closure.
Giving it a result type, as in `async -> Result<i32, &str> { ... }`, lets
`try`, `throw` and `return` work inside it, as in an `async fn`:

```xero
// async_block.xr
import std.task

async fn double(x: i32) -> i32 {
    task.yield_now().await
    x * 2
}

fn main() {
    let limit = 100
    let checked = async -> Result<i32, &str> {
        let a = double(21).await
        if a > limit {
            throw "too big"
        }
        Ok(a)
    }
    println(task.block_on(checked))
}
```

```text
Ok(42)
```

## Running many tasks

`task.Executor` runs many futures, called *tasks*, on one thread, switching
between them whenever one waits:

```xero
// executor.xr
import std.task
import std.task.{Executor}

async fn count(name: &str, n: i32) {
    for i in 1..=n {
        println("{} {}", name, i)
        task.yield_now().await
    }
}

fn main() {
    let mut ex = Executor.new()
    ex.start(count("a", 3))
    ex.start(count("b", 2))
    ex.run()                          // until every task is done
}
```

```text
a 1
b 1
a 2
b 2
a 3
```

`task.join(f, g)` waits for two futures at once and returns both results.
`time.sleep_async(duration)` (in `std.time`) waits without blocking the
thread, which `time.sleep` would do.

## Networking

`std.net` has TCP and UDP over IPv4. First, the blocking kind, with a
thread for the server:

```xero
// tcp.xr
import std.net.{TcpListener, TcpStream}

fn main() {
    let listener = TcpListener.bind("127.0.0.1:0").unwrap()   // port 0: any free port
    let addr = listener.local_addr().unwrap()
    let server = spawn {
        let (mut conn, from) = listener.accept().unwrap()
        let text = conn.read_to_string().unwrap()
        conn.write_str(text.to_upper().as_str()).unwrap()
    }
    let mut stream = TcpStream.connect(addr).unwrap()
    stream.write_str("hello").unwrap()
    stream.shutdown_write().unwrap()            // tells the server we are done
    println(stream.read_to_string().unwrap())
}
```

```text
HELLO
```

Every call that talks to the network can fail, and returns a `Result` with
an `io.Error` ("connection refused", ...). This example uses `unwrap` to
stay short; a real program would use `try` and `catch`. Sockets are closed
when they are destroyed.

The async sockets, `AsyncTcpListener`, `AsyncTcpStream` and
`AsyncUdpSocket`, have the same methods, except that every operation that
may wait returns a future. Here a server and a client run as tasks on one
thread:

```xero
// async_tcp.xr
import std.io.{Error}
import std.net.{AsyncTcpListener, AsyncTcpStream, SocketAddr}
import std.task.{Executor}

/// Serves one connection: sends back what it receives, in upper case.
async fn serve(listener: &AsyncTcpListener) -> Result<(), Error> {
    let (mut conn, from) = try listener.accept().await
    let text = try conn.read_to_string().await
    try conn.write_str(text.to_upper().as_str()).await
    Ok(())
}

async fn ask(addr: SocketAddr, message: &str) -> Result<String, Error> {
    let mut s = try AsyncTcpStream.connect(addr).await
    try s.write_str(message).await
    try s.shutdown_write()
    s.read_to_string().await
}

async fn client(addr: SocketAddr) {
    for message in ["hello", "async world"] {
        match ask(addr, message).await {
            Ok(reply) => println(reply)
            Err(e) => println("error: {}", e)
        }
    }
}

fn main() {
    let listener = AsyncTcpListener.bind("127.0.0.1:0").unwrap()
    let addr = listener.local_addr().unwrap()
    let mut ex = Executor.new()
    ex.start(serve(&listener))
    ex.start(serve(&listener))
    ex.start(client(addr))
    ex.run()
}
```

```text
HELLO
ASYNC WORLD
```

Two `serve` tasks wait in `accept` on the same listener; each connection
goes to one of them. A long-running server starts a fixed number of such
tasks, each looping over `accept`, as the example in the
[README](../../README.md#async-io-without-a-runtime) does. Behind the
scenes, a *reactor* thread waits on all the sockets at once and wakes the
task whose socket is ready; nothing busy-waits.

Two things to know:

* Files are not async: reading a file blocks the thread. Run slow file work
  on a thread of its own, with `spawn`.
* `Executor.start` ignores the value a task returns. A task that returns a
  `Result`, like `serve`, should handle its own errors if they matter.

Section 12 of the [reference](../LANGUAGE.md#12-async-functions) has the
details, including how to write a future by hand.

Next: [Unsafe code and C](13-unsafe-ffi.md).
