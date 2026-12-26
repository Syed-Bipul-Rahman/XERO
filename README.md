<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/xero-logo-dark.png">
    <img src="docs/assets/xero-logo.png" alt="Xero" width="220">
  </picture>
</p>

# Xero

**Xero** is a minimal, native, zero-runtime-cost systems programming language.

```
                  XERO
                   │
       ┌───────────┼───────────┐
       ▼           ▼           ▼
    ZERO GC    ZERO-COST    ZERO DATA
    REQUIRED   ABSTRACTION     RACES
                   │
                   ▼
           NATIVE MACHINE CODE
                   │
                   ▼
          MAXIMUM HARDWARE USE
```

Xero compiles to native machine code through LLVM. Memory safety comes from
compile-time ownership and borrow checking, and values are destroyed
deterministically (RAII). There is no garbage collector, no runtime, no hidden
allocation and no dynamic dispatch unless you write it. You pay only for
what you use.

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

It needs no GC, no runtime objects, no vtables, no heap and no metadata. That
is the code a careful systems programmer would write by hand.

On Linux a whole program needs no C library either: Xero brings its own small
runtime, and executables are static.

```console
$ xeroc build examples/hello.xr && ls -l hello
-rwxr-xr-x 1 you you 9360 hello
$ file hello
hello: ELF 64-bit LSB executable, x86-64, version 1 (SYSV), statically linked, ...
$ xeroc build examples/hello.xr --target aarch64-linux    # no cross toolchain needed
```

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

## Design

| Pillar | How Xero delivers it |
|---|---|
| **Performance** | Native code via LLVM · no GC · monomorphized generics · static dispatch · structs laid out like C · predictable destruction · no hidden allocations |
| **Safety** | Data races are compile errors · ownership and moves · borrowing (`&T` / `&mut T`) with aliasing-XOR-mutation · no dangling references · no null (`Option<T>`) · exhaustive `match` · bounds-checked indexing · `unsafe` as an explicit escape hatch · `static mut` access requires `unsafe` |
| **Simplicity** | Small keyword set · no semicolons needed · type inference for locals · `struct` + `trait` + `impl` instead of classes and inheritance · errors as values (`Result`, `try`, `throw`, `catch`) |

Xero takes ideas from four languages:

* **Rust**: ownership, borrowing, traits, pattern matching, `Result`/`Option`, zero-cost abstractions, `unsafe`
* **Kotlin**: concise syntax, type inference, null safety, extension methods (`impl i32 { ... }`)
* **Go**: simplicity, fast compilation, `.`-qualified module access
* **Java**: modules and visibility, mature generics with bounds

On top of those, Xero adds compile-time race prevention and deterministic
destruction, and targets bare metal (x86-64, ARM64, RISC-V and WebAssembly).

## Getting started

Install with one command:

```sh
# Linux / macOS
curl -fsSL https://download.xerolang.org/install.sh | sudo bash
```

```powershell
# Windows (PowerShell)
irm https://download.xerolang.org/install.ps1 | iex
```

`xeroc` has LLVM built in, so nothing else is needed on Linux. On macOS it
links with the Xcode Command Line Tools, and on Windows with the Visual Studio
C++ Build Tools; the installers check for them. See [INSTALL.md](INSTALL.md) for options and manual installation.
To build from source:

```console
$ cargo build --release
$ ./target/release/xeroc run examples/hello.xr
Hello, Xero!
```

Start a project:

```console
$ xeroc new hello && cd hello
$ xeroc run
Hello, world!
$ xeroc test
test greeting::test_hello ... ok

1 passed, 0 failed
```

```
xeroc new <name> [--lib]            create a project (xero.toml, src/, tests/)
xeroc build | run | check | test    in a project: no file name needed
xeroc update [name]                 move git dependencies to their newest commit in xero.lock
xeroc fmt [files...] [--check]      format source (in a project: src/ and tests/)
xeroc build <file.xr> [options]     compile one file to a native executable
xeroc run <file.xr> [-- args...]    compile and run
xeroc check <file.xr>               type- and borrow-check only
xeroc targets                       list supported targets
xeroc lsp                           language server for editors (see editors/vscode)

  -o <path>          output path
  --emit <kind>      exe | obj | asm | llvm | llvm-raw | xir
  -O0..-O3           optimization level (default -O2)
  -g                 debug information for gdb and lldb (best with -O0)
  --overflow-checks  panic on integer overflow (the default below -O2)
  --target <name>    cross-compile, e.g. aarch64-linux, riscv64-linux, wasm32, thumbv7em-none
  --lib              no `main` required (library object / wasm module)
  --libc, --no-libc  link the C library or not (Linux; automatic by default)
  --locked           in a project: fail instead of changing xero.lock (for CI)
```

## Targets

| Target | Kind |
|---|---|
| `x86_64-linux`, `aarch64-linux`, `riscv64-linux` | static executables with Xero's own runtime (no libc), from any Linux host |
| `x86_64-macos`, `aarch64-macos`, `x86_64-windows` | objects (cross-compiled) |
| `wasm32` | standalone WebAssembly modules (`export fn` becomes a wasm export) |
| `x86_64-none`, `aarch64-none`, `riscv64-none`, `riscv32-none`, `thumbv7em-none` | bare-metal objects |

## Examples

| File | Shows |
|---|---|
| [`examples/hello.xr`](examples/hello.xr) | the smallest program |
| [`examples/tour.xr`](examples/tour.xr) | a tour of the language |
| [`examples/ownership.xr`](examples/ownership.xr) | moves, borrows, RAII |
| [`examples/concurrency.xr`](examples/concurrency.xr) | threads, `Mutex`, `Channel`, no data races |
| [`examples/wc.xr`](examples/wc.xr) | files and command-line arguments: a small `wc` |
| [`examples/whats_new_0_5.xr`](examples/whats_new_0_5.xr) | generic traits, indexing, iterators, `impl Trait`, `dyn Trait`, `async fn` |
| [`examples/sieve.xr`](examples/sieve.xr) | CPU-bound code (within about 10% of C at `-O3`) |
| [`examples/wasm_math.xr`](examples/wasm_math.xr) | a 447-byte WebAssembly module |
| [`examples/baremetal.xr`](examples/baremetal.xr) | no OS: MMIO with `volatile_load`/`volatile_store`, inline asm |

The test programs in [`tests/run`](tests/run) cover every implemented feature,
and [`tests/fail`](tests/fail) contains programs that the compiler must reject:
use after move, aliasing violations, dangling references, data races
on `static mut`, non-exhaustive matches and more.

## Documentation

* [Language reference](docs/LANGUAGE.md)
* [Compiler architecture](docs/COMPILER.md)
* [Roadmap](docs/ROADMAP.md)

## Status

Xero 0.8 is a working compiler. Language features:

* **Types:** structs and enums (which can hold references), enums with data,
  closures (`Fn`, `FnMut`, `FnOnce`), and function pointers.
* **Traits and generics:** traits with default methods and supertraits,
  generic traits, associated types and constants, `Copy` and `Clone`,
  operator and indexing traits,
  iterators, `impl Trait` returns, trait objects (`dyn Trait`), and generics
  with bounds.
* **Control flow:** pattern matching with exhaustiveness checking, slicing,
  and errors as values.
* **Concurrency:** threads with `spawn`, where data races are compile errors,
  plus `Mutex`, `Channel` and atomics; `async fn` and `.await` compiled to
  state machines.

Compiler and runtime support:

* **Safety:** RAII and a borrow checker that needs no lifetime annotations;
  overflow checks in debug builds.
* **Tooling:** projects (`xeroc new`, a `xero.toml` manifest with path and
  git dependencies, a committed `xero.lock` pinning their exact commits,
  `xeroc update`), `xeroc test`, a formatter (`xeroc fmt`), and debug
  information for gdb and lldb (`-g`).
* **Standard library:** modules, `Box`, `Vec`, `String`, format strings
  checked at compile time, `HashMap`, `HashSet`, `TreeMap` and `VecDeque`, files and directories
  (`std.fs`), arguments and environment variables (`std.env`), running
  programs (`std.process`), and time (`std.time`).
* **Runtime:** none on Linux beyond a few KB of Xero code: system calls, an
  allocator and threads, with no C library.
* **Low level:** unsafe code, raw pointers, C FFI, inline assembly, and
  cross-compilation.

See the [roadmap](docs/ROADMAP.md) and the [changelog](CHANGELOG.md).

```console
$ cargo test       # builds and runs every test program
```

## License

Xero is licensed under either of

* the [MIT License](LICENSE-MIT), or
* the [Apache License, Version 2.0](LICENSE-APACHE)

at your option. Unless you state otherwise, any contribution you submit for
inclusion in Xero is licensed the same way, without any additional terms.
