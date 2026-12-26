# 2. Values, types and functions

## Variables

`let` gives a name to a value:

```xero
// let.xr
fn main() {
    let name = "Ada"
    let year = 1815
    println("{} was born in {}", name, year)
}
```

```text
Ada was born in 1815
```

`println` with more than one argument takes a *format string*: each `{}` is
replaced by the next argument. The compiler checks the format string, so a
missing or extra argument is a compile error, not a surprise at run time.

Variables cannot be changed unless they are declared with `let mut`:

```xero
// counter.xr
fn main() {
    let count = 0
    count += 1
    println(count)
}
```

```console
$ xeroc check counter.xr
error: cannot mutate immutable variable `count`
  --> counter.xr:4:5
  |
4 |     count += 1
  |     ^^^^^^^^^^
note: `count` is declared here without `mut`
  --> counter.xr:3:9
  |
3 |     let count = 0
  |         ^^^^^
help: make it mutable: `let mut count`

error: could not compile due to 1 previous error
```

With `let mut count = 0` the program prints `1`. Making mutation explicit
means that when you read `let`, you know the value never changes, which
matters more and more as programs grow. Most variables in Xero code are not
`mut`.

A new `let` with the same name *shadows* the old variable. This is common
when a value is converted step by step:

```xero
// shadow.xr
fn main() {
    let input = "  42 "
    let input = input.trim()
    let input = input.parse_int().unwrap()
    println(input + 1)
}
```

```text
43
```

(`parse_int` returns either a number or an error; `unwrap` takes the number,
and stops the program if there was an error. Chapter 6 shows better ways to
handle errors.)

Every variable must be given a value when it is declared. There is no
"uninitialized" and no `null`.

## Types

Xero is statically typed: every value has a type known at compile time. You
rarely have to write the types of local variables, because the compiler
infers them, but you can:

```xero fragment
let year: i32 = 1815
let ratio: f64 = 0.75
```

The basic types are:

| Type | Values |
|---|---|
| `i8` `i16` `i32` `i64` `isize` | signed integers of 8 to 64 bits; `isize` is the size of a pointer |
| `u8` `u16` `u32` `u64` `usize` | unsigned integers; `usize` is used for sizes and indexes |
| `f32` `f64` | floating-point numbers |
| `bool` | `true` and `false` |
| `&str` | a piece of text (a *string slice*; chapter 8) |
| `()` | "unit", the type of "no value", what a function without a result returns |

An integer literal without other information is an `i32`, and a
floating-point literal is an `f64`. If a later use needs another type, the
literal takes that type instead. A suffix gives the type directly:

```xero
// numbers.xr
fn main() {
    let big: u64 = 3_000_000_000      // `_` separates digits
    let small = 200u8                  // a suffix: this is a u8
    let mask = 0xFF
    let flags = 0b1010
    println(big)
    println(small)
    println(mask + flags)
    println(7 / 2)
    println(7 % 2)
    println(7.0 / 2.0)
    println(i32.MAX)
    println(u8.MAX)
}
```

```text
3000000000
200
265
3
1
3.5
2147483647
255
```

Integer division rounds toward zero, and `%` is the remainder.

### Numbers do not convert by themselves

Arithmetic needs both sides to have the same type. Converting is always
explicit, with `as`:

```xero
// convert.xr
fn main() {
    let count: i32 = 7
    let total: i64 = 1000
    println(total + count as i64)
    let average = total as f64 / count as f64
    println(average)
    println(average as i32)       // float to integer rounds toward zero
    let wide: i32 = 300
    println(wide as u8)           // a narrower integer keeps the low bits
}
```

```text
1007
142.85714285714286
142
44
```

Without the `as i64`, the compiler would reject `total + count`. This is
deliberate: a silent conversion between, say, a signed and an unsigned
integer is a classic source of bugs. A floating-point number prints with as
few digits as it takes to read back as exactly the same number; chapter 8
shows how to choose the format.

### Overflow

What happens when an integer gets too big for its type?

```xero
// overflow.xr
fn main() {
    let mut n: u8 = 250
    n += 10
    println(n)
}
```

```console
$ xeroc run -O0 overflow.xr
panic: attempt to add with overflow
$ xeroc run overflow.xr
4
```

In a debug build (below `-O2`) and in tests, overflow stops the program
with a *panic*. In an optimized build (`-O2`, the default, or `-O3`) the
check is left out for speed, and the value wraps around. Either way,
overflow is never undefined behavior. When wrapping is what you want, say
so with `n.wrapping_add(10)`; `n.checked_add(10)` returns no value instead
of overflowing.

### Characters are bytes

A character literal such as `'A'` is a byte: a `u8` holding the ASCII code.

```xero
// chars.xr
fn main() {
    let c = 'A'
    println(c)
    println(c + 2)
    println('7' - '0')
}
```

```text
65
67
7
```

Text is UTF-8, and is handled as strings (chapter 8), not as single
characters.

## Tuples and arrays

A tuple groups a fixed number of values of possibly different types. An
array holds a fixed number of values of the same type:

```xero
// groups.xr
fn main() {
    let pair = (1, "one")
    println(pair.0)
    println(pair.1)
    let (number, word) = pair          // take a tuple apart
    println("{} is {}", number, word)

    let primes = [2, 3, 5, 7]           // type [i32; 4]
    println(primes[0])
    println(primes.len())
    let zeros = [0u8; 16]               // sixteen zero bytes
    println(zeros.len())
}
```

```text
1
one
1 is one
2
4
16
```

An array's length is part of its type: `[i32; 4]`. For a list that grows,
use a `Vec` (chapter 8). Indexing is checked: reading `primes[10]` stops the
program with `panic: index out of bounds` instead of reading whatever is in
memory there.

## Constants

`const` declares a value known at compile time. Constants are declared
outside functions, with their type, and are named in capitals by convention:

```xero
// const.xr
const SECONDS_PER_MINUTE: i64 = 60
const MINUTES_PER_HOUR: i64 = 60

fn main() {
    println(3 * MINUTES_PER_HOUR * SECONDS_PER_MINUTE)
}
```

```text
10800
```

## Functions

Functions are declared with `fn`. Parameters always have types, and the
result type follows `->`:

```xero
// functions.xr
fn area(width: f64, height: f64) -> f64 {
    width * height
}

fn describe(width: f64, height: f64) {
    println("{} by {} is {}", width, height, area(width, height))
}

fn main() {
    describe(3.0, 4.5)
}
```

```text
3.0 by 4.5 is 13.5
```

There is no `return` in `area`: the last expression of a block is its value.
Functions are declared in any order; `describe` could come after `main`.
`describe` has no result type, so it returns `()`.

`return` ends a function early:

```xero
// return.xr
fn sign(n: i32) -> i32 {
    if n < 0 {
        return -1
    }
    if n == 0 {
        return 0
    }
    1
}

fn main() {
    println(sign(-5))
    println(sign(0))
    println(sign(12))
}
```

```text
-1
0
1
```

A function can return several values as a tuple:

```xero
// divmod.xr
fn divmod(a: i32, b: i32) -> (i32, i32) {
    (a / b, a % b)
}

fn main() {
    let (q, r) = divmod(17, 5)
    println("17 = 5 * {} + {}", q, r)
}
```

```text
17 = 5 * 3 + 2
```

### Blocks are expressions

Any `{ ... }` block has a value, its last expression. So does `if`, as the
next chapter shows. This lets you compute a value in a few steps without
leaving temporary variables around:

```xero
// block.xr
fn main() {
    let price = 250
    let total = {
        let tax = price / 5
        price + tax
    }
    println(total)
}
```

```text
300
```

`tax` exists only inside the block.

## Long lines

A statement ends at the end of its line. To continue an expression on the
next line, end the line with the operator; a method call may also continue
on a line that starts with `.`:

```xero fragment
let total = price
    + tax                 // wrong: a new statement
let total = price +
    tax                   // right
let words = text.trim()
    .split_whitespace()   // right
```

A line that starts with `+ tax` would be a statement of its own, which does
nothing, so the compiler rejects it:

```xero
// continued.xr
fn main() {
    let price = 100
    let total = price
        - 20
    println(total)
}
```

```console
$ xeroc check continued.xr
error: the result of this `-` is never used, so this statement does nothing
  --> continued.xr:5:9
  |
5 |         - 20
  |         ^^^^
help: a line that starts with `-` is a new statement; to continue the previous line, end that line with the operator instead

error: could not compile due to 1 previous error
```

## Comments

`//` starts a comment that runs to the end of the line, and `/* ... */`
encloses one that can span lines (and nest). A comment starting with `///`
documents the item after it; editors show it when you hover over a use of
that item.

```xero fragment
/// The area of a rectangle.
fn area(width: f64, height: f64) -> f64 {
    width * height    // no rounding
}
```

Next: [Control flow](03-control-flow.md).
