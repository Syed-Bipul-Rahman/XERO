# Learn Xero

This guide teaches Xero to programmers who already know another language,
such as Python, JavaScript, Go, Java or C. It does not assume that you know
Rust. Each chapter builds on the ones before it, with small programs you can
run.

The [language reference](../LANGUAGE.md) is the complete description of the
language and the standard library. This guide is the gentler way in: it
explains less, but says why.

## Chapters

1. [Getting started](01-getting-started.md): install, the first program,
   projects and tests
2. [Values, types and functions](02-values-types-functions.md)
3. [Control flow](03-control-flow.md)
4. [Structs, enums and pattern matching](04-structs-enums-matching.md)
5. [Ownership, moves and borrowing](05-ownership.md): the heart of Xero
6. [Errors: `Result`, `try`, `throw` and `catch`](06-errors.md)
7. [Traits and generics](07-traits-generics.md)
8. [Collections and strings](08-collections-strings.md)
9. [Modules and projects](09-modules-projects.md): `xero.toml`, dependencies
   and `xero.lock`
10. [Closures and iterators](10-closures-iterators.md)
11. [Concurrency](11-concurrency.md): `spawn`, `Mutex`, `Channel`, `Send` and
    `Sync`
12. [Async and networking](12-async-networking.md)
13. [Unsafe code and C](13-unsafe-ffi.md)
14. [Tooling](14-tooling.md): formatting, editors and debugging

If you are in a hurry, read chapters 1 to 6: they cover enough to write
useful programs. Chapter 5 is the one that makes Xero different from most
languages; take your time with it.

## How to read the code

A code block that starts with a file name comment is a complete program:

```xero
// hello.xr
fn main() {
    println("Hello, Xero!")
}
```

```text
Hello, Xero!
```

The first line is an ordinary comment, so the program works with or without
it (line numbers in error messages count it). Save the program under that
name and run it with `xeroc run hello.xr`. The block after it shows exactly
what it prints. When the point is a command and what it
says (often a compile error), the commands are shown with a `$` prompt:

```console
$ xeroc run hello.xr
Hello, Xero!
```

A block without a file name is a **fragment**: a few lines taken from a
larger program, to show one idea. Fragments do not compile on their own.

```xero fragment
let answer = 6 * 7
```

Every complete program in this guide, and every command shown with its
output, is compiled and run by the test suite (`tests/guide.rs`), so the
output you see is what the current compiler prints.
