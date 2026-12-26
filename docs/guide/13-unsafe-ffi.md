# 13. Unsafe code and C

Everything so far has been *safe* Xero: the compiler proves that the
program cannot use freed memory, read out of bounds or race. Some code
cannot be proven safe by the compiler: calling C libraries, talking to
hardware, or building a data structure such as `Vec` out of raw memory. For
that there is `unsafe`.

`unsafe` does not turn off the checks. Ownership, borrowing and types work
as usual inside it. It allows a few more operations, whose safety *you*
promise:

* dereferencing a raw pointer (`*T`);
* reading or writing a `static mut` variable;
* calling a C function, or a function declared `unsafe fn`;
* a few low-level intrinsics, such as `volatile_load` and `asm`.

Keep `unsafe` blocks small, and wrap them in safe functions whose callers
cannot misuse them. When a program misbehaves in a way safe code cannot, the
`unsafe` blocks are the only places to look.

## Calling C

A function declared without a body is a C function. It is always `unsafe`
to call, since the compiler cannot check what it does:

```xero
// c_functions.xr
unsafe fn strlen(s: *u8) -> usize
unsafe fn abs(x: i32) -> i32

fn main() {
    // string literals end with a zero byte, so they are valid C strings
    let n = unsafe { strlen("hello" as *u8) }
    println(n)
    println(unsafe { abs(-7) })
}
```

```text
5
7
```

A program that declares C functions is linked with the system's C library.
`xeroc` has no option yet to link other C libraries; to use one, build an
object file with `xeroc build --emit obj` and link it yourself with the C
compiler. C's `printf` and other
functions with a variable number of arguments are declared with `...`:
`unsafe fn printf(format: *u8, ...) -> i32`.

The other direction works too: `export fn` gives a function an unmangled
name and the C calling convention, so C code can call it.
`xeroc build --lib --emit obj` builds an object file without a `main`, for C
programs to link:

```xero fragment
export fn add(a: i32, b: i32) -> i32 {
    a + b
}
```

Structs are laid out like C structs, so they can be passed to C as they are.

## Raw pointers

`*T` is a raw pointer: like a reference, but the compiler does not check
what it points to. A reference converts to a raw pointer with `as`, and
`p + n` advances by `n` elements:

```xero
// pointers.xr
static mut CALLS: u64 = 0

fn record_call() {
    unsafe {
        CALLS += 1
    }
}

fn main() {
    let mut values = [10, 20, 30]
    let p = &mut values as *i32
    unsafe {
        *(p + 1) = 25
        println(*(p + 2))
    }
    println(values[1])
    record_call()
    record_call()
    println(unsafe { CALLS })
}
```

```text
30
25
2
```

`static mut` declares a global variable that can change. Every access needs
`unsafe`, because two threads could use it at the same time; prefer the
types of `std.sync`.

## Types built on raw pointers

A type that holds raw pointers is neither `Send` nor `Sync` (chapter 11):
the compiler cannot know what the pointers reach. If you have made such a
type thread-safe, say so with `unsafe impl`, the one place where the
compiler takes your word for it:

```xero fragment
struct Counter {
    p: *i64        // only used through atomic operations
}

unsafe impl Send for Counter {}
unsafe impl Sync for Counter {}
```

## Without an operating system

Xero programs also run where there is no operating system at all.
`xeroc build --target thumbv7em-none` (or `x86_64-none`, `aarch64-none`,
`riscv64-none`, `riscv32-none`) builds an object file for bare metal,
`--target wasm32` a WebAssembly module, and `xeroc targets` lists them all.
`volatile_load`, `volatile_store` and `asm` reach the hardware;
[`examples/baremetal.xr`](../../examples/baremetal.xr) and
[`examples/wasm_math.xr`](../../examples/wasm_math.xr) show how. Section 9 of
the [reference](../LANGUAGE.md#9-unsafe-code-and-the-hardware) lists
everything `unsafe` allows.

Next: [Tooling](14-tooling.md).
