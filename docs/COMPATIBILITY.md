# Compatibility and stability policy for Xero 1.x

This document says what Xero promises to keep working from 1.0 on, what it
does not promise, and how changes are made. It applies from 1.0.0. Until
then, minor releases (0.x) may change anything, and the changelog records
every change.

## The promise

**A program that compiles with Xero 1.0 compiles, and behaves the same, with
every later 1.x release**, within the limits listed below. The same holds for
a project: its `xero.toml` and `xero.lock` keep working, and the commands
that build, run and test it keep their meaning.

"Behaves the same" means the behavior the [language
reference](LANGUAGE.md) describes. A program whose behavior depends on
something the reference leaves unspecified (see "Not covered") may change.

## What is covered

1. **The language**: the syntax and the meaning of programs, as described
   in [LANGUAGE.md](LANGUAGE.md). This includes the keywords, which words are
   reserved, the type rules, ownership and borrowing, `Send` and `Sync`,
   integer overflow behavior (a panic with overflow checks, two's-complement
   wrapping without), when values are destroyed and in which order, and the
   layouts that the reference specifies (C layout of structs, tuples and
   arrays; `Option<&T>`, `Option<Box<T>>` and `Option<fn(...)>` the size of
   a pointer).
2. **The standard library's public API**: the modules, types, functions,
   methods, traits, trait implementations and constants that the reference
   documents (section 10 and the sections it links to), with their
   signatures and documented behavior. That includes the contents of the
   prelude.
3. **The command line**: the `xeroc` commands (`build`, `run`, `check`,
   `test`, `new`, `fmt`, `update`, `lsp`, `targets`) and their documented
   options, their defaults (such as `-O2` and when overflow checks are on),
   and the exit status: 0 for success, non-zero for failure. Target names
   (`x86_64-linux`, `wasm32`, ...) are covered for as long as the target is
   supported (see "Targets").
4. **Project files**: the format of `xero.toml` (`[package]` and
   `[dependencies]`, path and git dependencies), the format of `xero.lock`
   (`version = 1`), the project layout (`src/main.xr`, `src/lib.xr`,
   `tests/`, `build/`), how imports of dependencies resolve, and how the
   lock file is used and updated (`--locked`, `xeroc update`). A newer
   `xeroc` reads every lock file an older 1.x wrote. If the lock format ever
   needs a new `version`, `xeroc` keeps reading version 1, and rewrites a
   lock in the new format only when it would rewrite it anyway.
5. **The language server**: `xeroc lsp` speaks the Language Server Protocol
   on standard input and output. The set of features it offers may grow.

## What is not covered

These can change in any release, including patch releases:

* **The compiler's internals**: the Rust crate `xeroc` used as a library,
  its modules and types, and anything an editor or tool could learn by
  reading the compiler's source.
* **XIR** (`--emit xir`), the compiler's intermediate representation, and
  everything else `--emit` writes except executables and object files:
  LLVM IR (`--emit llvm`, `llvm-raw`) and assembly (`--emit asm`). What the
  generated code looks like is not part of the promise; what it does is.
* **The text of messages**: errors, warnings, notes, hints, their wording,
  their order, how many are reported, and the source positions they point
  at. Tools must not parse them. (The test suite checks them, so changes are
  deliberate, but they are not a compatibility surface.) The same goes for
  other human-readable output: `xeroc test`'s report, `xeroc fmt --check`'s
  list, progress messages, and panic messages.
* **Performance**: compile time, run time, memory use and executable size.
  These are expected to improve, and a release that makes them noticeably
  worse is treated as a bug, but not as a compatibility break.
* **Unspecified layout and behavior**: the layout of enums (other than the
  pointer-sized `Option`s above), of closures, futures and trait objects;
  the order of iteration of `HashMap` and `HashSet`; the exact digits that
  `{}` prints for a floating-point number; the size and alignment of types
  the reference does not specify. `unsafe` code that depends on any of these
  may break.
* **Programs with undefined behavior**: `unsafe` code that breaks the
  rules that `unsafe` asks you to follow (section 9 of the reference) has no
  defined behavior to keep.
* **Debug information**: what gdb, lldb or the Visual Studio debugger show
  may change (it is expected to improve).
* **The formatter's style**: `xeroc fmt` may format code differently in a
  minor release, which can make `xeroc fmt --check` fail on code that passed
  before. Such changes are listed in the changelog, are never made in a
  patch release, and never change what a program means. (The formatter
  checks that it keeps every token.)
* **Undocumented items**: names that are visible but not documented in the
  reference, such as the helpers the prelude exposes for compiler-generated
  code (`fmt__piece`, `write_f64`, `hash_of`, ...). Do not use them.
* **Environment variables** that tune the compiler for its own tests and CI
  (`XERO_CLANG`, `XERO_LLVM_CONFIG`, ...), unless INSTALL.md documents them
  for users.

## Version numbers

Xero follows [semantic versioning](https://semver.org): `MAJOR.MINOR.PATCH`.

* **Patch releases** (1.2.0 → 1.2.1) fix bugs. They add no features, and
  change no documented behavior, except to fix a bug that could corrupt
  memory or produce wrong code.
* **Minor releases** (1.2 → 1.3) add things: language features (syntax that
  used to be an error), standard library items, `xeroc` commands and
  options, targets, editor features. They may deprecate things, and they may
  make the exceptions below.
* **Major releases** (2.0) may remove or change anything. None is planned;
  the aim is that there is never a reason for one.

The release process (docs/RELEASING.md) keeps the version in `Cargo.toml`,
the changelog and the git tag in step.

### What a minor release may still break

Some changes are needed even though, in rare cases, they make a program
stop compiling. A minor release may make them; each is listed in the
changelog under a "Compatibility" heading, with what to do.

1. **Soundness fixes.** If the compiler accepts a program that can corrupt
   memory or race without `unsafe`, that is a bug, and the fix rejects the
   program. Where it is possible, the fix first ships as a **warning** for
   at least one minor release, with the error coming in a later one. When a
   hole is severe enough that waiting would hurt (for example if it is easy
   to hit by accident, or exploitable), the error ships at once.
2. **Bug fixes** where the compiler disagrees with the reference. The
   reference wins, unless the documented behavior is itself the bug; then
   the reference is corrected and the change is announced.
3. **New names in the standard library.** A name you define yourself always
   takes precedence over a prelude name, so new prelude items do not break
   code. A new method on a standard type can, however, be chosen instead of
   a method of the same name that your own *trait* provides for that type,
   because methods of the type win over trait methods. Before a release,
   new methods should be checked for such clashes against the test programs,
   the examples and known users' code, and should avoid names likely to
   collide.
4. **Type inference.** A new trait implementation or overload can make an
   expression ambiguous that was not before, so that it needs a type
   annotation. This is avoided where possible, and never done in a patch
   release.
5. **Lints.** New warnings may be added in any minor release. Warnings never
   stop a build, so they do not break anything; a future option to treat
   warnings as errors would be opt-in, and its users accept that new
   warnings can fail their build.

## Deprecation

Nothing covered by this policy is removed in 1.x. Something that should no
longer be used is **deprecated**:

1. The reference and the changelog mark it deprecated and say what to use
   instead. The replacement is available in the same release, or earlier.
2. From that release on, the compiler warns where it is used (once the
   compiler has warnings), naming the replacement.
3. It keeps working for the rest of 1.x. It may be removed in 2.0.

Deprecated command-line options keep being accepted, with a warning on
standard error. For `xero.toml`, a key that is replaced keeps being read.

## Editions

**Recommendation: no edition mechanism for 1.x.**

An edition (as in Rust) lets each package opt in to incompatible language
changes while older packages keep compiling. It is powerful, but it costs a
lot: the compiler must support every edition at once, the documentation
must explain all of them, and every rule gets an "in edition N" footnote.
Xero is small, and the freeze before 1.0
([proposals/SYNTAX_FREEZE.md](proposals/SYNTAX_FREEZE.md)) exists to settle
the syntax and the reserved words first, so that 1.x only needs additions.

If a breaking language change turns out to be necessary, it waits for 2.0.
Should 2.0 need to compile 1.x code alongside 2.0 code, an `edition` key in
`[package]` can be added then, defaulting to the 1.x language. Today
`xero.toml` rejects unknown keys in `[package]`, so the key can be added
later without changing what existing manifests mean.

## LLVM, clang and Rust

`xeroc` generates code with LLVM. How it gets LLVM decides what users need:

* **Release builds** (the installers and the archives on the releases page)
  have LLVM and lld built in, so a Linux user needs nothing else. The
  built-in LLVM is the release's choice and can move to a newer LLVM in any
  minor release; it does not affect the promise above.
* **macOS** links with the Xcode Command Line Tools, and **Windows** with
  the Visual Studio C++ Build Tools. A release supports the versions of
  those that are current when it is made, and states the oldest it was
  tested with in INSTALL.md.
* **Building `xeroc` without built-in LLVM** uses an installed clang. The
  minimum is LLVM 15 today (`MIN_LLVM` in `src/driver.rs`). CI uses LLVM 18,
  and also runs on Ubuntu 22.04, whose default `clang` is 14, to check that
  `xeroc` picks a newer versioned clang there.

Policy for the minimum LLVM and Rust versions:

* The minimum is raised only in a **minor** release, never in a patch
  release, and the changelog says so.
* It stays at or below the LLVM that the oldest supported LTS release of
  Ubuntu installs with its own packages (`apt install clang-N`) for as long
  as that release is in standard support. (Ubuntu 22.04 offers clang 15, so
  15 is the minimum while 22.04 is supported.)
* The Rust toolchain needed to build `xeroc` from source is stated as
  `rust-version` in `Cargo.toml` (it is not stated today; the code needs at
  least Rust 1.82). It may be raised in a minor release, to a stable Rust
  that is at least six months old.

## Targets

Targets are in three tiers. Tier 1 and tier 2 targets are covered by the
compatibility promise; a tier can change only in a minor release, announced
in the changelog, and a target is moved down a tier for at least one minor
release before it is removed.

**Tier 1: built and run in CI on every change.** The whole test suite
(`cargo test --release`, which compiles and runs every program in
`tests/run` and, on Linux, every program in the guide) passes on real hardware of that kind. A failure
blocks the change.

| Target | Where it is tested |
|---|---|
| `x86_64-linux` | Ubuntu 22.04 and 24.04 runners; also with `--libc`, with overflow checks, with built-in LLVM and no clang, and as the static Alpine (musl) release build |
| `aarch64-linux` | Ubuntu 24.04 ARM runners, and the static Alpine release build |
| `aarch64-macos` | macOS 15 runners (Apple Silicon), with clang and with built-in LLVM |
| `x86_64-windows` | Windows Server 2022 runners, with clang and with built-in LLVM |

**Tier 2: built in CI, and run under emulation.** Every program in
`tests/run` is cross-compiled and run under qemu on each change. A failure
blocks the change, but bugs that only show on real hardware may go
unnoticed.

| Target | Where it is tested |
|---|---|
| `riscv64-linux` | cross-compiled on x86-64 Linux, run with `qemu-riscv64` (also with built-in LLVM) |
| `aarch64-linux` | also cross-compiled this way, in addition to tier 1 |

**Tier 3: compile only.** The compiler can produce code for these targets,
and the standard library supports them as far as they have an OS, but
nothing in CI runs the result. They are not covered by the compatibility
promise: they may break, and may change, in a minor release.

| Target | Notes |
|---|---|
| `x86_64-macos` | release archives are built, but CI has no Intel Mac runner |
| `wasm32` | WebAssembly modules (`--lib`), no OS |
| `x86_64-none`, `aarch64-none`, `riscv64-none`, `riscv32-none`, `thumbv7em-none` | bare-metal objects, no OS |

Two recommendations to make these tiers true in CI:

* CI does not currently build anything for the tier 3 targets. Building
  `examples/wasm_math.xr` for `wasm32` and `examples/baremetal.xr` for each
  `-none` target (with `--lib --emit obj`) in the Linux job would at least
  catch a target that no longer compiles.
* Adding an Intel macOS runner would move `x86_64-macos` to tier 1, which
  its place on the releases page suggests.

## Reporting a break

If a 1.x release breaks a program that this policy says should keep
working, that is a bug: report it with the program, and it will be fixed in
a patch release, or the policy will say why not.
