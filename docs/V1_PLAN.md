# Plan to 1.0

Status of the work toward Xero 1.0, and how to pick it up again.
Releases: v0.8.0 is the latest. v0.9, v0.10 and v0.11 (and v0.12 if
needed) are developed without a release; the next release comes after
v0.11 or v0.12. Commits use the owner's identity only (no AI attribution).

## What 1.0 means

A compatibility promise: programs that compile with 1.0 keep compiling with
every 1.x, and nothing safe can corrupt memory or race. So before 1.0:
soundness holes closed, syntax and std names frozen, and the tooling people
expect.

## v0.9 — soundness and standard library (done, not released)

Merged on `xeroc-bootstrap`: `Send`/`Sync` (reviewed twice by the PM agent,
its findings fixed), `std.net` (TCP/UDP), `io.Error` and the std naming
pass (docs/STD_REVIEW.md), and the documentation fixes. Tested natively,
with `--libc`, and under qemu for aarch64 and riscv64; Windows and macOS
are compile-checked here and run in CI. Changelog entries are under
"Unreleased".

## v0.10 — tooling (done, not released)

Merged on `xeroc-bootstrap`, each part reviewed by the PM agent and its
findings fixed: `xeroc lsp` and a VS Code extension; `xero.lock`,
`xeroc update` and `--locked` (with hardening against hostile manifests);
async TCP and UDP with a reactor thread; large values kept in memory by the
code generator (fixing very slow builds of async code with buffers and an
LLVM crash on large arrays). Changelog entries are under "Unreleased".
Async file I/O was left out: regular files are always ready, so `std.fs`
calls block (use `spawn` for slow file work).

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
- Fix: an early exit (`try`, `return`, `break`) in the middle of a struct,
  array or tuple literal does not drop the fields already built (a leak).
- Fix: the hint for a generic function used as a value suggests `gen<i32>`,
  which does not parse there; and `d.s = f(d.s)` is rejected for a struct
  with a `String` field.
- `try` inside an `async { }` block (it has no declared return type).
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
