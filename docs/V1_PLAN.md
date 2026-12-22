# Plan to 1.0 (work paused 2026-11-29)

Status of the work toward Xero 1.0, and how to pick it up again.
Releases: v0.8.0 is the latest. v0.9, v0.10 and v0.11 (and v0.12 if
needed) are developed without a release; the next release comes after
v0.11 or v0.12. Commits use the owner's identity only (no AI attribution).

## What 1.0 means

A compatibility promise: programs that compile with 1.0 keep compiling with
every 1.x, and nothing safe can corrupt memory or race. So before 1.0:
soundness holes closed, syntax and std names frozen, and the tooling people
expect.

## v0.9 — soundness and standard library (in progress)

Work is split across branches (all pushed to GitHub):

| Branch | Content | State |
|---|---|---|
| `xeroc-bootstrap` | `Send` and `Sync` (commit f893279): spawn/thread.start require them, `unsafe impl` to opt in, std types opted in, clear errors, tests and docs | Done and tested; independent soundness review (below) still to do |
| `v09-net` | `std.net`: SocketAddr, TcpListener, TcpStream, UdpSocket on Linux (syscalls), libc/macOS, Windows (winsock) | Last commit is WIP: builds, the address part of tests/run/net.xr runs; TCP/UDP, the libc and qemu runs, Windows linking of ws2_32 and the docs section are unverified |
| `v09-std` | `io.Error` as the one OS error type (fs.Error kept compatible), std naming pass (docs/STD_REVIEW.md), doc fixes | Two finished commits (all tests pass); the last commit is WIP in the doc pass (keyword table, checking every doc example compiles) |

To resume v0.9:
1. Finish `v09-std`: complete the doc-example check and keyword table, then
   review the WIP commit.
2. Finish `v09-net`: run tests/run/net.xr fully (native, `--libc`, qemu
   aarch64/riscv64), compile-check Windows and macOS objects, add the
   "Networking" section to docs/LANGUAGE.md. `std.net` should switch from
   `fs.Error` to `io.Error` once `v09-std` is merged.
3. Review: a soundness hunt on Send/Sync (try to get a raw-pointer value
   onto another thread through Box/Vec/Option/closures/dyn/generics/async
   futures/statics; check MutexGuard, thread handles, Executor/Waker are not
   accidentally Send; check ordinary scoped-thread code still compiles), and
   a review of the other two branches.
4. Merge `v09-std`, then `v09-net` into `xeroc-bootstrap` (likely
   conflicts: src/driver.rs STD_MODULES, docs/LANGUAGE.md, std/fs.xr), run
   the full suite (+ `--libc`, + qemu), push, run CI on all platforms.
5. Add CHANGELOG entries under an "Unreleased" heading (no version bump).

## v0.10 — tooling

- A language server (diagnostics, go to definition, completion, hover).
- Lock files for dependencies (`xero.lock`), so builds are reproducible.
- Async I/O for sockets and files in `std.task` (non-blocking, with an
  event loop: epoll/kqueue/IOCP or poll).

## v0.11 — the freeze, then 1.0.0-rc

- Settle the syntax and reserved words: implement or drop each one
  (`own` is still reserved); settle `copy struct` vs the `Copy` trait.
- Remaining edge cases: moving fields one at a time in `async fn`s;
  constants from impls in array lengths; lexical scopes in debug info.
- `dyn Trait + Send` (so boxed closures and trait objects can cross threads,
  e.g. a job queue of `Box<dyn FnOnce()>`).
- Judge a future's `Send` by the values it keeps across `.await` too (today
  only its arguments; sound only while no safe API moves a started future:
  must be done before any multi-threaded executor).
- Fix: the compiler hangs on a polymorphically recursive type such as
  `struct L<T> { v: T, next: Option<Box<L<(T, T)>>> }` (found in review).
- Fix: a discarded `async { }` statement is reported at the start of the
  function instead of at the block.
- Error-message pass over the most common mistakes (borrow errors first).
- A "learn Xero" guide (tutorial), in addition to the reference.
- A written compatibility policy; then 1.0.0-rc.

## v0.12 (if needed)

Fixes from the release candidate only; then 1.0.0.

## After 1.0 (additions, not breaking)

No C runtime on Windows; SIMD types; layout attributes and allocators; a
package registry and workspaces; thread pools and parallel iterators;
incremental compilation; a self-hosted compiler.

## Estimates (working time)

v0.9: about 1.5–2 h left. v0.10: 5–8 h. v0.11: 4–6 h. v0.12: 1–3 h.
