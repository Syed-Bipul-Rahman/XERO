<img src="assets/xero-mark.png" alt="Xero" width="64" align="right">

# The Xero Language Reference (v0.11)

This document describes the language as implemented by `xeroc` 0.11. Features
that are reserved but not implemented yet are marked **(reserved)**. It is a
reference, written to be complete rather than to be read in order; to learn
the language step by step, start with the guide, [Learn Xero](guide/README.md).

## 1. Lexical structure

* Source files are UTF-8 and use the `.xr` extension.
* Comments: `// line` and `/* block */`. Block comments nest.
* **Statements end at a newline** or a `;`. Inside `(...)` and `[...]`, newlines
  are ignored. A line may continue after a binary operator, and a method chain
  may continue on the next line if that line starts with `.`. A line that
  starts with any other operator begins a new statement, so put the operator
  at the end of the line you continue:

  ```xero
  let c = a -
      2           // not `let c = a` and then `- 2`, which is an error
  ```
* Identifiers: `[A-Za-z_][A-Za-z0-9_]*`. `_` alone is the wildcard.
* Integer literals: `42`, `1_000_000`, `0xFF`, `0b1010`, `0o777`, with an
  optional type suffix such as `10u8`, `3i64` or `7usize`.
* Float literals: `1.5`, `2e10`, `1.0f32`.
* Character literals `'a'`, `'\n'` and `'\xff'` are bytes (`u8`): any ASCII
  character or escape, including `\x80`-`\xFF`. This is permanent: there is
  no `char` type, and a future Unicode character type would get its own
  literal syntax.
* String literals `"..."` have type `&str`, which is always valid UTF-8.
  Escapes: `\n \t \r \0 \\ \" \' \xNN`, where `\xNN` is at most `\x7F`
  (other characters are written as themselves; raw bytes belong in a `[u8]`).
  A literal may span lines, and each line break in it is `\n`, whatever line
  endings the file uses. Every literal is also stored with a trailing NUL that
  `.len()` does not count, so `"text" as *u8` is a valid C string.
* Slicing a `&str` (`&s[a..b]`) checks at run time that both ends are on
  character boundaries; slicing inside a multi-byte character panics.
* Reserved punctuation: `#` (for attributes, `#[...]`, in a future version),
  `@` and `?` have no meaning (errors are passed on with `try`, not `?`), and
  `~` is not an operator (`!` is both logical and bitwise not).

### Keywords

| Group | Keywords |
|---|---|
| Modules | `module` `import` `export` `pub` |
| Bindings | `let` `mut` `const` `static` |
| Functions | `fn` `return` |
| Control flow | `if` `else` `match` `for` `while` `loop` `break` `continue` |
| Types | `struct` `enum` `trait` `impl` `type` `where` `extends` `dyn` |
| Ownership | `move` `copy` `drop` `unsafe` |
| Concurrency | `spawn` `async` `await` (postfix: `future.await`) |
| Errors | `try` `catch` `throw` |
| Literals | `true` `false` |
| Misc | `as` `in` `is` `self` `Self` |
| Reserved | `extern` `yield` `macro` `union` (for future versions; not usable as names) |

Xero deliberately has no `class`, `new`, `null`, `implements`, `go` or
`chan` (`extends` is only for supertraits: `trait Solid extends Shape`). `struct`, `trait` and `impl` cover composition.
Concurrency is `spawn { ... }` plus library types such as `Channel<T>` and `Mutex<T>` (section 11),
and `async fn`, `async { ... }` and `.await` (section 12).

## 2. Items

```xero
module app.server              // optional; names this module

import std.math                // binds `math`; use as `math.sqrt(2.0)`
import std.vec.{Vec}           // binds selected items directly
import net.http as web         // binds `web`

pub fn visible_to_importers() {}
fn private_to_this_module() {}

export fn c_symbol(x: i32) -> i32 { x }       // C ABI, unmangled symbol name
unsafe fn puts(s: *u8) -> i32                 // foreign (C) function: no body

const MAX: usize = 1024                       // compile-time constant
static BANNER: &str = "xero"                  // immutable global
static mut COUNTER: u64 = 0                   // mutable global: access needs `unsafe`
type Pair<T> = (T, T)                         // type alias
```

### Modules

Each file is a module. `import a.b` loads `a/b.xr` relative to the directory of
the root file, and `import std.x` loads a module of the standard library. A
file may start with `module a.b`, which must then match the path it is
imported by within its own project or package: a library's `src/util.xr` is
`module util`, also when another project imports it as `lib.util`. Items
are private by default, and `pub` exports them. A name is looked up among the local
variables first, then the module's items and imports, then the prelude:
a local `helper` hides a module `helper` (`helper.f()` is then a method
call on the variable). Struct fields are private to
their module unless they are marked `pub`.

The **prelude** is imported everywhere. It provides `Option`, `Some`, `None`,
`Result`, `Ok`, `Err`, `Display`, `print`, `println`, `eprint`, `eprintln`,
`format`, `panic`, `assert`, `assert_eq`, `assert_ne`, the operator and
iterator traits, `Vec`, `String`, `Box`, `HashMap`, `HashSet`, `TreeMap` and
`VecDeque` (section 10).

## 3. Types

| Type | Description |
|---|---|
| `i8 i16 i32 i64 isize` | signed integers |
| `u8 u16 u32 u64 usize` | unsigned integers |
| `f32 f64` | IEEE floats |
| `bool` | `true` / `false` |
| `()` | unit |
| `!` | never (the type of `return`, `break`, `panic(..)`) |
| `(A, B, ...)` | tuples; fields `t.0`, `t.1` |
| `[T; N]` | fixed-size arrays, stored inline |
| `&T`, `&mut T` | shared and exclusive references (never null, never dangling) |
| `&[T]`, `&mut [T]` | slices (pointer + length) |
| `&str` | string slice (UTF-8 bytes + length) |
| `*T` | raw pointer (dereferencing requires `unsafe`) |
| `fn(A, B) -> R` | function pointer: a named function or a closure without captures |
| `struct`, `enum` | user-defined types |

There is **no null**. An optional value is an `Option<T>`.

### Structs

```xero
struct User {
    name: String
    pub age: u32
}

let u = User { name: String.from("Bipul"), age: 25 }
```

A struct is always built with its field names (`User(...)` is an error), so
reordering a struct's fields never breaks the code that builds it.

Struct layout follows the C layout rules, so a struct can be shared with C as-is.

Fields can be references. A struct holding a reference borrows what it points
to, and the borrow checker keeps that borrow alive for as long as the struct
is used, with no lifetime annotations:

```xero
struct Parser {
    input: &str
    pos: usize
}

impl Parser {
    fn word(&mut self) -> &str { ... }   // returns part of `input`
}

let text = String.from("the quick fox")
let mut p = Parser { input: text.as_str(), pos: 0 }
let w = p.word()      // borrows `text`, not `p`: `p` stays usable
// text.clear()       // error: `text` is borrowed while `p` or `w` is in use
```

### Enums

```xero
enum Shape {
    Circle(f64)
    Rect(f64, f64)
    Empty
}

copy enum Color { Red, Green = 5, Blue }    // explicit discriminants allowed

let s = Shape.Circle(1.0)
let c = Color.Blue as i32                     // 6
```

An enum is a tagged union, and the tag uses the smallest integer type that fits.

### Copy and move types

Primitives, shared references, raw pointers, and arrays and tuples of copy
types are **copied**. Everything else is **moved**. Declare a struct or enum with
`copy struct` or `copy enum` to make it copyable. A generic copy type such as
`Option<T>` is copyable only when its fields are. A `copy` type cannot have a
`drop` block.

`Copy` is also a trait, for bounds: `fn twice<T: Copy>(x: T) -> (T, T)`. The
compiler implements it for exactly the copy types; it cannot be implemented by
hand. `Clone` makes an independent copy of a value with `v.clone()`. Every copy
type has it, and so do `String`, `Vec<T>`, `Box<T>`, `Option<T>`, `Result`,
tuples, `HashMap`, `HashSet` and `VecDeque` when their contents do. Implement it
for your own move types:

```xero
impl Clone for Account {
    fn clone(&self) -> Account { Account { name: self.name.clone(), balance: self.balance } }
}
```

### Layout

Structs, tuples and arrays are laid out like C's. An enum is a tag followed by
room for its largest variant, except that `Option<&T>`, `Option<Box<T>>`,
`Option<fn(...)>` (and any two-variant enum of that shape) are a single pointer,
with null meaning `None`.

## 4. Ownership and borrowing

Xero's safety model checks everything at compile time and adds nothing at run time.

1. **Every value has one owner.** Assigning or passing a move-type value moves
   it, and the source can no longer be used. `move x` spells the move out; it
   is an error on a copy type, which would be copied (outside generic code).
2. **Values are destroyed deterministically.** When the owner goes out of scope,
   the value's `drop` block runs, and then its fields are dropped. Locals are
   dropped in reverse declaration order.
3. **Borrowing**: `&x` creates a shared reference and `&mut x` creates an
   exclusive one. While a `&mut` borrow is live,
   nothing else may use the value. While a `&` borrow is live, the value may not
   be mutated or moved. A borrow lasts until the last use of the reference.
4. **No dangling references.** A reference can't outlive its referent. A
   function can return a reference only if it is derived from a reference
   parameter.
5. **Mutation must be visible**: you can mutate a value only through a `let mut`
   binding or a `&mut` reference.
6. **Fields move one at a time.** Moving a field out of a local struct or tuple
   (`take(out.stdout)`) leaves its other fields usable; they are destroyed with
   it at the end of its scope. The moved field, and the value as a whole, can't
   be used again until the field is assigned a new value
   (`out.stdout = String.new()`); a struct with a `drop` block can't have
   fields moved out.
   This works in `async fn`s too, across `.await`s; a future dropped while
   suspended destroys only the fields still in place.

```xero
struct Resource { id: i32 }

impl Resource {
    drop {
        println("released")         // `self` is `&mut Self` here
    }
}

fn take(r: Resource) {}             // takes ownership
fn look(r: &Resource) {}            // borrows
fn edit(r: &mut Resource) {}        // borrows exclusively

let mut r = Resource { id: 1 }
look(&r)
edit(&mut r)
take(r)                             // moved; `r` is gone
// look(&r)                         // error: use of moved value `r`
```

The rules in detail:

* **Moves in branches and loops** are tracked through control flow. A value
  moved in one branch counts as possibly moved afterwards, and a value moved
  inside a loop is an error on the next iteration. The compiler inserts a
  one-bit drop flag only where ownership depends on control flow, and LLVM
  removes most of them.
* **Moving a field out** (`let n = holder.name`) moves only that field (rule
  6). The other fields stay usable and are dropped at the end of the scope;
  the struct as a whole can't be used again. You can't move a field out of a
  type that has a `drop` block.
* **Two-phase borrows**: `v.push(v.len())` is allowed. The receiver's `&mut`
  borrow only becomes active when the call starts.
* `drop x` destroys `x` immediately. A type's destructor is its `drop { }`
  block; there is no `Drop` trait, and `drop` is not a function.
* Assigning to a variable that owns a value drops the old value first.
* **References in values**: a struct, enum, closure or container that holds
  references (`Parser { input: &str }`, `Vec<&str>`, `Option<&T>`) keeps
  their borrows alive when it is moved, returned or stored. Passing such a
  value by `&mut` along with other borrows (`names.push(s.as_str())`) makes it
  hold those borrows too.
* **What a returned reference borrows** is worked out from the function body,
  so no lifetime annotations are needed. `fn field(&self) -> &T { &self.f }`
  keeps the receiver borrowed; `fn word(&mut self) -> &str` that returns part
  of `self.input` keeps only the text borrowed.
* A reference to a local can never be stored behind a reference
  (`self.r = &local`), because that memory may outlive the local.

### Data-race freedom

Safe code can't share mutable state: `&mut` is exclusive, and every access to
a `static mut` requires `unsafe`. The same rules apply across threads, so a
data race is a compile error (section 11).

* A value whose destructor can read what it borrows (a thread handle, a
  struct with a `drop` block holding references) keeps those borrows until
  it is destroyed, and must be destroyed before the data it borrows.

### Send and Sync

What a thread takes must be safe to use there. A value is `Send` when it can
move to another thread, and `Sync` when threads can use it through shared
references at once (`&T` is `Send` exactly when `T` is `Sync`; `&mut T` when
`T` is `Send`). The compiler decides both from a type's parts: numbers,
`bool`, `str`, and structs, enums, tuples, arrays and closures made of `Send`
(`Sync`) parts are `Send` (`Sync`). Raw pointers and plain `dyn` objects
are neither, since the compiler cannot see what they reach.

`spawn` (and `thread.start`) requires what the block uses, and what it
returns, to be `Send`; a generic function can require it too (`T: Send`).
The standard library's own types built on raw pointers state their thread
safety: `Vec`, `Box`, `String` and the collections are `Send` when their
elements are, and `Sync` when their elements are. `Mutex<T>` and
`Channel<T>` are `Send` and `Sync` when `T` is `Send`: they hand the value
to one thread at a time. `Atomic<T>` is as thread-safe as the `T` it holds
(the integers it is meant for are). A `MutexGuard` is never `Send`: the
thread that locked must unlock. A thread handle can be moved to another
thread and joined there.

A future (from an `async fn` or an `async` block) is `Send` (`Sync`) when
everything it holds is: its arguments (or what the block uses) and every
value it keeps across an `.await`, that is, each local still alive at a
suspension point. A value moved away, dropped (`drop x`) or whose block ended
before the `.await` is not kept:

```xero
async fn bump(m: &Mutex<i32>) -> i32 {
    let v = {
        let g = m.lock()              // a `MutexGuard`, which is not `Send`
        *g.get() + 1
    }                                 // unlocked here, before the `.await`
    task.yield_now().await
    v
}

let f = bump(&counter)
spawn move { task.block_on(f) }       // fine: the guard is not kept
```

Holding the guard across the `.await` instead makes `spawn` an error that
names it: "the future keeps `g` (type `MutexGuard<i32>`) across an `.await`".

A plain `dyn Trait` object is neither `Send` nor `Sync`: it may hold any
type. `dyn Trait + Send` (and `+ Sync`, or both) holds only values that are,
which the conversion into it checks, and is `Send` (`Sync`) itself:

```xero
type Job = Box<dyn FnOnce() + Send>

let jobs: Channel<Job> = Channel.new()
let worker = spawn {
    while jobs.recv() is Some(job) { job() }
}
jobs.send(Box.new(move || println(name)))   // `name` must be `Send`
```

A `dyn Trait + Send` converts to a plain `dyn Trait` (it promises more).

A type of your own built on raw pointers that you have made thread-safe says
so with `unsafe impl`, the one place the compiler trusts you instead:

```xero
struct Counter {
    p: *i64    // only touched through atomic operations
}

unsafe impl Send for Counter {}
unsafe impl Sync for Counter {}
```

Without it, `spawn { counter.bump() }` is an error that names the variable
and the raw pointer field that make it unsafe.

## 5. Functions and methods

```xero
fn add(a: i32, b: i32) -> i32 {
    a + b                           // last expression is the result
}

impl User {
    fn new(name: &str) -> User { ... }        // associated function: User.new("x")
    fn name(&self) -> &str { ... }            // shared borrow of the receiver
    fn rename(&mut self, n: &str) { ... }     // exclusive borrow
    fn into_name(self) -> String { ... }      // takes ownership
}

impl i32 {                                    // extension methods on any type
    fn squared(self) -> i32 { self * self }
}
```

Method calls borrow or dereference the receiver automatically (`u.rename("y")`
borrows `u` mutably). All calls are statically dispatched.

An `impl` for a type of another module, or for a built-in type, adds
**extension methods**. They can be called only in the module that defines
them and in the modules that import it, and they cannot replace a method the
type already has (or one another module adds under the same name).

### Closures

```xero
let k = 10
let scale = |x: i32| x * k              // captures `k` by reference
let mut total = 0
let mut add = |x: i32| total += x       // mutates a capture: an FnMut closure
let name = String.from("xero")
let greet = move || println(&name)      // `move` takes ownership of captures

fn apply<F: Fn(i32) -> i32>(f: F, x: i32) -> i32 { f(x) }
apply(|x| x + 1, 5)                     // parameter types come from the bound

fn twice(f: fn(i32) -> i32, x: i32) -> i32 { f(f(x)) }
twice(double, 3)                        // named functions are values
twice(|x| x - 1, 3)                     // so are closures without captures
```

* Each closure has its own type, a struct holding its captures, plus a
  generated function. A parameter `F: Fn(A) -> R` (or `FnMut`) is
  monomorphized per closure, so calls are direct and usually inlined: no
  allocation and no dynamic dispatch.
* Captures are by reference, or by `&mut` when the body mutates them, which
  makes the closure `FnMut`. Calling an `FnMut` closure needs a `let mut`
  binding. `move` closures own their captures, and the borrow checker treats
  captures like any other borrow.
* Parameter types are inferred from an `Fn(...)` bound or a `fn(...)`
  parameter; otherwise annotate them (`|x: i32|`). A closure that uses
  `return` needs a return type: `|x: i32| -> i32 { ... }`.
* `fn(A) -> R` values are plain function pointers, compatible with C callbacks.
  Only closures without captures convert to them.
* A generic function used as a value takes its type arguments explicitly
  (`let f = max<i64>`) or from the function type expected there
  (`let f: fn(i64, i64) -> i64 = max`, or a `fn(...)` parameter).
* A field holding a closure is called like a method: `self.on_click(x)`.

## 6. Traits and generics

```xero
trait Shape {
    fn area(&self) -> f64
    fn describe(&self) { println(self.area()) }   // default method
}

trait Solid extends Shape {                         // supertraits
    fn volume(&self) -> f64
}

impl Shape for Circle { fn area(&self) -> f64 { ... } }

fn total<T: Shape>(items: &[T]) -> f64 { ... }
fn show<T>(x: T) where T: Shape + Display { ... }

struct Stack<T> { items: Vec<T> }
impl<T> Stack<T> { ... }
impl<T: Display> Display for Stack<T> { ... }
```

* Generics are **monomorphized**: each instantiation compiles to specialized
  machine code, so a generic costs nothing at run time.
* Generic bodies are checked **per instantiation**, like templates. A generic
  function can use any operation that its concrete type arguments support, for
  example `math.max<T>` works with any ordered numeric type. Trait bounds are
  checked at each call site.
* Type arguments are inferred from the arguments and the expected type, or
  given explicitly: `size_of<u64>()`, `Vec<i32>.new()`, `mem.alloc<T>(n)`.
  In an expression, `name<...>` is read as type arguments when what is
  between `<` and `>` parses as types and the next token is `(`, `.`, `{`,
  `,`, `)`, `]`, `}`, `;` or the end of the line (so `let f = double<i64>`
  is a generic function as a value); otherwise `<` is a comparison. Since
  comparisons cannot be chained, the one ambiguous case is
  `f(a < b, c > (d))` inside an argument list or array, where a name in
  the brackets looks like a value (lowercase, not a primitive type): that is
  an error asking for parentheses around the comparisons.
* Two implementations of the same trait for the same type are rejected.

### Generic traits and associated types

```xero
trait Convert<T> {
    fn convert(&self) -> T
}
impl Convert<f64> for i64 { fn convert(&self) -> f64 { *self as f64 } }
impl Convert<bool> for i64 { fn convert(&self) -> bool { *self != 0 } }

trait Container {
    type Item                          // an associated type
    fn first(&self) -> Option<Self.Item>
}
impl Container for Stack<i32> {
    type Item = i32
    fn first(&self) -> Option<i32> { ... }
}

fn largest<C: Container>(c: &C) -> C.Item { ... }

trait Zero {
    fn zero() -> Self                  // a static function: `T.zero()`
}
```

* Traits take generic parameters, which may have defaults (`trait Mul<Rhs =
  Self>`). A type can implement a generic trait several times with different
  arguments; a call picks the implementation by its argument or expected result
  types.
* An associated type is declared with `type Name` (optionally `type Name =
  Default`) and written `T.Name` or `Self.Name`.
* Trait functions without `self` are called on the type: `T.zero()`,
  `Self.type_name()`.

### Associated constants

```xero
impl Point {
    pub const ORIGIN: Point = Point { x: 0, y: 0 }
}

trait Bounded {
    const MIN: Self
    const NAME: &str = "a bounded type"     // a default
}
impl Bounded for u8 {
    const MIN: u8 = 0
}

fn lowest<T: Bounded>() -> T { T.MIN }

println(Point.ORIGIN.x)
println(i32.MAX)                            // also MIN and BITS on every integer type
```

An associated constant can have any type, structs included, and is written
`Type.NAME`, `Self.NAME` or `T.NAME` for a generic parameter.

Integer associated constants can be array lengths, in types and in
`[value; count]`, like module-level constants:

```xero
struct Buf {
    data: [u8; Buf.SIZE]
}
impl Buf {
    const SIZE: usize = 64
    fn halves() -> [[u8; Self.SIZE / 2]; 2] { [[0; Self.SIZE / 2]; 2] }
}
```

Inside a generic function's body, `T.N` works too (the body is checked for
each concrete `T`), but not in its signature: there is no generic array
length, so `fn f<T: HasN>() -> [u8; T.N]` is an error.

### Functions returning closures and iterators

`impl Trait` as a return type hides the concrete type, which is still known
to the compiler (no allocation, no dynamic dispatch):

```xero
fn adder(n: i32) -> impl Fn(i32) -> i32 {
    move |x| x + n
}

fn evens(limit: i32) -> impl Iterator {
    (0..limit).filter(|x| *x % 2 == 0)
}
```

The returned value must satisfy the bounds, and `return` is not used in such a
function (the body's final expression is the result).

### Trait objects

`dyn Trait` is a value of some type that implements `Trait`, chosen at run
time. It lives behind a pointer: `&dyn Shape`, `&mut dyn Shape` or
`Box<dyn Shape>`. A reference or box to a concrete type converts to one
automatically, and method calls go through a vtable (one per type and trait).

```xero
let mut shapes: Vec<Box<dyn Shape>> = Vec.new()
shapes.push(Box.new(Circle { r: 1.0 }))
shapes.push(Box.new(Rect { w: 2.0, h: 3.0 }))
for s in &shapes {
    println(s.area())          // dynamic dispatch
}                              // each box runs its value's destructor
```

A trait can be used as `dyn` when its methods take `&self` or `&mut self`,
are not generic and do not mention `Self`, and it has no generic parameters or
associated types. Dynamic dispatch is opt-in: generics stay statically
dispatched.

Closures are trait objects too: `dyn Fn(A) -> R`, `dyn FnMut(A) -> R` and
`dyn FnOnce(A) -> R`, behind a reference or in a `Box`. A closure converts
to one if its signature matches and it is callable that way (one that
changes its captures is not a `dyn Fn`; one that moves out of them is only a
`dyn FnOnce`). Calling a `Box<dyn FnOnce()>` consumes the box:

```xero
let mut handlers: Vec<Box<dyn Fn(i32) -> i32>> = Vec.new()
handlers.push(Box.new(|x| x + 1))           // parameter types from the `dyn Fn`
handlers.push(Box.new(move |x| x * k))
for h in &handlers { println(h(10)) }

let cleanup: Box<dyn FnOnce()> = Box.new(move || println("closing {}", path))
cleanup()                                   // runs once; the box is gone
```

`Send` and `Sync` can be added to a trait object's type, after the trait:
`Box<dyn Shape + Send>`, `&dyn Shape + Sync`, `Box<dyn FnOnce() -> i32 + Send>`.
The `+` belongs to the `dyn`, as in `impl A + B`: `&dyn Shape + Sync` is a
reference to a `dyn Shape + Sync`. No other trait can be added (section 4,
"Send and Sync").

## 7. Expressions and statements

* `let x = e`, `let mut x: T = e` and `let (a, b) = pair`. Every variable must
  be initialized when it is declared.
* `if c { a } else { b }` is an expression. `if x is Some(v) { ... }` matches
  and binds in a single step. An `if` without `else` has the value `()`, so
  using one as a value (`let x = if c { 1 }`) is an error.
* An expression statement must do something: a value that is computed and
  thrown away (`x + 1`, `-2`, a literal, `&x`, a closure) is an error.
* `match value { pattern => expr ... }` must be exhaustive.
* `while cond { }`, `while x is Some(v) { }`, `loop { ... break value }`.
* `for i in 0..n`, `for i in a..=b`, `for x in &array`, `for x in slice`,
  `for x in array` (when the elements are copyable), and `for x in it` over
  any `Iterator`. `for x in &v`, `for x in &mut v` and `for x in v` call
  `v.iter()`, `v.iter_mut()` and `v.into_iter()` (so they work on `Vec`).
* `a..b` and `a..=b` outside a `for` loop are values: `Range` and
  `RangeInclusive` iterators, as in `(1..=10).map(|x| x * x).sum()`.
* Operators, by precedence: `||` · `&&` · comparisons (not chainable) and `is`
  · `..` · `|` · `^` · `&` · `<< >>` · `+ -` · `* / %` · `as` · unary
  `- ! * & move copy try` · calls, fields and indexing.
* `x += 1` and the other compound assignments: `-= *= /= %= &= |= ^= <<= >>=`.
* Slicing: `&arr[a..b]`, `&arr[a..]`, `&arr[..b]`, `&arr[a..=b]` and `&mut v[..]`
  on arrays, slices, `&str`, `Vec` and `String`. The range is bounds-checked
  once, when the slice is formed.
* Indexing `v[i]` on your own types calls the `Index` trait (and `IndexMut`
  when the element is assigned or borrowed mutably); `Vec` implements both.
  ```xero
  impl Index<(usize, usize)> for Grid {
      type Output = i32
      fn index(&self, p: (usize, usize)) -> &i32 { &self.cells[p.1 * self.w + p.0] }
  }
  ```
* Untyped literals default to `i32` and `f64`, unless context or a later use
  gives them a type: in `let mut total = 0` followed by `total += x` with
  `x: u64`, `total` is a `u64`.

### Operators on your own types

Operators on structs, enums, tuples and arrays call prelude traits, and are
statically dispatched:

| Operators | Trait | Method(s) | Operands |
|---|---|---|---|
| `==` `!=` | `Eq` | `eq` (`ne` is provided) | borrowed |
| `<` `<=` `>` `>=` | `Ord` (extends `Eq`) | `cmp` returns `Ordering.Less/Equal/Greater` (`lt`, `le`, `gt`, `ge` are provided) | borrowed |
| `+` `-` `*` `/` `%` | `Add<Rhs = Self>` `Sub` `Mul` `Div` `Rem` | `add` `sub` `mul` `div` `rem` | moved |
| unary `-` | `Neg` | `neg` | moved |
| `a[i]` | `Index<Idx>`, `IndexMut<Idx>` | `index`, `index_mut` | borrowed |

```xero
impl Add for Vec2 {
    fn add(self, o: Vec2) -> Vec2 { Vec2 { x: self.x + o.x, y: self.y + o.y } }
}
impl Ord for Version {
    fn cmp(&self, o: &Version) -> Ordering { compare(self.major, o.major) }
}
```

The arithmetic traits take the right operand's type and an `Output` type,
which default to `Self`, so different operand types can mix:

```xero
impl Mul<f64> for Vec2 {
    fn mul(self, k: f64) -> Vec2 { Vec2 { x: self.x * k, y: self.y * k } }
}
impl Mul for Vec2 {
    type Output = f64                       // the dot product
    fn mul(self, o: Vec2) -> f64 { self.x * o.x + self.y * o.y }
}
let scaled = v * 2.0
let dot: f64 = v * w
```

Built-in numbers, `bool` and `str` implement these traits too, so bounds like
`T: Ord` and `T: Add` accept them. Comparing two references compares the
values they point to. `compare(a, b)` returns the `Ordering` of any
two values that support `<` and `>`. `a += b` on a copyable user type means
`a = a + b`.

### Patterns

`_`, bindings (`x`, `mut x`), literals (`3`, `'a'`, `true`, `-1`), ranges
(`1..=9`, `0..10`), tuples `(a, b)`, variants `Some(x)`, `Shape.Circle(r)` and
`Color.Red`, struct patterns `Point { x, y: py, .. }`, and alternatives
`A | B`. When you match through a reference, bindings become references
automatically.

* A struct pattern names fields; `x` alone is short for `x: x`, and a pattern
  that does not list every field ends with `..`. It works in `let`, `match`,
  `for` and `is` (in the condition of an `if` or `while`, wrap it in
  parentheses: `if p is (Point { x: 0, .. }) { ... }`).
* Every alternative of `A | B` binds the same names: `Ok(s) | Err(s) => s`.
* When the matched value is an enum, a bare name that is one of its variants
  means that variant: `Red => ...` matches `Color.Red`. Any other bare name is
  a binding, which matches everything.
* An arm that can never match, because the arms before it already match
  every value it would, is an error. A capitalized binding that is likely a
  misspelt variant of the enum matched at its position (one edit away, or
  two for names over four letters, and no more than half its letters:
  `Gren` for `Green`, `Some(Bleu)`) is an error too, even as the last arm:
  write `_` or a lowercase name to match anything.

### Integer semantics

Overflow is never undefined behavior. With **overflow checks**, `+`, `-` and
`*` on integers that overflow stop the program with `panic: attempt to add with
overflow`; without them they wrap (two's complement). Checks are on below `-O2`
(and in `xeroc test`), off at `-O2` and above; `--overflow-checks` and
`--no-overflow-checks` choose explicitly. The standard library always wraps.

To pick the behavior in the code itself, use the integer methods:
`a.wrapping_add(b)`, `a.checked_add(b)` (an `Option`), `a.overflowing_add(b)`
(the result and whether it overflowed) and `a.saturating_add(b)`, and the same
for `sub` and `mul`, plus `pow`, `abs` and `signum`.

Division by zero and `MIN / -1` stop the program. Shift amounts are masked to
the bit width. Float-to-int casts saturate. Array and slice indexing is
bounds-checked, and an out-of-range index stops the program with `panic: index
out of bounds`.

## 8. Error handling

Errors are values. There are no exceptions and no unwinding.

```xero
fn parse(s: &str) -> Result<i32, ParseError> {
    if s.is_empty() {
        throw ParseError.Empty              // return Err(ParseError.Empty)
    }
    ...
    Ok(n)
}

fn sum(a: &str, b: &str) -> Result<i32, ParseError> {
    let x = try parse(a)                    // unwrap Ok, or return the Err early
    let y = try parse(b)
    Ok(x + y)
}

let n = parse(text) catch e {               // handle the error inline
    println("bad input")
    0
}
let m = lookup(key) catch { -1 }            // works on Option too
```

`try`, `throw` and `catch` compile to ordinary branches and cost nothing extra.
`panic(msg)` prints a message and aborts the process. Use it for bugs, not for
control flow.

## 9. Unsafe code and the hardware

`unsafe { ... }` blocks and `unsafe fn` allow:

* dereferencing raw pointers (`*p`, `*(p + i)`);
* accessing a `static mut`;
* calling foreign or `unsafe` functions;
* intrinsics: `ptr_read`, `ptr_write`, `volatile_load`, `volatile_store`,
  `drop_in_place`, `slice_from_raw`, `slice_from_raw_mut`, `str_from_raw`,
  `forget(value)` (skip a destructor), `asm("...")`, and atomics on integers
  and pointers: `atomic_load`, `atomic_store`, `atomic_swap`, `atomic_add`,
  `atomic_sub`, `atomic_cas` (all sequentially consistent);
* `rebind(r, source)`: the reference `r`, which the borrow checker then treats
  as borrowing what `source` borrows (instead of what `r` was derived from);
  it lets library code hand out independent `&mut` references, as
  `iter_mut()` does;
* `syscall(number, args...)`: a raw Linux system call with up to six integer
  or raw-pointer arguments, returning `isize` (`-errno` on failure).

Safe intrinsics: `size_of<T>()`, `align_of<T>()`, `trap()`, `fence()`,
`os_argc()` and `os_argv()` (the raw command line; `std.env` wraps them).

```xero
unsafe fn printf(fmt: *u8, ...) -> i32          // C variadic

export fn kernel_main() {
    let uart = 0x4000_C000 as *u32
    unsafe {
        volatile_store(uart, 'X' as u32)
        asm("wfi")
    }
}
```

Casts with `as`: between numeric types, `bool → int`, field-less `enum → int`,
`&T → *T`, `&[T]`/`&str → *T`/`*u8`, between raw pointer types, and between
pointers and `usize`. Pointer arithmetic: `p + n` and `p - n` advance by whole elements.

## 10. The standard library

| Module | Contents |
|---|---|
| prelude | `Option` and `Result` (with `map`, `and_then`, `unwrap_or`, `unwrap_or_else`, `ok_or`, `map_err`, `as_ref`, `take`, ...), `print`/`println`/`eprint`/`eprintln`, `format`, `Display`, `panic`, `assert`, `assert_eq`, `assert_ne`, `Copy`, `Clone`, operator traits (`Eq`, `Ord`, `Add`, `Sub`, `Mul`, `Div`, `Rem`, `Neg`, `AddAssign`..., `Index`, `IndexMut`, `Deref`, `DerefMut`), `Ordering`, `compare`, `Hash`, `Hasher`, `Borrow`, `str` methods (below), `Iterator` (`next`; `map filter enumerate take skip zip chain`; `fold for_each count last any all find position min max sum collect`), `DoubleEndedIterator` (`next_back rev`, for ranges and slice iterators), `Range`, `RangeInclusive`, slice `iter`/`iter_mut`/`to_vec`/`contains`, `Future`, `Poll`, `Context`, `Waker` |
| `str` | `len is_empty as_bytes byte_at find rfind contains starts_with ends_with trim trim_start trim_end split split_once split_whitespace lines bytes replace repeat to_upper to_lower to_string parse_int parse_float` |
| `std.mem` | `Box<T>` (`new get get_mut set into_inner as_ptr`; method calls reach the boxed value), `alloc`, `realloc`, `dealloc`, `swap`, `replace`, `copy_values` |
| `std.vec` | `Vec<T>`: `new with_capacity len capacity is_empty push pop get get_mut at at_mut set swap insert remove swap_remove extend_from_slice clone clear reserve as_slice as_mut_slice contains iter iter_mut into_iter`, `v[i]`, and with closures `map filter for_each any all count position sort_by sort` |
| `std.string` | `String`: `from new from_utf8 push_str push_byte push_int as_str as_bytes into_bytes len is_empty truncate equals clear`, `+` and `+=` with a `&str`, every `str` method, and `is_utf8` |
| `std.collections` | `HashMap<K, V>` (`new with_capacity len is_empty insert get get_mut contains_key remove get_or_insert_with clear iter keys values`, `map[&key]`), `HashSet<T>` (`new len is_empty insert contains remove clear iter`), `TreeMap<K, V>` in key order (`new len is_empty insert get get_mut contains_key remove first last clear iter keys values`), `VecDeque<T>` (`new len is_empty push_back push_front pop_back pop_front front back get get_mut clear iter`, `d[i]`). Map and set lookups take any borrowed form of the key (`&str` for a `String` key) |
| `std.math` | `min max clamp abs isqrt sqrt pow_int gcd PI E` |
| `std.io` | `read_into` (`Result<usize, Error>`), `write_all` (`Result<(), Error>`), `STDIN STDOUT STDERR`, and `Error` (`code`, `message`, `is_not_found`, `==`, printable) with `error_from`: the error type of every OS operation (`std.fs`, `std.env`, `std.process`) |
| `std.fs` | `File` (`open`, `create`, `append`, `read`, `read_all`, `read_to_string`, `write`, `write_str`; closed when destroyed), `read_to_string`, `read`, `write`, `remove`, `rename`, `create_dir`, `create_dir_all`, `remove_dir`, `remove_dir_all`, `read_dir`, `metadata` (`is_file`, `is_dir`, `len`, `modified`), `exists`, `is_file`, `is_dir`, `parent`, `join`, `Error` (the same type as `io.Error`) and `error_from` |
| `std.env` | `args`, `arg`, `arg_count`, `var`, `vars`, `set_var`, `remove_var`, `current_dir`, `set_current_dir` |
| `std.process` | `run` (collects `Output`: `status`, `stdout`, `stderr`, `success`), `run_with_input`, `status` (all fail with `io.Error`), `exit` |
| `std.time` | `Duration` (`from_secs from_millis from_micros from_nanos from_secs_f64 zero as_secs as_millis as_micros as_nanos as_secs_f64 subsec_nanos is_zero saturating_sub`, arithmetic, comparison, printable), `Instant` (`now elapsed duration_since`), `sleep`, `since_epoch`, `sleep_async` |
| `std.net` | `TcpListener` (`bind`, `accept`, `incoming`, `local_addr`), `TcpStream` (`connect`, `read`, `write`, `write_all`, `write_str`, `read_to_end`, `read_to_string`, `shutdown_write`, `peer_addr`, `local_addr`), `UdpSocket` (`bind`, `send_to`, `recv_from`, `local_addr`), `SocketAddr` (`new`, `parse`, `ip`, `port`, printable), `Ipv4Addr`; sockets close when destroyed, errors are `io.Error`s. Async versions (section 12): `AsyncTcpListener` (`bind`, `accept`, `local_addr`), `AsyncTcpStream` (`connect`, `read`, `write`, `write_all`, `write_str`, `read_to_end`, `read_to_string`, `shutdown_write`, `peer_addr`, `local_addr`), `AsyncUdpSocket` (`bind`, `send_to`, `recv_from`, `local_addr`), whose waiting operations are futures |
| `std.os` | `NAME` (`"linux"`, `"macos"`, `"windows"`, `"wasm"`, `"none"`), `ARCH`, `POINTER_BITS` |
| `std.thread` | `start` (what `spawn` calls), `Thread<T, F>` with `join`, `sleep` (takes a `Duration`), `yield_now` |
| `std.task` | `block_on`, `yield_now`, `join`, `Executor` (`new`, `start`, `run`, `pending`); the async sockets of `std.net` and `time.sleep_async` work with both |
| `std.sync` | `Mutex<T>` (`new`, `lock`, `with`, `into_inner`; guards `get`, `get_mut`, `set`), `Channel<T>` (`new`, `send`, `recv`, `try_recv`, `close`, `len`, `is_empty`), `Atomic<T>` (`new`, `load`, `store`, `swap`, `fetch_add`, `fetch_sub`, `compare_exchange`), `AtomicBool` (`new`, `load`, `store`, `swap`) |

The standard library is written in Xero. Code you don't call is never compiled
into your program.

```xero
import std.env
import std.fs

fn main() {
    if env.arg(1) is Some(path) {
        let text = fs.read_to_string(path) catch e {
            eprint("cannot read the file: ")
            eprintln(e)              // e.g. "no such file or directory"
            return
        }
        print(&text)
    }
}
```

### Formatting

`format` builds a `String` from a format string and arguments; `print`,
`println`, `eprint` and `eprintln` take the same arguments. The format string
must be a literal: it is checked, and turned into code, at compile time. A
literal first argument is always a format string, so `println("{}")` is an
error (no argument for `{}`) and `{{` is always `{`. Any other single argument
`x` means `"{}", x`: `println(name)` prints `name` with `Display`, and, like
every argument, borrows it (`name` stays usable).

```xero
let name = "Ada"
println("{} is {} years old", name, 36)
let s = format("{0}, {0}!", "hello")           // "hello, hello!"
println("[{:>6}] [{:<6}] [{:^6}]", 1, 2, 3)    // [     1] [2     ] [  3   ]
println("{:08.3} {:x}", 3.14159, 255)          // 0003.142 ff
```

| Spec | Meaning |
|---|---|
| `{}` `{0}` | the next argument, or argument 0 |
| `{:5}` `{:<5}` `{:>5}` `{:^5}` | at least 5 characters; numbers align right by default, everything else left |
| `{:*^9}` | pad with `*` instead of spaces |
| `{:05}` | pad a number with zeros after its sign |
| `{:.2}` | 2 digits after the point |
| `{:x}` `{:X}` `{:b}` `{:o}` | an integer in hex, upper-case hex, binary or octal |
| `{{` `}}` | a literal brace |

Floats print the shortest digits that read back as the same value, in full
rather than with an exponent (`0.1`, `1e20` as `100000000000000000000.0`,
`1e-7` as `0.0000001`); `{:.2}` rounds the exact value half to even.

Every argument must be used, and `{}` needs the `Display` trait. Implement it
to format your own types:

```xero
impl Display for Point {
    fn fmt(&self, out: &mut String) {
        out.push_str(format("({}, {})", self.x, self.y).as_str())
    }
}
```

### Collections

```xero
import std.collections.{HashMap}

let mut counts: HashMap<String, usize> = HashMap.new()
for w in text.split_whitespace() {
    *counts.get_or_insert_with(w.to_string(), || 0) += 1
}
println(counts["the"])                      // a &str finds a String key
if counts.get("xero") is Some(n) { println(n) }
```

Keys need `Hash` and `Eq`. Implement both for your own key types (`Hash`
feeds the fields to a `Hasher`: `self.x.hash(h)`). A `TreeMap` needs `Ord`
keys instead, and visits them in order; a `VecDeque` is a queue open at both
ends. `HashMap`, `HashSet`, `TreeMap` and `VecDeque` are in the prelude.

### Processes, time and the environment

```xero
import std.env
import std.process
import std.time
import std.time.{Duration, Instant}

let start = Instant.now()
let out = try process.run("git", &["status", "--short"])
if !out.success() {
    eprint(out.stderr)
}
println("git took {}", start.elapsed())     // e.g. "git took 4.2ms"
time.sleep(Duration.from_millis(100))
let home = env.var("HOME").unwrap_or(String.from("/"))
```

A program is looked up in `PATH` unless its name has a path separator, and
its arguments are passed as they are, with no shell. `process.run` collects
standard output and standard error while the program runs; `process.status`
lets it use this program's input and output. `process.run_with_input` also
feeds it input, written while its output is read, so neither side waits on
the other:

```xero
let sorted = try process.run_with_input("sort", &[], "pear\napple\n".as_bytes())
print(sorted.stdout)                        // apple, pear
```

`env.set_var` and `env.remove_var` change the environment of this program
and of the programs it starts. `fs.metadata(path).modified()` is when a file
last changed, as a `Duration` since 1970 (like `time.since_epoch()`).

`time.sleep_async` sleeps without blocking other tasks; one timer thread,
started on first use, wakes every sleeping task at its deadline.

### Networking

`std.net` has TCP connections and UDP datagrams over IPv4. Addresses are
written `IP:PORT`; `"localhost"` means 127.0.0.1, and port 0 lets the system
pick a free port (`local_addr` says which). Calls block until they are done,
a socket is closed when it is destroyed, and errors are `io.Error`s such as
"connection refused".

```xero
import std.net.{SocketAddr, TcpListener, TcpStream, UdpSocket}

let listener = try TcpListener.bind("127.0.0.1:0")
let addr = try listener.local_addr()        // e.g. 127.0.0.1:40213
{
    let server = spawn {
        // echo one connection back
        let (mut conn, from) = listener.accept().unwrap()
        let text = conn.read_to_string().unwrap()
        conn.write_all(text.as_bytes()).unwrap()
    }
    let mut stream = try TcpStream.connect(addr)
    try stream.write_str("hello")
    try stream.shutdown_write()                 // the server reads the end
    println(try stream.read_to_string())        // hello
}

let sock = try UdpSocket.bind("127.0.0.1:0")
try sock.send_to("ping".as_bytes(), sock.local_addr().unwrap())
let mut buf = [0u8; 1500]
let (n, from) = try sock.recv_from(&mut buf)  // 4 bytes, from itself
let a = SocketAddr.parse("10.0.0.1:8080").unwrap()
println("{} {}", a.ip(), a.port())             // 10.0.0.1 8080
```

Host names other than `localhost` are not looked up, and IPv6 is not
supported yet. For serving many connections on one thread, see the async
sockets in section 12.

### The runtime

On **Linux**, Xero programs don't use the C library. The standard library
talks to the kernel with system calls, and brings its own heap (an
`mmap`-based allocator with per-thread arenas), threads (`clone` and
futexes) and program entry point. An executable is static, starts
instantly, and runs on any Linux kernel of the same architecture: "hello,
world" is about 9 KB. Because no C library is involved, building for another
architecture needs nothing but `lld`:

```console
$ xeroc build app.xr --target aarch64-linux     # also riscv64-linux
```

A program that declares C functions (`unsafe fn puts(s: *u8) -> i32`) is
linked with the system C library instead, and so is a library or object
(`--lib`, `--emit obj`) that someone else links. `--libc` and `--no-libc`
choose explicitly.

On **macOS** programs use the system library (`libSystem`), which is the only
supported way to talk to the macOS kernel. On **Windows** they use the C
runtime, `kernel32` and Windows Sockets (`ws2_32`). On bare-metal and wasm
targets there is no OS: a program that prints or allocates must provide
`write`, `malloc`, `free`, `realloc`, `memmove` and `abort` itself.

## 11. Concurrency

```xero
import std.sync

fn main() {
    let data = [1, 2, 3, 4]
    let mut evens: Vec<i32> = Vec.new()

    let sum = spawn { data[0] + data[1] + data[2] + data[3] }   // borrows `data`
    let fill = spawn {                                          // borrows `evens` exclusively
        for x in data {
            if x % 2 == 0 { evens.push(x) }
        }
    }
    println(sum.join())       // 10
    fill.join()
    println(evens.len())      // 2

    let owned = String.from("moved in")
    let t = spawn move { owned.len() }   // the thread owns `owned`
    println(t.join())

    let counter = sync.Mutex.new(0)
    let jobs: sync.Channel<i32> = sync.Channel.new()
    {
        let worker = spawn {
            while jobs.recv() is Some(n) {
                counter.with(|c| *c += n)
            }
        }
        for n in 1..=10 { jobs.send(n) }
        jobs.close()
    }                         // `worker` is joined here
    println(*counter.lock().get())   // 55
}
```

* `spawn { ... }` runs the block on a new OS thread and returns a
  `Thread<T, F>`, where `T` is the block's value. `join()` waits for it and
  returns the value. A thread that isn't joined explicitly is joined when its
  handle is destroyed, at the end of its scope at the latest.
* Because of that, a thread can borrow local variables, and the borrow checker
  applies the usual rules for the handle's whole lifetime. Data used through
  `&` can be shared by any number of threads. Data used through `&mut`
  belongs to one thread until it is joined. Anything else is a compile error:

  ```xero
  let mut counter = 0
  let t = spawn { counter += 1 }
  counter += 1        // error: cannot use `counter` because it is mutably borrowed
  ```

* `spawn move { ... }` moves the values the thread uses into it.
* To share *mutable* state between threads, use `Mutex<T>`, `Channel<T>` or
  `Atomic<T>` from `std.sync`. They are used through shared references and
  synchronize internally.
* There is no unwinding: a panic in any thread ends the whole program.
* Threads are Xero's own (`clone` and futexes) on Linux, POSIX threads on
  macOS and `kernel32` threads on Windows. On bare-metal and wasm targets,
  starting a thread is a runtime error.

## 12. Async functions

```xero
import std.task

async fn fetch(id: i32) -> i32 {
    task.yield_now().await           // let other tasks run
    id * 10
}

async fn total() -> i32 {
    let a = fetch(1).await
    let b = fetch(2).await
    a + b
}

fn main() {
    println(task.block_on(total()))  // 30

    let mut ex = task.Executor.new()
    ex.start(fetch(3))               // tasks take turns on this thread
    ex.start(fetch(4))
    ex.run()
}
```

* Calling an `async fn` runs nothing: it returns a **future**, a value that
  holds the function's state (its locals and where it stopped). The compiler
  turns the function into a state machine; there is no hidden allocation and
  no required runtime.
* `future.await` (inside an `async fn` or an `async` block) waits for another
  future; `await` always goes after the future, never before it. While it is
  not ready, the enclosing function stops there, and continues when it is next
  polled.
* A future does nothing until something polls it: `task.block_on(f)` runs one
  to completion on the current thread, and `task.Executor` runs many,
  interleaved, polling each when it is woken. `task.join(a, b)` waits for two
  at once, and `task.yield_now()` gives other tasks a turn.
* Write your own leaf futures by implementing `Future`:

  ```xero
  impl Future for Countdown {
      type Output = i32
      unsafe fn poll(&mut self, cx: &mut Context) -> Poll<i32> {
          if self.n == 0 { return Poll.Ready(42) }
          self.n -= 1
          cx.waker().wake()            // ask to be polled again
          Poll.Pending
      }
  }
  ```

* `poll` is unsafe to call directly, because an `async fn`'s locals may borrow
  each other: once a future has been polled, it must not move. `.await` and
  the executors in `std.task` never move a future after polling it.
* The borrow checker treats a future like a struct holding the function's
  arguments: `fetch_into(&mut v)` keeps `v` borrowed until the future is gone.
* `async { ... }` is a future made from a block: it borrows the variables it
  uses, and `async move { ... }` takes them, like closures:
  `ex.start(async move { worker(id).await })`.
* A future that is thrown away as soon as it is made (calling `fetch(1)` as a
  statement, without `.await`) is a compile error, since it would never do
  anything.
* An `async fn` cannot call itself (its future would contain itself), and
  `.await` is not allowed in plain closures.
* `try` and `throw` work in an `async fn` returning a `Result` (or
  `Option`). An `async` block that uses them (or `return`) declares its
  result type, like a closure does its return type:

  ```xero
  let f = async move -> Result<usize, Error> {
      let n = try conn.read(&mut buf).await
      if n == 0 { throw io.error_from(104) }
      Ok(n)
  }
  ```

  Without the type, `try` there is an error that asks for it: the block's
  type is otherwise known only from its final expression.
* A future holds the locals that live across an `.await`, and is passed
  around by value. Keep large buffers on the heap (`Vec<u8>`) rather than in
  an array local of an `async fn`: arrays of a few KB there make compiling
  very slow.

### Async networking

`std.net` has async sockets, so that one thread can serve many connections:
`AsyncTcpListener`, `AsyncTcpStream` and `AsyncUdpSocket`. They work like
the blocking `TcpListener`, `TcpStream` and `UdpSocket`, except that every
operation that may wait (`accept`, `connect`, `read`, `write`, `write_all`,
`write_str`, `read_to_end`, `read_to_string`, `send_to`, `recv_from`)
returns a future, of the same result as the blocking call.
`shutdown_write`, `local_addr` and `peer_addr` don't wait.

```xero
import std.io.{Error}
import std.net.{AsyncTcpListener, AsyncTcpStream}
import std.task.{Executor}

/// Echo one connection, then accept the next.
async fn serve(listener: &AsyncTcpListener) -> Result<(), Error> {
    loop {
        let (mut conn, from) = try listener.accept().await
        let mut buf = [0u8; 512]
        loop {
            let n = try conn.read(&mut buf).await     // 0: the client is done
            if n == 0 {
                break
            }
            try conn.write_all(&buf[..n]).await
        }
    }
}

fn main() {
    let listener = AsyncTcpListener.bind("127.0.0.1:8080").unwrap()
    let mut ex = Executor.new()
    for _ in 0..100 {
        ex.start(serve(&listener))       // up to 100 connections at once
    }
    ex.run()
}
```

A client is written the same way:

```xero
let mut s = try AsyncTcpStream.connect("127.0.0.1:8080").await
try s.write_all("hello".as_bytes()).await
try s.shutdown_write()
let reply = try s.read_to_string().await
```

* **How it works.** The sockets are non-blocking. When an operation would
  have to wait, its future registers the socket (to become readable or
  writable) with the *reactor* and returns `Pending`. The reactor is a
  thread started on first use, like the one behind `time.sleep_async`. It
  waits on every registered socket at once (`poll`, `WSAPoll` on Windows) and
  wakes each task whose socket is ready; the task then tries the operation
  again. Each socket is polled once however many tasks wait on it.
  Nothing busy-waits. Any executor works: `task.block_on`,
  `task.Executor`, or your own, as long as its wakers may be called from
  another thread.
* **Wakers are called with the reactor's lock held**, on the reactor
  thread. A waker must only record that its task can run (set a flag,
  unpark a thread, as `std.task`'s executors do); it must not poll a future,
  start socket operations or block, or every async socket stalls.
* **Several tasks can wait in `accept`** on the same listener (it takes
  `&self`); each connection goes to one of them. That is how a server serves
  many connections on one thread: `Executor` has no way to start tasks from
  inside a task, so start a pool of tasks that each accept and serve
  connections, as above. A new connection wakes one waiting `accept`, not
  all of them.
* **Dropping a future cancels it.** A future dropped while it waits (for
  example the loser of a race you wrote yourself) takes its registration
  out first, so its waker is never called afterwards. Data already read or
  sent stays read or sent: a dropped `write_all` may have sent part of its
  bytes.
* `read` and `write` borrow the stream exclusively, as with `TcpStream`, so
  one task reads or writes a stream at a time.
* `connect` fails with an `io.Error` such as "connection refused" when the
  connection cannot be made, like `TcpStream.connect`. On Windows, `WSAPoll`
  before Windows 10 version 2004 never reports a failed connect, so there a
  pending `connect` also checks the socket's error every 500 ms: a refused
  connection may take that long to be noticed.
* **Files are not async.** Regular files are always "ready" to the OS, so
  there is nothing to wait for: `std.fs` calls simply run (and block the
  thread for as long as the disk takes). To keep a slow file operation
  from holding up other tasks, run it on another thread with `spawn`.

## 13. Projects, tests, formatting and debugging

A project is a directory with a `xero.toml`. `xeroc new hello` creates one
(`--lib` for a library):

```text
hello/
  xero.toml          the manifest
  src/main.xr        the program (a library has src/lib.xr)
  src/greeting.xr    module `greeting`: `import greeting`
  tests/greeting.xr  tests
```

```toml
[package]
name = "hello"
version = "0.1.0"

[dependencies]
geometry = { path = "../geometry" }
textutil = { git = "https://github.com/someone/textutil", rev = "v1.2.0" }
```

Inside a project, `xeroc build`, `xeroc run`, `xeroc check` and `xeroc test`
take no file name. `build` writes `build/<name>` (a library builds
`build/<name>.o`). Given a file of the project (`xeroc check
tests/parse.xr`), they compile it with the project's modules and
dependencies; diagnostics show paths relative to the project. Like `xeroc
build`, this resolves the project's dependencies first, which can fetch git
dependencies and write `xero.lock` (use `--locked` to refuse changes). A dependency is imported by its name, which loads its
`src/lib.xr`, or as `geometry.shapes` for its `src/shapes.xr`. Git
dependencies are fetched into `build/deps` at the given tag, branch or commit,
and pinned to an exact commit in `xero.lock` (see Lock files below);
dependencies of dependencies are included.

`xeroc test` builds each `tests/*.xr` and runs each of its `fn test_...()`
functions in a separate process, with overflow checks on. A test passes when it
returns, and fails when it panics, which `assert_eq(a, b)` and
`assert_ne(a, b)` do with a message showing both values, and
`assert(condition, message)` with its message. `xeroc test name` runs only the tests
whose full name (`file.test_name`, as the report prints it) contains `name`.

```xero
import greeting

fn test_hello() {
    assert_eq(greeting.hello("Xero").as_str(), "Hello, Xero!")
}
```

```console
$ xeroc test
test greeting.test_hello ... ok

1 passed, 0 failed
```

### Lock files

The first build of a project with dependencies writes `xero.lock` next to
`xero.toml`. Commit it: it records the whole dependency graph, so every
checkout builds with the same code even when a branch moves on.

```toml
# xero.lock: the exact dependencies of this project, written by xeroc.
# Commit it; do not edit it by hand (`xeroc update` moves git dependencies).
version = 1

[[package]]
name = "geometry"
path = "../geometry"

[[package]]
name = "textutil"
git = "https://github.com/someone/textutil"
rev = "v1.2.0"
commit = "4f1c2d0e9b8a7f6e5d4c3b2a1f0e9d8c7b6a5f4e"
dependencies = ["strutil"]
```

There is one `[[package]]` per dependency, dependencies of dependencies
included, sorted by name. `rev` is the tag, branch or commit asked for in the
manifest (left out for the default branch), `commit` is the exact commit it
resolved to, and `dependencies` lists the package's own dependencies (left out
when there are none). A path dependency has no commit: it is used as it is on
disk, and its `path` is as written in the manifest that names it. A `rev` may
also be a full commit hash.

* **No lock:** git dependencies are resolved to the newest commit of their
  rev and `xero.lock` is written. A project without dependencies (such as one
  `xeroc new` just made) gets no lock until it has some.
* **A lock that matches `xero.toml`:** each git dependency is fetched at its
  locked commit into `build/deps/<name>-<commit>` (a shallow fetch of just that
  commit; if the server does not allow fetching by hash, a full clone), and
  checked to be at that commit. Nothing is written.
* **`xero.toml` changed:** a dependency that was added, or whose `git` or
  `rev` changed, is resolved again; the others keep their locked commits.
  Removed dependencies leave the lock, and `xero.lock` is rewritten. The
  changes are printed.
* **`xeroc update`** moves every git dependency to the newest commit of its
  rev; `xeroc update textutil` moves just that one. It prints each change, as
  `textutil: 4f1c2d0 -> 9a8b7c6`.
* **`--locked`** (for `build`, `run`, `check` and `test`, e.g. in CI) fails
  instead of changing `xero.lock` when it is missing or does not match
  `xero.toml`; the error names the dependency (or lists the differences).

A cached checkout is checked to be at its locked commit; files edited inside
`build/deps` are not detected (delete `build/deps` to fetch again). Building
from a cache needs no git; fetching does. Dependency names must be plain
names; git URLs use the https, http, ssh, git or file transports and may
not start with `-`. A git dependency's own path dependencies must be inside
its repository.

Only the lock of the project being built is used; the `xero.lock` files of
dependencies are ignored. A locked commit that no longer exists upstream is an
error that suggests `xeroc update <name>`.

### Formatting

`xeroc fmt` formats files in place (in a project with no file names: `src/`
and `tests/`); `xeroc fmt --check` only lists the files that would change,
and fails if there are any. It keeps your line breaks and comments (a line
break is part of Xero's syntax) and sets everything else: four spaces of
indentation per open `{`, `(` or `[`, one more for a line that continues an
expression, single spaces around operators and after commas and colons, none
inside `(...)` and `[...]`, `{ a }` on one line, at most one blank line, and a
final newline. Where spacing depends on meaning it leaves it as written:
`<` and `>` (generics or comparisons), closure bars, and ranges. Formatting
never changes what a program does: the output is checked to have exactly
the same tokens.

### Editors

`xeroc lsp` is a language server: editors that speak the Language Server
Protocol start it and talk to it on its standard input and output. It
checks files as you type (the unsaved text, with the same parser, type
checker and borrow checker as `xeroc check`; inside a project, imported
modules and dependencies resolve as in `xeroc build`) and reports the errors
in the files where they are. It never fetches dependencies or writes
`xero.lock`: a git dependency must have been fetched by `xeroc build` (it
says so in `xero.toml` until then). It also offers go to definition
(including into the standard library), hover (the type of a variable or
expression, a declaration's signature and its `///` comment), completion
(names in scope; after `x.`, the fields and methods of `x`'s type, the
variants of an enum or the items of a module), the outline of a file, and
formatting (as `xeroc fmt`). `editors/vscode` in the repository is an
extension for Visual Studio Code, with syntax highlighting; its README
explains how to install it and how to use the server from other editors.

### Debugging

`-g` adds debug information (DWARF; CodeView and a `.pdb` on Windows), best
with `-O0` so that every variable is kept:

```console
$ xeroc build -g -O0 app.xr
$ gdb ./app
(gdb) break area
(gdb) run
Breakpoint 1, area (p=0x7fffffffc590, scale=2) at app.xr:7
(gdb) next
(gdb) print *p
$1 = {x = 3, y = 4}
(gdb) info locals
w = 3
```

Functions are named as in the source (`area`, `len`); breakpoints, stepping
by line, backtraces and printing values work in gdb and lldb. Numbers,
`bool`, references and pointers, `&str` and slices (a pointer and a
length), structs and tuples with their fields, arrays, and enums without
data (by variant name) are shown as values; other enums and closures as
their bytes.
