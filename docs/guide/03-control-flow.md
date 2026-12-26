# 3. Control flow

## `if`

```xero
// if.xr
fn main() {
    let temperature = 31
    if temperature > 30 {
        println("hot")
    } else if temperature < 10 {
        println("cold")
    } else {
        println("fine")
    }
}
```

```text
hot
```

The condition needs no parentheses, but the braces are required. The
condition must be a `bool`: Xero does not treat `0`, an empty string or a
missing value as false.

`if` is an expression, so it can produce a value. Both branches must then
have the same type:

```xero
// if_value.xr
fn main() {
    let n = 7
    let parity = if n % 2 == 0 { "even" } else { "odd" }
    println(parity)
}
```

```text
odd
```

This replaces the `cond ? a : b` operator of C-like languages.

The comparison operators are `==`, `!=`, `<`, `<=`, `>` and `>=`, and the
logical ones are `&&`, `||` and `!`. Comparisons cannot be chained:
`a < b < c` is an error; write `a < b && b < c`.

## Loops

`while` repeats while its condition holds:

```xero
// collatz.xr
fn main() {
    let mut n = 27
    let mut steps = 0
    while n != 1 {
        n = if n % 2 == 0 { n / 2 } else { 3 * n + 1 }
        steps += 1
    }
    println("27 reaches 1 in {} steps", steps)
}
```

```text
27 reaches 1 in 111 steps
```

`for` goes through the values of a range, an array, or any other sequence.
`a..b` is the range from `a` up to but not including `b`; `a..=b` includes
`b`:

```xero
// for.xr
fn main() {
    for i in 0..3 {
        println(i)
    }
    let mut total = 0
    for i in 1..=100 {
        total += i
    }
    println(total)
    let words = ["red", "green", "blue"]
    for w in words {
        println(w)
    }
}
```

```text
0
1
2
5050
red
green
blue
```

`(0..3).rev()` goes through a range backwards: 2, 1, 0.

`loop` repeats forever, until a `break`. A `break` in a `loop` can carry a
value out of it, which makes `loop` an expression too:

```xero
// loop.xr
fn main() {
    let mut i = 0
    let first_big_square = loop {
        i += 1
        if i * i > 50 {
            break i * i
        }
    }
    println(first_big_square)
}
```

```text
64
```

`continue` skips to the next round of the innermost loop, and `break` leaves
it. They always refer to the innermost loop: to leave two loops at once, use
a flag, or move the loops into a function and `return`:

```xero
// search.xr
fn find_pair(target: i32) -> (i32, i32) {
    for a in 1..10 {
        for b in 1..10 {
            if a * b == target && a < b {
                return (a, b)
            }
        }
    }
    (0, 0)
}

fn main() {
    let (a, b) = find_pair(21)
    println("{} * {} = 21", a, b)
}
```

```text
3 * 7 = 21
```

## `match`

`match` compares a value against a list of *patterns*, and runs the first
arm that fits:

```xero
// grade.xr
fn grade(score: i32) -> &str {
    match score {
        90..=100 => "A"
        80..=89 => "B"
        70..=79 => "C"
        _ => "below C"
    }
}

fn main() {
    println(grade(95))
    println(grade(85))
    println(grade(12))
}
```

```text
A
B
below C
```

Each arm is `pattern => expression`, one per line. `_` matches anything.
Patterns can be literals (`3`, `'a'`, `true`), ranges (`1..=9`) and
alternatives (`0 | 1`).

A `match` must be **exhaustive**: it must handle every possible value. If
you forget a case, the program does not compile:

```xero
// incomplete.xr
fn name(n: i32) -> &str {
    match n {
        1 => "one"
        2 => "two"
    }
}

fn main() {
    println(name(1))
}
```

```console
$ xeroc check incomplete.xr
error: non-exhaustive patterns: not every value of type `i32` is covered
  --> incomplete.xr:3:11
  |
3 |     match n {
  |           ^
help: add a `_ => ...` arm to handle the remaining values

error: could not compile due to 1 previous error
```

This is much more useful with enums, where the compiler can tell you exactly
which case is missing. That is the next chapter.

Next: [Structs, enums and pattern matching](04-structs-enums-matching.md).
