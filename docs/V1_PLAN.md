# Plan to 1.0

Status of the work toward Xero 1.0, and how to pick it up again.
Releases: v0.10.0 is the latest (it includes the v0.9 work). v0.11 is done
on `xeroc-bootstrap` and not released; its changes are under "Unreleased"
in the changelog. Commits use the owner's identity only (no AI attribution).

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

## v0.11 — the freeze (done, not released)

Merged on `xeroc-bootstrap`; changelog entries under "Unreleased":

- [x] The syntax freeze: every recommendation of
  [proposals/SYNTAX_FREEZE.md](proposals/SYNTAX_FREEZE.md) accepted and
  implemented (`own` released; `borrow`, `private`, `~` and positional
  construction removed; `dyn`, `extern`, `yield`, `macro`, `union`,
  `#[...]`, `@`, `?` reserved; `copy struct` kept, `Copy` for bounds only;
  UTF-8 strings; strict format strings; `println(x)` borrows; extension
  methods scoped to imports; test names `module.test_x`).
- [x] Moving fields one at a time in `async fn`s; impl constants in array
  lengths; lexical scopes (and enums) in debug info.
- [x] `dyn Trait + Send`/`+ Sync`, and closures as trait objects (a job
  queue of `Box<dyn FnOnce() + Send>` works).
- [x] A future's `Send` judged by everything it keeps across `.await`.
- [x] Polymorphically recursive types are an error instead of a hang.
- [x] Early exits in the middle of a literal or a call's arguments drop
  what was already built.
- [x] Generic functions as values (`let f = id<i32>`), and `d.s = f(d.s)`.
- [x] `try`, `throw` and `return` in `async -> T { }` blocks.
- [x] A discarded future is reported where it is discarded.
- [x] Error-message pass: notes, `help:` lines, similar names.
- [x] Also: exact float printing, `Display` for `Result`, `contains`,
  `rev()`, project-aware single files and relative paths, inference fixes.
- [x] The "Learn Xero" guide ([docs/guide](guide/README.md)), with every
  example checked by `tests/guide.rs`.
- [x] The compatibility policy ([COMPATIBILITY.md](COMPATIBILITY.md)), and
  `rust-version` in `Cargo.toml`.

## What remains for 1.0.0-rc

- Release v0.11 first (it breaks programs): a migration note in the
  changelog with each breaking change and its fix, as COMPATIBILITY.md asks
  for a "Compatibility" heading.
- Read the language reference once more against the frozen language, end to
  end (the guide is checked by tests; the reference's examples are not).
- CI for the target tiers in COMPATIBILITY.md: compile `wasm_math.xr` for
  `wasm32` and `baremetal.xr` for each `-none` target; decide whether
  `x86_64-macos` gets a runner (tier 1) or stays tier 3.
- A way to mark std items deprecated (`#[deprecated]`, now that `#[...]` is
  reserved), so that 1.x can follow the deprecation process; this can also
  come in 1.1.
- Then bump to 1.0.0-rc.1 following docs/RELEASING.md.

## v0.12 (if needed)

Fixes from the release candidate only; then 1.0.0.

## After 1.0 (additions, not breaking)

No C runtime on Windows; SIMD types; layout attributes and allocators; a
package registry and workspaces; thread pools and parallel iterators;
incremental compilation; a self-hosted compiler.

## Estimates (working time)

v0.9: about 1.5–2 h left. v0.10: 5–8 h. v0.11: 4–6 h. v0.12: 1–3 h.
