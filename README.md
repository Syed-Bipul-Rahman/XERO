<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/xero-logo-dark.png">
    <img src="docs/assets/xero-logo.png" alt="Xero" width="220">
  </picture>
</p>

<h3 align="center">A fast, safe and simple systems programming language</h3>

<p align="center">
  <a href="https://github.com/Syed-Bipul-Rahman/XERO/actions/workflows/ci.yml"><img src="https://github.com/Syed-Bipul-Rahman/XERO/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/Syed-Bipul-Rahman/XERO/releases/latest"><img src="https://img.shields.io/github/v/release/Syed-Bipul-Rahman/XERO?label=release" alt="Latest release"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue" alt="License: MIT OR Apache-2.0"></a>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="docs/guide/README.md">Learn Xero</a> ·
  <a href="docs/LANGUAGE.md">Language reference</a> ·
  <a href="#examples">Examples</a> ·
  <a href="docs/ROADMAP.md">Roadmap</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

---

Xero compiles to native machine code through LLVM. Memory safety and freedom
from data races are checked at compile time by ownership and borrowing, and
values are destroyed deterministically when they go out of scope. There is no
garbage collector, no runtime to start, no hidden allocation, and no dynamic
dispatch unless you ask for it.

```xero
fn main() {
    println("Hello, Xero!")
}
```

```console
$ xeroc run hello.xr
Hello, Xero!
```

## Why Xero

- **Native performance.** Generics are monomorphized and calls are static by
  default. Structs are laid out like C. CPU-bound code runs within about 10%
  of C ([`examples/sieve.xr`](examples/sieve.xr)).
- **Memory safety without a GC.** Ownership, moves and borrows (`&T`, `&mut T`)
  are checked by the compiler, without lifetime annotations. There is no null
  (`Option<T>`), matches must be exhaustive, and indexing is bounds-checked.
  `unsafe` is an explicit, visible escape hatch.
- **No data races.** Sharing between threads is checked through the `Send`
  and `Sync` traits. A race is a compile error, not a bug found in
  production.
- **Small and readable.** A small set of keywords, no semicolons, type
  inference for locals, `struct` + `trait` + `impl` instead of classes, and
  errors as values with `try`, `throw` and `catch`.
- **No runtime.** On Linux a program needs no C library: Xero brings a few
  KB of its own runtime, and executables are static. The same compiler
  targets macOS, Windows, WebAssembly and bare metal.
- **Complete tooling in one binary.** `xeroc` builds, runs, tests, formats,
  manages dependencies with a lock file, emits debug information, and serves
  editors as a language server.

## A taste

```xero
struct User {
    name: String
    age: u32
}

trait Greet {
    fn greet(&self)
}

impl Greet for User {
    fn greet(&self) {
        print("Hello, ")
        println(&self.name)
    }
}

enum Shape {
    Circle(f64)
    Rect(f64, f64)
}

fn area(s: &Shape) -> f64 {
    match s {
        Shape.Circle(r) => 3.14159 * *r * *r
        Shape.Rect(w, h) => *w * *h
    }
}

fn parse_digit(b: u8) -> Result<u8, &str> {
    if b < '0' || b > '9' {
        throw "not a digit"
    }
    Ok(b - '0')
}

fn main() {
    let user = User { name: String.from("Bipul"), age: 25 }
    user.greet()

    let other = move user          // ownership moves; `user` is no longer usable
    let shapes = [Shape.Circle(1.0), Shape.Rect(2.0, 3.0)]
    for s in &shapes {
        println(area(s))
    }

    let d = parse_digit('7') catch e {
        println(e)
        0
    }
    println(d)
}                                   // `other` is destroyed here, deterministically
```

### Data races are compile errors

```xero
fn main() {
    let mut count = 0
    let t = spawn {
        count += 1
    }
    count += 1
    t.join()
}
```

```console
$ xeroc check race.xr
error: cannot use `count` because it is mutably borrowed
  --> race.xr:6:5
  |
6 |     count += 1
  |     ^^^^^^^^^^
note: mutable borrow of `count` created here
  --> race.xr:3:13
  |
3 |     let t = spawn {
  |             ^
note: the mutable borrow is used later here, through `t`
  --> race.xr:7:5
  |
7 |     t.join()
  |     ^
```

### Zero-cost abstractions

```xero
export fn add(a: i32, b: i32) -> i32 {
    a + b
}
```

```console
$ xeroc build add.xr --lib --emit asm
add:
        lea     eax, [rdi + rsi]
        ret
```

### Async I/O without a runtime

`async fn`s compile to state machines. A single thread serves many
connections:

```xero
import std.io.{Error}
import std.net.{AsyncTcpListener}
import std.task.{Executor}

/// Echo one connection, then accept the next.
async fn serve(listener: &AsyncTcpListener) -> Result<(), Error> {
    loop {
        let (mut conn, from) = try listener.accept().await
        let mut buf = [0u8; 512]
        loop {
            let n = try conn.read(&mut buf).await     // 0: the client is done
            if n == 0 {
                break
            }
            try conn.write_all(&buf[..n]).await
        }
    }
}

fn main() {
    let listener = AsyncTcpListener.bind("127.0.0.1:8080").unwrap()
    let mut ex = Executor.new()
    for _ in 0..100 {
        ex.start(serve(&listener))       // up to 100 connections at once
    }
    ex.run()
}
```

## Install

```sh
# Linux and macOS
curl -fsSL https://download.xerolang.org/install.sh | sudo bash
```

```powershell
# Windows (PowerShell)
irm https://download.xerolang.org/install.ps1 | iex
```

`xeroc` has LLVM built in, so nothing else is needed on Linux. On macOS it
links with the Xcode Command Line Tools, and on Windows with the Visual
Studio C++ Build Tools; the installers check for them. Prebuilt archives for
every platform are on the [releases page](https://github.com/Syed-Bipul-Rahman/XERO/releases).
See [INSTALL.md](INSTALL.md) for manual installation and options.

### Build from source

Requires a Rust toolchain and clang (LLVM 15 or newer).

```console
$ git clone https://github.com/Syed-Bipul-Rahman/XERO.git && cd XERO
$ cargo build --release
$ ./target/release/xeroc run examples/hello.xr
Hello, Xero!
```

## Quick start

```console
$ xeroc new hello && cd hello
$ xeroc run
Hello, world!
$ xeroc test
test greeting::test_hello ... ok

1 passed, 0 failed
```

A project has a `xero.toml` manifest, sources in `src/` and tests in
`tests/`. Dependencies come from a path or a git repository, and their exact
commits are recorded in `xero.lock` for reproducible builds.

## Tooling

| Command | Purpose |
|---|---|
| `xeroc new <name> [--lib]` | create a project |
| `xeroc build`, `run`, `check`, `test` | build, run, type-check or test a project (or a single file) |
| `xeroc fmt [--check]` | format source code |
| `xeroc update [name]` | move git dependencies to their newest commit in `xero.lock` |
| `xeroc lsp` | language server: diagnostics, go to definition, hover, completion, formatting |
| `xeroc targets` | list supported targets |

Common options:

```
-o <path>          output path
--emit <kind>      exe | obj | asm | llvm | llvm-raw | xir
-O0 .. -O3         optimization level (default -O2)
-g                 debug information for gdb and lldb
--overflow-checks  panic on integer overflow (the default below -O2)
--target <name>    cross-compile, e.g. aarch64-linux, riscv64-linux, wasm32
--lib              no `main`: a library object (with `--emit obj`) or a wasm module
--libc, --no-libc  link the C library or not (Linux; automatic by default)
--locked           fail instead of changing xero.lock (for CI)
```

**Editors:** a VS Code extension with syntax highlighting and language
server support is in [`editors/vscode`](editors/vscode). Any editor with an
LSP client can run `xeroc lsp`.

## Platforms

| Target | Output |
|---|---|
| `x86_64-linux`, `aarch64-linux`, `riscv64-linux` | static executables with no C library, cross-compiled from any Linux host |
| `x86_64-macos`, `aarch64-macos` | executables when built on macOS; objects when cross-compiled |
| `x86_64-windows` | executables when built on Windows; objects when cross-compiled |
| `wasm32` | standalone WebAssembly modules; `export fn` becomes a wasm export |
| `x86_64-none`, `aarch64-none`, `riscv64-none`, `riscv32-none`, `thumbv7em-none` | bare-metal objects |

Every change is tested on Linux (x86-64, ARM64, and RISC-V under emulation),
macOS and Windows.

## Standard library

| Area | Modules and types |
|---|---|
| Core | `Option`, `Result`, `Box`, `Vec`, `String`, compile-time-checked format strings |
| Collections | `HashMap`, `HashSet`, `TreeMap`, `VecDeque` |
| Concurrency | `spawn`, `std.thread`, `Mutex`, `Channel`, atomics |
| Async | `std.task` (`block_on`, `join`, `Executor`), async sockets |
| System | `std.fs`, `std.env`, `std.process`, `std.time`, `std.net` (TCP and UDP) |
| Low level | raw pointers, C FFI, inline assembly, volatile memory access |

## Examples

| File | Shows |
|---|---|
| [`examples/hello.xr`](examples/hello.xr) | the smallest program |
| [`examples/tour.xr`](examples/tour.xr) | a tour of the language |
| [`examples/ownership.xr`](examples/ownership.xr) | moves, borrows and RAII |
| [`examples/concurrency.xr`](examples/concurrency.xr) | threads, `Mutex` and `Channel` without data races |
| [`examples/wc.xr`](examples/wc.xr) | files and command-line arguments: a small `wc` |
| [`examples/whats_new_0_10.xr`](examples/whats_new_0_10.xr) | async TCP: servers and clients as tasks on one thread |
| [`examples/whats_new_0_9.xr`](examples/whats_new_0_9.xr) | `Send` and `Sync`, TCP and UDP sockets, `io.Error` |
| [`examples/sieve.xr`](examples/sieve.xr) | CPU-bound code, within about 10% of C at `-O3` |
| [`examples/wasm_math.xr`](examples/wasm_math.xr) | a 444-byte WebAssembly module |
| [`examples/baremetal.xr`](examples/baremetal.xr) | no OS: memory-mapped I/O and inline assembly |

The programs in [`tests/run`](tests/run) exercise every feature, and
[`tests/fail`](tests/fail) holds programs the compiler must reject: use after
move, aliasing violations, dangling references, data races, non-exhaustive
matches and more.

## Documentation

- [Learn Xero](docs/guide/README.md): a tutorial, for programmers new to Xero
- [Language reference](docs/LANGUAGE.md): the complete language and standard library
- [Compiler architecture](docs/COMPILER.md): how `xeroc` works
- [Compatibility policy](docs/COMPATIBILITY.md): what stays stable in 1.x
- [Roadmap](docs/ROADMAP.md) and [plan to 1.0](docs/V1_PLAN.md)
- [Changelog](CHANGELOG.md)

## Status

Xero is under active development toward 1.0; the latest release is
[0.10.0](https://github.com/Syed-Bipul-Rahman/XERO/releases/latest), and the
[plan to 1.0](docs/V1_PLAN.md) lists what remains. Until 1.0, minor releases
may change the language and the standard library; every change is recorded in
the [changelog](CHANGELOG.md).

## Contributing

Bug reports, ideas and pull requests are welcome on
[GitHub](https://github.com/Syed-Bipul-Rahman/XERO/issues). Before sending a
change, run the test suite and the formatter:

```console
$ cargo test --release
$ ./target/release/xeroc fmt --check std/*.xr
```

## License

Xero is licensed under either of

- the [MIT License](LICENSE-MIT), or
- the [Apache License, Version 2.0](LICENSE-APACHE)

at your option. Unless you state otherwise, any contribution you submit for
inclusion in Xero is licensed the same way, without any additional terms.
