# 1. Getting started

## Installing

On Linux and macOS:

```sh
curl -fsSL https://download.xerolang.org/install.sh | sudo bash
```

On Windows, in PowerShell:

```powershell
irm https://download.xerolang.org/install.ps1 | iex
```

This installs one program, `xeroc`, the Xero compiler. It also contains
everything else you will use: the build tool, the test runner, the formatter
and the language server for editors. On Linux nothing else is needed. On
macOS it uses the Xcode Command Line Tools, and on Windows the Visual Studio
C++ Build Tools, to link programs; the installer checks for them.
[INSTALL.md](../../INSTALL.md) has the details and other ways to install,
including building from source.

## The first program

Create a file named `hello.xr`:

```xero
// hello.xr
fn main() {
    println("Hello, world!")
}
```

```console
$ xeroc run hello.xr
Hello, world!
```

`xeroc run` compiles the program and runs it. A Xero program starts at its
`main` function. `println` prints its argument and a line break.

Notice what is not there: no semicolons and no imports. A statement ends at
the end of its line (you may use `;` to put two statements on one line), and
`println` is part of the *prelude*, a small set of names that every file can
use.

`xeroc build` compiles without running. It writes an executable to the
current directory (`-o` chooses another name):

```console
$ xeroc build hello.xr
$ ./hello
Hello, world!
```

Xero compiles to native machine code, through LLVM. The executable does not
need Xero installed to run: on Linux it does not even need the C library, and
"hello, world" is about 9 KB.

When you only want to know whether a program is correct, `xeroc check` runs
every check of the compiler but produces no executable. It is the fastest of
the three.

## When the compiler says no

Errors point at the code with a line number, a column and an explanation:

```xero
// typo.xr
fn main() {
    let greeting = "Hello"
    println(greting)
}
```

```console
$ xeroc check typo.xr
error: cannot find value `greting` in this scope
  --> typo.xr:4:13
  |
4 |     println(greting)
  |             ^^^^^^^
help: a similar name exists: `greeting`

error: could not compile due to 1 previous error
```

Xero checks a lot at compile time, more than most languages: types, of
course, but also that no value is used after it has been given away and
that no data is shared between threads unsafely. Much of this guide is about
those checks. The error messages are part of how you learn the language, so
the guide shows them as the compiler prints them.

## Projects

A single file is fine for small programs. Anything bigger is a *project*:
a directory with a manifest named `xero.toml`. `xeroc new` creates one:

```console
$ xeroc new greeter
created program `greeter` in greeter/
    cd greeter && xeroc run
$ cd greeter
$ xeroc run
Hello, world!
```

The new project has four files:

```text
greeter/
  xero.toml          the manifest: the project's name, version and dependencies
  src/main.xr        the program
  src/greeting.xr    a module that main.xr imports
  tests/greeting.xr  tests for that module
```

```console
$ cat xero.toml
[package]
name = "greeter"
version = "0.1.0"

[dependencies]
$ cat src/main.xr
import greeting

fn main() {
    println(greeting.hello("world"))
}
$ cat src/greeting.xr
module greeting

pub fn hello(name: &str) -> String {
    format("Hello, {}!", name)
}
```

Inside a project, `xeroc build`, `xeroc run` and `xeroc check` take no file
name. `xeroc build` writes the executable to `build/greeter`. Chapter 9 says
more about modules (`import`, `module`, `pub`) and dependencies.

## Tests

A test is a function whose name starts with `test_`, in a file in `tests/`:

```console
$ cat tests/greeting.xr
import greeting

fn test_hello() {
    assert_eq(greeting.hello("Xero").as_str(), "Hello, Xero!")
}
$ xeroc test
test greeting.test_hello ... ok

1 passed, 0 failed
```

`assert_eq(a, b)` stops the test if `a` and `b` differ. Let's add a test that
fails, to see what that looks like. Add this to `tests/greeting.xr`:

```xero
// tests/greeting.xr
import greeting

fn test_hello() {
    assert_eq(greeting.hello("Xero").as_str(), "Hello, Xero!")
}

fn test_shout() {
    let loud = greeting.hello("you").to_upper()
    assert_eq(loud.as_str(), "Hello, YOU!")
}
```

```console
$ xeroc test
test greeting.test_hello ... ok
test greeting.test_shout ... FAILED

---- greeting.test_shout ----
panic: assertion failed: left == right
  left: HELLO, YOU!
 right: Hello, YOU!

1 passed, 1 failed
```

`to_upper` changed the whole string, not just the name. Each test runs in a
process of its own, so a failing test does not stop the others.
`xeroc test shout` runs only the tests whose name contains `shout`.

`assert_ne(a, b)` and `assert(condition, "message")` are the other two
checks. All three
can be used in programs too, not only in tests.

## Editors

`editors/vscode` in the Xero repository is an extension for Visual Studio
Code. Other editors that support the Language Server Protocol can run
`xeroc lsp`. Chapter 14 explains how.

Next: [Values, types and functions](02-values-types-functions.md).
