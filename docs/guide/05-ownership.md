# 5. Ownership, moves and borrowing

This chapter is the most important one in the guide. It explains how Xero
manages memory, which is also how it prevents a whole family of bugs. The
rules are few, and the compiler enforces them, so you will learn them partly
by reading its error messages. This chapter shows you the common ones.

## The problem

A program allocates memory for its data (a string, a list, a buffer) and must
give it back when the data is no longer needed. Languages solve this in one
of two ways.

* **By hand**, as in C: you call `free`. Forget it and the program leaks
  memory. Call it twice, or use the data after freeing it, and the program
  may crash, or worse, silently corrupt other data. Most security holes in C
  programs are bugs of this kind.
* **With a garbage collector**, as in Java, Go, Python or JavaScript: a part
  of the runtime finds data that is no longer reachable and frees it. This
  is safe, but it costs memory and CPU time, it runs when it decides to, and
  it only manages memory: files, sockets and locks still have to be closed by
  hand.

Xero takes a third way. The compiler keeps track of who is responsible for
each value, and inserts the code that destroys it, at a point that is known
at compile time. There is no garbage collector, and no `free` to forget.

## Rule 1: every value has one owner

The *owner* of a value is the variable (or the field, or the list element)
that holds it. When the owner goes out of scope, the value is destroyed.

A type can run code when one of its values is destroyed, with a `drop`
block. This makes destruction visible:

```xero
// scopes.xr
struct Noisy {
    name: &str
}

impl Noisy {
    drop {
        println("drop {}", self.name)
    }
}

fn main() {
    let a = Noisy { name: "a" }
    let b = Noisy { name: "b" }
    {
        let c = Noisy { name: "c" }
        println("the inner block ends")
    }
    println("main ends")
}
```

```text
the inner block ends
drop c
main ends
drop b
drop a
```

`c` is destroyed at the end of the block that declared it, and `a` and `b`
at the end of `main`, in the reverse order of their declaration. This is
deterministic: it happens at the same point every time, and you can tell
where by reading the code.

You will rarely write `drop` blocks for memory, because the standard types
already free their memory when they are destroyed: a `String` frees its
text, a `Vec` its elements. Where `drop` blocks shine is other resources: a
`File` closes itself, a lock is released, a socket is closed, all at a
predictable point and without any code at the call site.

## Rule 2: assigning or passing a value moves it

What happens if two variables hold the same string? If both were owners,
the string would be freed twice. So in Xero, assigning a value to another
variable, or passing it to a function, **moves** it: the new variable
becomes the owner, and the old one can no longer be used.

```xero
// moved.xr
fn main() {
    let name = String.from("Ada")
    let other = name
    println(name)
}
```

```console
$ xeroc check moved.xr
error: use of moved value `name`
  --> moved.xr:5:13
  |
5 |     println(name)
  |             ^^^^
note: value moved here
  --> moved.xr:4:17
  |
4 |     let other = name
  |                 ^^^^
note: `name` has type `String`, which is moved rather than copied
  --> moved.xr:3:9
  |
3 |     let name = String.from("Ada")
  |         ^^^^
help: to keep using `name`, borrow it where it is moved (`&name`), if that accepts a reference, or move a copy: `name.clone()`

error: could not compile due to 1 previous error
```

The compiler reports the use of `name`, points at where it was moved away,
and suggests the two usual ways out, which the rest of this chapter
explains. Calling a function moves the arguments into it in the same way:

```xero
// moved_call.xr
fn shout(text: String) -> String {
    text.to_upper()
}

fn main() {
    let name = String.from("Ada")
    let loud = shout(name)
    println(loud)
    println(name)
}
```

```console
$ xeroc check moved_call.xr
error: use of moved value `name`
  --> moved_call.xr:10:13
   |
10 |     println(name)
   |             ^^^^
note: value moved here
  --> moved_call.xr:8:22
  |
8 |     let loud = shout(name)
  |                      ^^^^
note: `name` has type `String`, which is moved rather than copied
  --> moved_call.xr:7:9
  |
7 |     let name = String.from("Ada")
  |         ^^^^
help: to keep using `name`, borrow it where it is moved (`&name`), if that accepts a reference, or move a copy: `name.clone()`

error: could not compile due to 1 previous error
```

`shout` owns `text` now, and destroys it when it returns. If the caller still
needs the string, either `shout` should not take it over (that is
*borrowing*, below), or the caller can pass a copy with `name.clone()`.

You can make a move stand out with `move`: `let other = move name` does
exactly what `let other = name` does, but reads as what it is. (`move` on a
number or another copy type, described next, is an error: it would copy,
not move.)

### Copy types

Numbers, `bool`, and tuples and arrays of them, are not moved but
**copied**. Copying them is as cheap as moving them, and a copy does not own
anything that must be freed, so there is nothing to protect:

```xero
// copied.xr
fn double(n: i32) -> i32 {
    n * 2
}

fn main() {
    let a = 21
    let b = a
    println(double(a) + b)
}
```

```text
63
```

Your own structs and enums are moved, unless you declare them with `copy`.
A `copy struct` may contain only copy types:

```xero
// copy_struct.xr
copy struct Vec2 {
    x: f64
    y: f64
}

fn length_squared(v: Vec2) -> f64 {
    v.x * v.x + v.y * v.y
}

fn main() {
    let v = Vec2 { x: 3.0, y: 4.0 }
    println(length_squared(v))
    println(length_squared(v))      // still usable: it was copied
}
```

```text
25.0
25.0
```

### Moves depend on the path through the program

The compiler follows the control flow. A value moved in one branch of an
`if` counts as possibly moved after it, and a value moved inside a loop
would be moved again on the next round:

```xero
// moved_loop.xr
fn keep(s: String) {}

fn main() {
    let s = String.from("hello")
    for i in 0..3 {
        keep(s)
    }
}
```

```console
$ xeroc check moved_loop.xr
error: use of moved value `s`
  --> moved_loop.xr:7:14
  |
7 |         keep(s)
  |              ^
note: value moved here, in an earlier iteration of the loop
  --> moved_loop.xr:7:14
  |
7 |         keep(s)
  |              ^
note: `s` has type `String`, which is moved rather than copied
  --> moved_loop.xr:5:9
  |
5 |     let s = String.from("hello")
  |         ^
help: to keep using `s`, borrow it where it is moved (`&s`), if that accepts a reference, or move a copy: `s.clone()`

error: could not compile due to 1 previous error
```

Here the note points at the same place as the error: the move in the first
round of the loop makes the second round invalid.

## Rule 3: borrowing

Moving values in and out of every function would be tiresome. Most of the
time a function only needs to look at a value, or change it in place. For
that, it **borrows** it, through a *reference*:

* `&value` is a **shared** reference: it lets you read the value.
* `&mut value` is an **exclusive** reference: it lets you change it.

The owner keeps the value; the reference just gives temporary access.

```xero
// borrow.xr
fn count_vowels(text: &String) -> usize {
    let mut n: usize = 0
    for b in text.bytes() {
        if b == 'a' || b == 'e' || b == 'i' || b == 'o' || b == 'u' {
            n += 1
        }
    }
    n
}

fn add_suffix(text: &mut String) {
    text.push_str("-ish")
}

fn main() {
    let mut word = String.from("green")
    println(count_vowels(&word))
    add_suffix(&mut word)
    println(word)
    println(count_vowels(&word))
}
```

```text
2
green-ish
3
```

You can see at the call site what a function may do: `count_vowels(&word)`
only reads `word`, `add_suffix(&mut word)` may change it, and a call without
`&` takes it over. Method calls borrow automatically: `word.push_str("!")`
borrows `word` exclusively for the call, because `push_str` takes
`&mut self`.

`println`, `print` and `format` are exceptions: they always borrow what they
print, so `println(word)` leaves `word` usable.

## The borrowing rules

A reference must never outlive what it points to, and must never see the
value change under its feet unexpectedly. The compiler enforces this with
two rules:

1. **Shared or exclusive.** At any time, a value may have either any number
   of shared references, or one exclusive reference, but not both. While it
   is borrowed, the value cannot be changed or moved (except through the
   exclusive reference).
2. **No dangling references.** A reference cannot outlive the value it
   refers to.

A borrow lasts from where the reference is created to where it is last
used, not to the end of the block.

Why does rule 1 matter? Here is a bug that it prevents:

```xero
// invalidated.xr
fn main() {
    let mut names: Vec<String> = Vec.new()
    names.push(String.from("Ada"))
    let first = &names[0]
    names.push(String.from("Grace"))
    println(first)
}
```

```console
$ xeroc check invalidated.xr
error: cannot mutably borrow `names` because it is borrowed
  --> invalidated.xr:6:5
  |
6 |     names.push(String.from("Grace"))
  |     ^^^^^
note: borrow of `names` created here
  --> invalidated.xr:5:18
  |
5 |     let first = &names[0]
  |                  ^^^^^^^^
note: the borrow is used later here, through `first`
  --> invalidated.xr:7:13
  |
7 |     println(first)
  |             ^^^^^

error: could not compile due to 1 previous error
```

`first` points into the list's memory. Pushing may need more room, and then
the list moves its elements to a bigger block of memory and frees the old
one: `first` would point to freed memory. In C++ this is a crash waiting to
happen (an "iterator invalidation" bug); in Java the list cannot be shared
with code that changes it without careful conventions. Xero rejects the
program.

Because a borrow ends at its last use, it is enough to finish with `first`
before changing the list:

```xero
// invalidated_fixed.xr
fn main() {
    let mut names: Vec<String> = Vec.new()
    names.push(String.from("Ada"))
    let first = &names[0]
    println(first)                      // the last use of `first`
    names.push(String.from("Grace"))
    println(names.len())
}
```

```text
Ada
2
```

Two exclusive references to the same value are rejected too. Each of them
could change the value, so neither could rely on what it sees:

```xero
// two_mut.xr
fn main() {
    let mut text = String.from("hi")
    let a = &mut text
    let b = &mut text
    a.push_str("!")
    b.push_str("?")
}
```

```console
$ xeroc check two_mut.xr
error: cannot mutably borrow `text` because it is mutably borrowed
  --> two_mut.xr:5:13
  |
5 |     let b = &mut text
  |             ^^^^^^^^^
note: mutable borrow of `text` created here
  --> two_mut.xr:4:13
  |
4 |     let a = &mut text
  |             ^^^^^^^^^
note: the mutable borrow is used later here, through `a`
  --> two_mut.xr:6:5
  |
6 |     a.push_str("!")
  |     ^^^^^^^^^^^^^^^

error: could not compile due to 1 previous error
```

The same rules apply between threads, where they rule out data races
(chapter 11).

### No dangling references

A function cannot return a reference to one of its own local variables,
because the variable is destroyed when the function returns:

```xero
// dangling.xr
fn make_greeting(name: &str) -> &str {
    let text = format("Hello, {}!", name)
    text.as_str()
}

fn main() {
    println(make_greeting("Ada"))
}
```

```console
$ xeroc check dangling.xr
error: function returns a reference to `text`, which is destroyed when the function returns
  --> dangling.xr:4:5
  |
4 |     text.as_str()
  |     ^^^^^^^^^^^^^
note: `text` is a local variable of this function
  --> dangling.xr:3:9
  |
3 |     let text = format("Hello, {}!", name)
  |         ^^^^
help: return an owned `String` instead of a `&str`

error: could not compile due to 1 previous error
```

As the help line says, the fix is to return the `String` itself, moving it to the caller:
`fn make_greeting(name: &str) -> String { format("Hello, {}!", name) }`.

A function *can* return a reference that it received, or a part of one. The
compiler works out from the function's body which arguments the result
borrows, so there is nothing to annotate:

```xero
// longer.xr
fn longer(a: &str, b: &str) -> &str {
    if a.len() >= b.len() { a } else { b }
}

fn main() {
    let first = String.from("apple")
    let second = String.from("banana")
    let result = longer(first.as_str(), second.as_str())
    println(result)
}
```

```text
banana
```

`result` borrows both `first` and `second`, so both must stay alive, and
unchanged, as long as `result` is used. If `second` lived in an inner block
that ended before the last use of `result`, the compiler would say that
`second` does not live long enough.

### Moving out of a borrowed value

A reference only gives access, not ownership, so you cannot move a value out
through it:

```xero
// move_out.xr
fn first_name(names: &Vec<String>) -> String {
    names[0]
}

fn main() {
    let mut names: Vec<String> = Vec.new()
    names.push(String.from("Ada"))
    println(first_name(&names))
}
```

```console
$ xeroc check move_out.xr
error: cannot move a `String` out of a reference
  --> move_out.xr:3:5
  |
3 |     names[0]
  |     ^^^^^^^^
help: borrow it with `&`, or copy it with `.clone()`

error: could not compile due to 1 previous error
```

Either return a reference (`fn first_name(names: &Vec<String>) -> &String {
&names[0] }`), or return a copy of the string with `names[0].clone()`.

## Changing what you own

Assigning a new value to a variable destroys the old value first, and
`drop x` destroys `x` right away:

```xero
// drop.xr
struct Noisy {
    name: &str
}

impl Noisy {
    drop {
        println("drop {}", self.name)
    }
}

fn main() {
    let mut current = Noisy { name: "first" }
    current = Noisy { name: "second" }
    let early = Noisy { name: "early" }
    drop early
    println("main ends")
}
```

```text
drop first
drop early
main ends
drop second
```

## Summary

| You write | What happens |
|---|---|
| `let b = a`, `f(a)` | `a` is moved (or copied, for a copy type); a moved `a` cannot be used again |
| `f(&a)` | `f` borrows `a` to read it; many shared borrows may exist at once |
| `f(&mut a)` | `f` borrows `a` exclusively, and may change it; `a` must be `let mut` |
| `a.clone()` | an independent copy of `a` |
| end of scope, `drop a` | `a` is destroyed: its `drop` block runs, then its fields are destroyed |

All of this is checked at compile time and costs nothing at run time: a
reference is a plain pointer, a move is a copy of a few bytes, and the
destruction code is what you would have written by hand.

When the compiler rejects a program, the error names the variable and points
at the conflicting use; notes point at the earlier borrow or move and at
where it is still needed, and a `help:` line often says what to change. The
usual fixes are:

* use a value before giving it away, or give away a `clone()`;
* pass `&x` instead of `x` when the function only needs to look;
* finish with a reference before changing the value it points into;
* return owned values (`String`, `Vec`) instead of references to locals.

Next: [Errors](06-errors.md).
