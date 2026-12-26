# 4. Structs, enums and pattern matching

Xero has no classes. Data is described with **structs** (a value made of
several named fields) and **enums** (a value that is one of several
alternatives). Behavior is attached to them with `impl`, and shared between
types with traits (chapter 7).

## Structs

```xero
// point.xr
struct Point {
    x: i32
    y: i32
}

fn main() {
    let p = Point { x: 3, y: -4 }
    println(p.x)
    let mut q = Point { x: 0, y: 0 }
    q.y = 10
    println("({}, {})", q.x, q.y)
}
```

```text
3
(0, 10)
```

Fields are listed one per line, without commas. A struct value is created by
naming every field. Changing a field needs a `let mut` variable, as for any
other change.

## Methods

Functions that belong to a type go in an `impl` block:

```xero
// methods.xr
struct Point {
    x: i32
    y: i32
}

impl Point {
    /// A point at (x, y).
    fn new(x: i32, y: i32) -> Point {
        Point { x: x, y: y }
    }

    /// The distance from the origin, walking along the grid.
    fn manhattan(&self) -> i32 {
        self.x.abs() + self.y.abs()
    }

    fn shift(&mut self, dx: i32, dy: i32) {
        self.x += dx
        self.y += dy
    }
}

fn main() {
    let mut p = Point.new(3, -4)
    println(p.manhattan())
    p.shift(1, 1)
    println(p.manhattan())
}
```

```text
7
7
```

A function in an `impl` without a `self` parameter, such as `new`, is called
on the type: `Point.new(3, -4)`. There are no constructors in Xero; a
function named `new` that returns the value is the convention.

A function with a `self` parameter is a *method*, called on a value:
`p.manhattan()`. How it takes `self` says what it does with the value:

| Receiver | Meaning |
|---|---|
| `&self` | reads the value |
| `&mut self` | may change the value; the caller needs a `let mut` variable |
| `self` | takes the value over (chapter 5 explains what that means) |

`.` is used for everything: fields (`p.x`), methods (`p.shift(1, 1)`),
functions of a type (`Point.new`), and, as you will see, enum variants and
modules.

## Enums

An enum is a type whose values are one of a fixed set of *variants*. Each
variant can carry data of its own:

```xero
// shapes.xr
enum Shape {
    Circle(f64)
    Rect(f64, f64)
    Empty
}

fn area(s: &Shape) -> f64 {
    match s {
        Shape.Circle(r) => 3.14159 * *r * *r
        Shape.Rect(w, h) => *w * *h
        Shape.Empty => 0.0
    }
}

fn main() {
    let shapes = [Shape.Circle(1.0), Shape.Rect(2.0, 3.5), Shape.Empty]
    for s in &shapes {
        println(area(s))
    }
}
```

```text
3.14159
7.0
0.0
```

`match` takes the enum apart: in the arm `Shape.Rect(w, h)`, `w` and `h` are
the two numbers inside the rectangle. Because `area` receives a reference
(`&Shape`, the next chapter explains references), the names bound by the
patterns are references too, and `*w` reads the number a reference points
to.

The best part is the exhaustiveness check. Add a variant `Triangle(f64,
f64, f64)` to `Shape`, and every `match` that does not handle it stops
compiling:

```xero
// triangle.xr
enum Shape {
    Circle(f64)
    Rect(f64, f64)
    Triangle(f64, f64, f64)
}

fn area(s: &Shape) -> f64 {
    match s {
        Shape.Circle(r) => 3.14159 * *r * *r
        Shape.Rect(w, h) => *w * *h
    }
}

fn main() {
    println(area(&Shape.Rect(1.0, 2.0)))
}
```

```console
$ xeroc check triangle.xr
error: non-exhaustive patterns: `Triangle(..)` not covered
  --> triangle.xr:9:11
  |
9 |     match s {
  |           ^
help: add an arm for it: `Shape.Triangle(_, _, _) => ...`, or a `_ => ...` arm for everything else

error: could not compile due to 1 previous error
```

In a big program the compiler finds every place that needs updating for
you. For that reason, prefer listing the variants to ending a `match` with
a `_` arm, which would silently accept the new one.

Inside a `match` on an enum, a variant can also be written without the
enum's name: `Circle(r) => ...`. A name that is not a variant, on the other
hand, is a new variable that matches anything. So a misspelt variant would
quietly match every value; the compiler catches that, because the arms
after it could never run:

```xero
// typo_variant.xr
enum Light {
    Red
    Yellow
    Green
}

fn action(l: Light) -> &str {
    match l {
        Red => "stop"
        Yelow => "slow down"
        Green => "go"
    }
}

fn main() {
    println(action(Light.Green))
}
```

```console
$ xeroc check typo_variant.xr
error: this arm can never match: the arms before it already match every value it would
  --> typo_variant.xr:12:9
   |
12 |         Green => "go"
   |         ^^^^^
note: `Yelow` is a new variable here, which matches any value
  --> typo_variant.xr:11:9
   |
11 |         Yelow => "slow down"
   |         ^^^^^
help: did you mean the variant `Yellow`?

error: could not compile due to 1 previous error
```

An enum whose variants carry no data is like an enumeration in C, and
converts to an integer with `as`:

```xero
// color.xr
enum Color {
    Red
    Green = 5
    Blue
}

fn main() {
    println(Color.Red as i32)
    println(Color.Blue as i32)
}
```

```text
0
6
```

## `Option`: a value or nothing

Xero has no `null`. A value that may be missing has the type `Option<T>`,
an enum from the prelude with two variants: `Some(value)` and `None`.

```xero
// option.xr
fn first_even(numbers: &[i32]) -> Option<i32> {
    for n in numbers {
        if *n % 2 == 0 {
            return Some(*n)
        }
    }
    None
}

fn main() {
    match first_even(&[1, 3, 8, 5]) {
        Some(n) => println("found {}", n)
        None => println("no even number")
    }
    let missing = first_even(&[1, 3])
    println(missing.is_none())
    println(missing.unwrap_or(-1))
}
```

```text
found 8
true
-1
```

The type `Option<i32>` is not an `i32`, so you cannot use the result as a
number by accident: you have to say what happens when there is none. Here
the `match` handles both cases, and `unwrap_or` gives a default. `unwrap()`
takes the value and stops the program if there is none; use it only where
`None` would be a bug.

(`&[i32]` is a *slice*, a view of some numbers stored elsewhere, here in an
array literal. Chapter 8 covers slices.)

## `is`: matching one pattern

When you care about only one pattern, `x is Pattern` tests it, and in an
`if` or `while` condition it binds the names in the pattern:

```xero
// is.xr
fn main() {
    let found = "key=value".find("=")
    if found is Some(i) {
        println("= at {}", i)
    }
    let mut stack = [1, 2, 3].to_vec()
    while stack.pop() is Some(top) {
        println(top)
    }
    let empty = "".find("=")
    println(empty is None)
}
```

```text
= at 3
3
2
1
true
```

## More patterns

Patterns can take structs and tuples apart, in `match`, `let` and `for`:

```xero
// patterns.xr
struct Point {
    x: i32
    y: i32
}

fn describe(p: &Point) -> &str {
    match p {
        Point { x: 0, y: 0 } => "the origin"
        Point { x: 0, .. } => "on the y axis"
        Point { y: 0, .. } => "on the x axis"
        _ => "somewhere else"
    }
}

fn main() {
    println(describe(&Point { x: 0, y: 5 }))
    println(describe(&Point { x: 2, y: 2 }))
    let p = Point { x: 7, y: 8 }
    let Point { x, y } = p                  // two variables, x and y
    println(x + y)
    for (i, word) in ["zero", "one"].iter().enumerate() {
        println("{}: {}", i, word)
    }
}
```

```text
on the y axis
somewhere else
15
0: zero
1: one
```

In a struct pattern, `x` alone is short for `x: x` (bind the field `x` to a
variable `x`), `x: 0` requires the field to be 0, and `..` ignores the
fields not listed.

## Printing your own types

`println(value)` and `println("{}", value)` need to know how to show a value.
Your types say so by implementing the `Display` trait (traits are the subject
of chapter 7):

```xero
// display.xr
struct Point {
    x: i32
    y: i32
}

impl Display for Point {
    fn fmt(&self, out: &mut String) {
        out.push_str(format("({}, {})", self.x, self.y).as_str())
    }
}

fn main() {
    let p = Point { x: 1, y: 2 }
    println(p)
    println("p is {}", p)
    let text = format("{} and {}", p, Point { x: 3, y: 4 })
    println(text)
}
```

```text
(1, 2)
p is (1, 2)
(1, 2) and (3, 4)
```

`format` works like `println`, but returns the text as a `String` instead of
printing it.

Next: [Ownership, moves and borrowing](05-ownership.md).
