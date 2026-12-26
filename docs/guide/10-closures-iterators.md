# 10. Closures and iterators

## Closures

A closure is a function written inline, which can use the variables around
it:

```xero
// closures.xr
fn main() {
    let rate = 3
    let triple = |x: i32| x * rate         // uses `rate` from the enclosing scope
    println(triple(5))

    let mut total = 0
    let mut add = |x: i32| total += x      // changes `total`
    add(4)
    add(6)
    println(total)
}
```

```text
15
10
```

`|x: i32| x * rate` takes one parameter, `x`, and returns `x * rate`. A
closure whose body needs several statements uses a block:
`|x: i32| { let y = x + 1; y * y }`.

A closure *captures* the variables it uses. By default it borrows them: a
shared borrow for a variable it reads, an exclusive borrow for one it
changes. A closure that changes a captured variable must itself be declared
`let mut`. The borrowing rules of chapter 5 apply as usual, so while `add`
may still be called, nothing else may use `total`:

```xero
// closure_borrow.xr
fn main() {
    let mut total = 0
    let mut add = |x: i32| total += x
    add(1)
    println(total)
    add(2)
}
```

```console
$ xeroc check closure_borrow.xr
error: cannot borrow `total` because it is mutably borrowed
  --> closure_borrow.xr:6:13
  |
6 |     println(total)
  |             ^^^^^
note: mutable borrow of `total` created here
  --> closure_borrow.xr:4:19
  |
4 |     let mut add = |x: i32| total += x
  |                   ^^^^^^^^^^^^^^^^^^^
note: the mutable borrow is used later here, through `add`
  --> closure_borrow.xr:7:5
  |
7 |     add(2)
  |     ^^^^^^

error: could not compile due to 1 previous error
```

Swap the last two lines and the program compiles: after the last call of
`add`, its borrow of `total` is over.

### Passing closures to functions

A function that takes a closure is generic over its type, with a bound that
says how it is called:

```xero
// apply.xr
fn apply_twice<F: Fn(i32) -> i32>(f: F, x: i32) -> i32 {
    f(f(x))
}

fn main() {
    println(apply_twice(|x| x + 10, 1))
    let factor = 3
    println(apply_twice(|x| x * factor, 2))
}
```

```text
21
18
```

The parameter types of a closure passed this way come from the bound, so
`|x| x + 10` needs no annotation. There are three bounds:

| Bound | The closure | Can be called |
|---|---|---|
| `Fn(A) -> R` | only reads what it captured | any number of times, also through a `&` |
| `FnMut(A) -> R` | may change what it captured | any number of times, through a `&mut` |
| `FnOnce(A) -> R` | may give away what it captured | once |

Like other generics, each closure gets its own compiled copy of
`apply_twice`, and the call is usually inlined. Closures cost no allocation
and no indirect call.

A named function can be passed too: `apply_twice(double, 3)`, for a
`fn double(x: i32) -> i32`. A parameter can also have a function pointer
type, `fn(i32) -> i32`, which accepts a named function or a closure that
captures nothing. Function pointers are what C callbacks are (chapter 13).

### `move` closures

`move |...|` makes the closure take over the variables it uses, instead of
borrowing them. This is needed when the closure must outlive the scope it
was made in, for example when a function returns it:

```xero
// adder.xr
fn make_adder(n: i32) -> impl Fn(i32) -> i32 {
    move |x| x + n
}

fn main() {
    let add5 = make_adder(5)
    let add10 = make_adder(10)
    println(add5(1) + add10(1))
}
```

```text
17
```

`impl Fn(i32) -> i32` as a return type means "some type that implements
`Fn(i32) -> i32`": every closure has a type of its own, which has no name
you could write.

### Closures as trait objects

Because every closure has its own type, a `Vec` cannot hold two different
closures directly. As with other traits (chapter 7), `dyn` lifts that
restriction: a `Box<dyn Fn(i32) -> i32>` holds any closure with that
signature.

```xero
// boxed_closures.xr
fn main() {
    let factor = 10
    let mut steps: Vec<Box<dyn Fn(i32) -> i32>> = Vec.new()
    steps.push(Box.new(|x| x + 1))
    steps.push(Box.new(move |x| x * factor))
    let mut value = 4
    for step in &steps {
        value = step(value)
    }
    println(value)
}
```

```text
50
```

## Iterators

An iterator produces a sequence of values, one at a time. Every `for` loop
runs over one: `for x in 0..3` uses the iterator of a range, and `for x in
&v` the iterator that `v.iter()` returns.

Iterators have methods that build new iterators from old ones. Each step
says what is done, rather than how to loop:

```xero
// iterators.xr
fn main() {
    let squares: Vec<i32> = (1..=5).map(|x| x * x).collect()
    println(squares.len())
    println(squares[4])

    let even_sum = (1..=10).filter(|x| *x % 2 == 0).sum()
    println(even_sum)

    let words = ["apple", "fig", "banana", "kiwi"]
    for (i, w) in words.iter().enumerate() {
        if w.len() > 3 {
            println("{}: {}", i, w)
        }
    }
    let total_length = words.iter().map(|w| w.len()).fold(0usize, |acc, n| acc + n)
    println(total_length)
    println("{}", words.iter().find(|w| w.starts_with("b")))
    println(words.iter().any(|w| w.len() == 3))
    println("{}", (1..4).zip(10..13).map(|pair| pair.0 * pair.1).max())
}
```

```text
5
25
30
0: apple
2: banana
3: kiwi
18
Some(banana)
true
Some(36)
```

The most useful methods:

| Method | Gives |
|---|---|
| `map(f)` | each item transformed by `f` |
| `filter(f)` | only the items for which `f` returns `true` |
| `enumerate()` | `(index, item)` pairs |
| `zip(other)` | pairs of items from two iterators |
| `take(n)`, `skip(n)`, `chain(other)` | the first `n`, all but the first `n`, one after the other |
| `collect()` | a `Vec` of the items |
| `sum()`, `count()`, `min()`, `max()`, `last()` | one value from all the items |
| `fold(init, f)` | a value built item by item: `f(f(init, a), b)`... |
| `any(f)`, `all(f)`, `find(f)`, `position(f)` | stop at the first item that answers the question |

Iterators are *lazy*: `map` and `filter` do nothing on their own, they only
describe the work. It happens when something asks for the items, such as a
`for` loop, `collect` or `sum`. A chain of iterator methods compiles to the
same loop you would write by hand.

Mind the references. `words.iter()` yields references to the elements
(`&&str` here, since the elements are `&str`s), and `filter`, `find`, `any`
and `position` pass their closure a reference to each item. Methods such as
`len()` see through references, but comparisons and arithmetic do not, so a
test on numbers needs a `*` for each reference: `(1..=10).filter(|x| *x % 2
== 0)` above, `v.iter().any(|x| **x > 2)` for a `Vec<i32>` `v`.

### Your own iterators

Any type can be an iterator by implementing the `Iterator` trait: say what
type of item it produces, and how to get the next one (`None` at the end):

```xero
// countdown.xr
struct Countdown {
    n: i32
}

impl Iterator for Countdown {
    type Item = i32

    fn next(&mut self) -> Option<i32> {
        if self.n == 0 {
            return None
        }
        self.n -= 1
        Some(self.n + 1)
    }
}

fn main() {
    for x in (Countdown { n: 3 }) {
        println(x)
    }
    let total = Countdown { n: 100 }.sum()
    println(total)
}
```

```text
3
2
1
5050
```

All the methods above come with it. (The parentheses around
`Countdown { n: 3 }` are needed in the head of a `for`, an `if` or a
`while`, where a `{` would otherwise start the body.)

Next: [Concurrency](11-concurrency.md).
