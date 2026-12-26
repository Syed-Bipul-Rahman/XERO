# 11. Concurrency

A *data race* happens when two threads access the same memory at the same
time, and at least one of them writes. The result depends on timing: the
program works in testing and fails, rarely and unreproducibly, in
production. In Xero, a data race is a compile error. This chapter shows how,
and what to use instead.

## Starting a thread

`spawn { ... }` runs a block on a new operating-system thread, and returns a
handle. `join()` waits for the thread to finish and gives the block's value:

```xero
// spawn.xr
fn sum(values: &[i64]) -> i64 {
    let mut total = 0
    for v in values {
        total += *v
    }
    total
}

fn main() {
    let numbers: [i64; 8] = [1, 2, 3, 4, 5, 6, 7, 8]
    let left = spawn { sum(&numbers[..4]) }
    let right = spawn { sum(&numbers[4..]) }
    println(left.join() + right.join())
}
```

```text
36
```

The two threads *borrow* `numbers`, a local variable of `main`. In most
languages that would be dangerous: what if `main` returned while a thread
was still reading? Xero rules it out. A thread that has not been joined is
joined automatically when its handle is destroyed, at the end of its scope
at the latest, so a thread never outlives the variables it borrows. The
borrow checker then treats the thread like any other borrow, for as long as
the handle exists.

## Why data races cannot happen

Both threads above only *read* `numbers`, through shared borrows, which is
always safe. Here is a program that *changes* a variable from two threads:

```xero
// race.xr
fn main() {
    let mut count = 0
    let t = spawn {
        count += 1
    }
    count += 1
    t.join()
    println(count)
}
```

```console
$ xeroc check race.xr
error: cannot use `count` because it is mutably borrowed
  --> race.xr:7:5
  |
7 |     count += 1
  |     ^^^^^^^^^^
note: mutable borrow of `count` created here
  --> race.xr:4:13
  |
4 |     let t = spawn {
  |             ^
note: the mutable borrow is used later here, through `t`
  --> race.xr:8:5
  |
8 |     t.join()
  |     ^

error: could not compile due to 1 previous error
```

The thread borrows `count` exclusively, for as long as it may run, so `main`
cannot touch it until the thread is joined. These are exactly the rules of
chapter 5: one exclusive borrow, or any number of shared ones. Nothing new
was needed for threads, and nothing is checked at run time.

Moving the `count += 1` of `main` after `t.join()` makes the program
correct. It also makes it sequential, of course. To really share changing
data between threads, use one of the types below.

## `spawn move`

`spawn move { ... }` moves the variables the block uses into the thread,
instead of borrowing them. The thread then owns them:

```xero
// spawn_move.xr
fn main() {
    let text = String.from("owned by the thread")
    let t = spawn move {
        text.len()
    }
    println(t.join())
}
```

```text
19
```

Use it when the thread should keep the data, or when the handle must be
returned or stored beyond the variables' scope.

## Sharing changing data: `Mutex`

A `Mutex<T>` (from `std.sync`) holds a value that only one thread at a time
may use. `lock()` waits for the mutex and returns a *guard*; the value is
reached through the guard, and the mutex is unlocked when the guard is
destroyed. `with` is a shortcut that locks, runs a closure on the value, and
unlocks:

```xero
// mutex.xr
import std.sync.{Mutex}

fn main() {
    let counter = Mutex.new(0)
    {
        let a = spawn {
            for i in 0..1000 {
                counter.with(|c| *c += 1)
            }
        }
        let b = spawn {
            for i in 0..1000 {
                let mut guard = counter.lock()
                *guard.get_mut() += 1
            }                                // unlocked here
        }
    }                                        // both threads are joined here
    println(counter.into_inner())
}
```

```text
2000
```

Both threads use `counter` through shared borrows, which is allowed; the
mutex makes sure that the changes do not overlap. You cannot forget to lock:
the value inside is only reachable through `lock` or `with`. And you cannot
forget to unlock, since the guard does it when it is destroyed.

For a single number, `Atomic<T>` and `AtomicBool` in `std.sync` are
cheaper than a mutex: `fetch_add`, `load`, `store` and
`compare_exchange` work without locking.

## Sending data: `Channel`

A `Channel<T>` is a queue between threads: some threads `send` values, and
others `recv` them, in order. `recv` waits for the next value, and returns
`None` once the channel is closed and empty:

```xero
// channel.xr
import std.sync.{Channel}

fn main() {
    let jobs: Channel<String> = Channel.new()
    let results: Channel<usize> = Channel.new()
    {
        let worker = spawn {
            while jobs.recv() is Some(job) {
                results.send(job.len())
            }
            results.close()
        }
        for name in ["parse", "check", "generate"] {
            jobs.send(String.from(name))
        }
        jobs.close()
        let mut total = 0
        while results.recv() is Some(n) {
            total += n
        }
        println(total)
    }
}
```

```text
18
```

A value sent on a channel is moved: the receiving thread owns it, and the
sender can no longer use it.

## `Send` and `Sync`

Not every value can safely cross to another thread. The compiler decides
this with two traits, which it works out by itself from what a type is made
of:

* A type is `Send` when its values can be **moved** to another thread.
* A type is `Sync` when threads can **share** its values through `&`
  references at the same time.

Numbers, strings, `Vec`, `HashMap`, and your structs and enums made of such
types are both. `Mutex<T>` and `Channel<T>` are both, as long as `T` is
`Send`: they hand the value to one thread at a time. The exceptions are
things the compiler cannot see through, such as raw pointers and trait
objects (`dyn Trait`), and things that must stay on their thread, such as a
`MutexGuard`, which must be unlocked by the thread that locked it:

```xero
// guard.xr
import std.sync.{Mutex}

fn main() {
    let m = Mutex.new(0)
    let guard = m.lock()
    let t = spawn move {
        guard.get()
    }
}
```

```console
$ xeroc check guard.xr
error: this closure cannot run on another thread: it takes `guard` (type `MutexGuard<i32>`), and a `MutexGuard` must be dropped, which unlocks its mutex, by the thread that locked it
  --> guard.xr:7:13
  |
7 |     let t = spawn move {
  |             ^

error: could not compile due to 1 previous error
```

`spawn` requires everything the thread takes, and the value it returns, to
be `Send`; a generic function that starts threads can require it too, with
a `T: Send` bound. The error says which variable is the problem, and why.

A trait object is not `Send` unless its type says so: `dyn Trait + Send`
promises that whatever value is behind it can move to another thread, and
the compiler checks that promise where the box is made. That is how a
queue of jobs can feed a worker thread:

```xero
// jobs.xr
import std.sync.{Channel}

fn main() {
    let jobs: Channel<Box<dyn FnOnce() -> i32 + Send>> = Channel.new()
    let results: Channel<i32> = Channel.new()
    {
        let worker = spawn {
            while jobs.recv() is Some(job) {
                results.send(job())
            }
            results.close()
        }
        let base = 40
        jobs.send(Box.new(move || base + 2))
        jobs.send(Box.new(|| 6 * 7))
        jobs.close()
        while results.recv() is Some(r) {
            println(r)
        }
    }
}
```

```text
42
42
```

## Summary

* `spawn { }` starts a thread that may borrow local data; it is joined at
  the latest when its handle goes out of scope.
* Ownership and borrowing apply across threads, so data races are compile
  errors.
* `Mutex`, `Channel` and the atomics share changing data safely.
* A panic in any thread ends the whole program.

Next: [Async and networking](12-async-networking.md).
