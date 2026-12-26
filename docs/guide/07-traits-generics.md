# 7. Traits and generics

A **trait** names a set of methods that several types can provide. Where
other languages use interfaces or base classes, Xero uses traits: a function
can accept any type that implements a trait, and the standard library uses
traits to define what `==`, `+`, `{}` or `for` mean for a type.

## Defining and implementing a trait

```xero
// traits.xr
trait Shape {
    fn area(&self) -> f64

    // methods with a body are defaults; implementations may replace them
    fn name(&self) -> &str {
        "a shape"
    }

    fn describe(&self) {
        println("{} with area {}", self.name(), self.area())
    }
}

struct Circle {
    r: f64
}

struct Square {
    side: f64
}

impl Shape for Circle {
    fn area(&self) -> f64 {
        3.14159 * self.r * self.r
    }

    fn name(&self) -> &str {
        "a circle"
    }
}

impl Shape for Square {
    fn area(&self) -> f64 {
        self.side * self.side
    }
}

fn main() {
    let c = Circle { r: 1.0 }
    let s = Square { side: 2.0 }
    c.describe()
    s.describe()
}
```

```text
a circle with area 3.14159
a shape with area 4.0
```

A type implements a trait in an `impl Trait for Type` block, which must
provide every method that has no default. A type can implement any number of
traits, and you can implement your own traits for types you did not write,
even for numbers (`impl Shape for f64` is allowed).

## Generic functions

A function can work with any type that implements a trait. The type is a
*parameter* of the function, written in angle brackets, and the *bound*
after the colon says what it must implement:

```xero
// generic.xr
trait Shape {
    fn area(&self) -> f64
}

struct Square {
    side: f64
}

impl Shape for Square {
    fn area(&self) -> f64 {
        self.side * self.side
    }
}

fn total_area<T: Shape>(shapes: &[T]) -> f64 {
    let mut sum = 0.0
    for s in shapes {
        sum += s.area()
    }
    sum
}

fn largest<T: Ord + Copy>(items: &[T]) -> T {
    let mut best = items[0]
    for x in items {
        if *x > best {
            best = *x
        }
    }
    best
}

fn main() {
    println(total_area(&[Square { side: 1.0 }, Square { side: 2.0 }]))
    println(largest(&[3, 9, 2]))
    println(largest(&[2.5, -1.0]))
}
```

```text
5.0
9
2.5
```

`T: Ord + Copy` asks for two traits: `Ord` for comparing with `>`, and `Copy`
so that `best = *x` may copy the value out. Calling `largest` with a type
that is not ordered is an error at the call. When the bounds get long, they
can move to a `where` clause:

```xero fragment
fn report<T>(items: &[T]) where T: Shape + Display {
    ...
}
```

The compiler infers `T` from the arguments. When it cannot, give it
explicitly: `size_of<u64>()`, `Vec<i32>.new()`.

### Generics cost nothing at run time

The compiler generates a separate copy of a generic function for each type
it is used with (this is called *monomorphization*). `largest` for `i32`
and `largest` for `f64` become two ordinary functions, each as fast as if
you had written it by hand for that type. The price is a larger executable
when a generic function is used with many types.

## Generic types

Structs and enums can have type parameters too. `Option<T>`, `Result<T,
E>` and `Vec<T>` are generic types from the standard library. Here is a
stack of your own:

```xero
// stack.xr
struct Stack<T> {
    items: Vec<T>
}

impl<T> Stack<T> {
    fn new() -> Stack<T> {
        Stack { items: Vec.new() }
    }

    fn push(&mut self, x: T) {
        self.items.push(x)
    }

    fn pop(&mut self) -> Option<T> {
        self.items.pop()
    }

    fn len(&self) -> usize {
        self.items.len()
    }
}

fn main() {
    let mut s: Stack<String> = Stack.new()
    s.push(String.from("first"))
    s.push(String.from("second"))
    println(s.len())
    if s.pop() is Some(top) {
        println(&top)
    }
}
```

```text
2
second
```

`impl<T> Stack<T>` declares the methods for every `T`. An `impl` can also
be for one kind of stack only, such as `impl Stack<i32>`, or for all stacks
whose elements implement a trait: `impl<T: Display> Stack<T>`.

## Operators are traits

`a + b` on your own type calls the `add` method of the `Add` trait,
`a == b` calls `Eq`, and `a < b` calls `Ord`. Implementing them makes your
types work with operators, and with everything in the standard library that
needs them, such as `sort`:

```xero
// money.xr
copy struct Money {
    cents: i64
}

impl Add for Money {
    fn add(self, other: Money) -> Money {
        Money { cents: self.cents + other.cents }
    }
}

impl Eq for Money {
    fn eq(&self, other: &Money) -> bool {
        self.cents == other.cents
    }
}

impl Ord for Money {
    fn cmp(&self, other: &Money) -> Ordering {
        compare(self.cents, other.cents)
    }
}

impl Display for Money {
    fn fmt(&self, out: &mut String) {
        out.push_str(format("${}.{:02}", self.cents / 100, self.cents % 100).as_str())
    }
}

fn main() {
    let a = Money { cents: 1250 }
    let b = Money { cents: 199 }
    println("{}", a + b)
    println(a > b)
    let mut prices = [Money { cents: 500 }, a, b].to_vec()
    prices.sort()
    for p in &prices {
        println("{}", p)
    }
}
```

```text
$14.49
true
$1.99
$5.00
$12.50
```

`compare(a, b)` returns an `Ordering`: `Ordering.Less`, `Ordering.Equal` or
`Ordering.Greater`. `Ord` provides `<`, `<=`, `>` and `>=` from `cmp`. The
other operator traits are `Sub`, `Mul`, `Div`, `Rem`, `Neg` and `Index`;
the [reference](../LANGUAGE.md#operators-on-your-own-types) lists them all.

Two more traits from the prelude are worth knowing now. `Clone` provides
`clone()`, an independent copy of a value; `String`, `Vec` and the other
standard types implement it, and you can implement it for your own types.
`Copy` is the trait of copy types (chapter 5). You cannot implement it
yourself; declare the type `copy struct` instead. It is useful as a bound,
as in `largest` above.

## Trait objects: `dyn Trait`

Generics are resolved at compile time: a `Vec<T>` holds values of one type
`T`. To keep values of *different* types in one list, use a trait object.
`dyn Shape` means "some type that implements `Shape`, decided at run time".
Its size is not known at compile time, so it is always used behind a pointer,
such as `&dyn Shape` or `Box<dyn Shape>` (a `Box` owns a value stored in
heap memory):

```xero
// dyn.xr
trait Shape {
    fn area(&self) -> f64
}

struct Circle {
    r: f64
}

struct Square {
    side: f64
}

impl Shape for Circle {
    fn area(&self) -> f64 {
        3.14159 * self.r * self.r
    }
}

impl Shape for Square {
    fn area(&self) -> f64 {
        self.side * self.side
    }
}

fn main() {
    let mut shapes: Vec<Box<dyn Shape>> = Vec.new()
    shapes.push(Box.new(Circle { r: 1.0 }))
    shapes.push(Box.new(Square { side: 3.0 }))
    for s in &shapes {
        println(s.area())
    }
}
```

```text
3.14159
9.0
```

A call through a trait object looks up the method in a table at run time
(*dynamic dispatch*). Everywhere else, Xero calls are resolved at compile
time, so you only pay for this where you write `dyn`. Prefer generics; use
`dyn` for collections of mixed types and similar cases.

Not every trait can be used as `dyn`: its methods must take `&self` or
`&mut self`, must not be generic, and must not mention `Self`.

## More

Traits can do more than this chapter shows: traits with type parameters,
associated types (`type Item`, as in the `Iterator` trait of chapter 10),
associated constants, static functions such as `T.zero()`, and supertraits
(`trait Solid extends Shape`). Section 6 of the
[reference](../LANGUAGE.md#6-traits-and-generics) describes them.

Next: [Collections and strings](08-collections-strings.md).
