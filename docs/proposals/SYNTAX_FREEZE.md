# Proposal: the syntax freeze before 1.0

**Status:** accepted by the project owner, every recommendation, and
implemented in v0.11 (see "Unreleased" in the [changelog](../../CHANGELOG.md)).
The text below is the proposal as it was decided; the implementation differs
in four places:

* Item 4: `move x` on a copy type is an error in ordinary code, but not in
  generic code, where `T` may be a copy type for some instantiations.
* Item 12: generic arguments are accepted at the end of an expression
  (`let f = id<i32>`), and the error is narrower than proposed: only a call
  whose arguments can be read as two comparisons (`f(a < b, c > (d))`) is
  rejected and asks for parentheses.
* Item 24: no warning for capitalized catch-all bindings. An arm after a
  misspelt variant is an error (it can never match), and a misspelt variant
  in the last arm is an error when its name is close to a variant's.
* Item 25: two modules that are not related to each other still cannot
  define a method with the same name for the same type, even though each is
  visible only where its module is imported; that is an error (it used to
  crash LLVM).

After 1.0, the [compatibility policy](../COMPATIBILITY.md) allows only
additions. Anything that would make a valid program invalid, or change
what it means, has to happen before 1.0 or wait for 2.0. This document lists
every keyword and reserved word, and every place where the syntax is
redundant, inconsistent or ambiguous, with a recommendation for each.

Each item says whether it **must be decided before 1.0** (a later change
would break programs) or **can wait** (a later change only adds something
that is an error today). The table at the end collects the decisions.

All examples were checked with `xeroc` 0.10.0.

## Inventory of keywords

From `KEYWORDS` in `src/lexer.rs` (the `Kw` enum), 45 words:

| Group | Keywords | State |
|---|---|---|
| Modules | `module` `import` `export` `pub` `private` | `module` is unchecked (item 22); `private` is redundant (item 3) |
| Bindings | `let` `mut` `const` `static` | in use |
| Functions | `fn` `return` | in use |
| Control flow | `if` `else` `match` `for` `while` `loop` `break` `continue` | in use |
| Types | `struct` `enum` `trait` `impl` `type` `where` `extends` | in use |
| Ownership | `own` `borrow` `move` `copy` `drop` `unsafe` | `own` unused (item 1); `borrow` redundant (item 2); see items 4–6 |
| Concurrency | `spawn` `async` `await` | in use |
| Errors | `try` `catch` `throw` | in use |
| Literals | `true` `false` | in use |
| Misc | `as` `in` `is` `self` `Self` | in use |

Words that are **not** keywords but have a special meaning in some
positions (contextual): `dyn` (in types), `Fn`, `FnMut`, `FnOnce` (in types,
before `(`), `main`, and names starting with `test_` in `tests/` (by
convention of `xeroc test`).

Punctuation that the lexer produces but the grammar does not use: `#`, `@`
and `?` (always a parse error today), and `~`, which is silently an alias
for `!` (item 14).

## A. Keywords

### 1. `own` (reserved, unused)

**Now:** a keyword with no meaning. `own x` is rejected with "`own` is
reserved; ownership is the default for every binding". The reference
marks it "(reserved)".

**Options:** (a) keep it reserved; (b) release it as an identifier.

**Recommendation:** (b). Ownership is the default and there is no design
that needs the word; a reserved word nobody can explain is a small but
permanent oddity. Unreserving is compatible at any time, so this can also
be done after 1.0, but deciding now keeps the 1.0 keyword list final.

**Before 1.0:** no (releasing a word is additive), but cheap to do now.

### 2. `borrow` and `borrow mut`

**Now:** `borrow x` and `borrow mut x` are exact synonyms of `&x` and
`&mut x`. Neither the standard library nor the tests use them.

**Options:** (a) keep both spellings; (b) remove the keywords.

**Recommendation:** (b). Two spellings for the most common operator in the
language cost readers more than they help, and `borrow` is a useful
identifier (`RefCell`-like APIs, `Borrow` trait method names). Removing a
keyword after 1.0 is fine, but removing the *syntax* is not.

**Before 1.0:** yes.

### 3. `private`

**Now:** `private fn f()` states the default (items are private unless
`pub`).

**Recommendation:** remove it. It has no effect, and it suggests that
there are more visibility levels than there are. If package-level
visibility is added later, `pub(package)` reads better and is additive.

**Before 1.0:** yes.

### 4. `move`

**Now:** four uses. `move |x| ...` (closure takes its captures),
`spawn move { }`, `async move { }`, and the prefix operator `move x`, which
is the same as `x`. On a copy type `move x` copies, so `x` stays usable:
`let b = move a` followed by `a + b` compiles when `a` is an `i32`.

**Options:** (a) keep all; (b) keep `move x` but reject it on copy types;
(c) drop the prefix operator.

**Recommendation:** (b). The closure, `spawn` and `async` forms are needed
and consistent. `move x` is useful as documentation only if it is true: on
a copy type it should be an error ("`a` is copied, not moved"), so the word
always means what it says.

**Before 1.0:** yes (it rejects programs that compile today).

### 5. `copy struct` / `copy enum`, `copy x`, and the `Copy` trait

**Now:** a type is made copyable by declaring it `copy struct` or
`copy enum`. `Copy` is also a trait, usable as a bound (`T: Copy`), but
`impl Copy for T {}` is rejected with a message that points to `copy
struct`. `copy x` is a prefix operator that copies a copy-type value (and
is an error for move types).

**Options:** (a) keep as is; (b) make `impl Copy for T {}` the only way
(drop the modifier); (c) accept both.

**Recommendation:** (a). The modifier is visible where the type is
declared, which is where a reader needs it, and it can be checked there
(only copy fields, no `drop` block). The trait exists for bounds only.
Having one way avoids a "which one do I use" question. One related fix: the
error for moving a `String` out of a reference says "borrow it or use
`copy` on a copyable type", which points newcomers at the wrong tool; it
should suggest `.clone()`.

**Before 1.0:** yes, confirm (a).

### 6. `drop`

**Now:** `drop x` destroys `x` now; `drop { ... }` in an `impl` is the
destructor. There is no `Drop` trait, so generic code cannot ask whether a
type has a destructor, and `drop` cannot be a function or method name.

**Options:** (a) keep; (b) a `Drop` trait with `fn drop(&mut self)` and a
`drop(x)` function, as in Rust.

**Recommendation:** (a). The block form is simple and enforces the rules
(`self` is `&mut Self`, no copy types). A bound on "has a destructor" is
not needed by anything planned.

**Before 1.0:** yes, confirm (a).

### 7. `extends`

**Now:** supertraits are written `trait Solid extends Shape`. (The
reference's list of things Xero does not have says "`extends` for classes",
which reads oddly next to the keyword; it should say that `extends` is only
for traits.)

**Recommendation:** keep it.

**Before 1.0:** no change needed.

### 8. Foreign functions: body-less `unsafe fn`, and `export`

**Now:** a function declared `unsafe fn f(...)` without a body is a C
function. There is no way to give a calling convention, a link name or a
library, and no way to declare a foreign function that is safe to call.
`export fn` is a Xero function with an unmangled C-ABI symbol. There is
also no command-line option or manifest key to link a C library other than
libc (and libm, ws2_32).

**Options:** (a) keep, and add `extern` later; (b) introduce
`extern "C" { ... }` blocks now.

**Recommendation:** (a), but **reserve `extern` now**, so a later
`extern "C" fn` or `extern "system"` (Windows) can be added. Add a
`[link]`-style manifest key or `-l` option in 1.x (additive).

**Before 1.0:** reserving `extern`: yes.

### 9. `dyn` is contextual

**Now:** `dyn` is an identifier that means "trait object" when it is
followed by a name in a type. A type or variable named `dyn` is allowed.

**Recommendation:** make `dyn` a keyword. Every trait-object type uses it,
and item 11 (`dyn A + Send`) is simpler to specify if it is one.

**Before 1.0:** yes (reserving a word breaks code that uses it as a name).

### 10. Words to reserve for later

Reserving a word after 1.0 breaks code that uses it as a name, so the words
that plausible future features need must be reserved now, even if unused.

**Recommendation:** reserve `extern` (item 8), `dyn` (item 9), `yield`
(generators and async iterators), `macro` (if macros ever come), and
`union` (C unions for FFI). Do not reserve more: each one costs a name.
`own` can go (item 1).

**Before 1.0:** yes.

## B. Paths and generics

### 11. `dyn A + Send`

**Now:** not parsed: `Box<dyn Job + Send>` is "expected `>`, found `+`".
So a boxed closure or trait object can never cross threads (the plan to
1.0 lists it).

**Options:** (a) `dyn A + B`, like `impl A + B` already works; (b) only
with parentheses, `dyn (A + B)`.

**Recommendation:** (a), with `+` binding tighter than `&`, so
`&dyn A + Send` means a reference to `dyn A + Send`. (Rust needs
parentheses there because of lifetime bounds; Xero has none.)

**Before 1.0:** no (it is an error today), but the syntax should be
settled with item 9.

### 12. Generic arguments in expressions

**Now:** in an expression, `name<...>` is read as generic arguments when
what is between `<` and `>` parses as types and the next token is `(`,
`.`, `{`, `,` or `)`; otherwise the parser backtracks to a comparison.

* `two(a < b, c > (d))` is read as a call of `a<b, c>` with argument `d`,
  and fails with "function `two` takes 2 argument(s), but 1 were given".
* `let f = gen<i32>` (a generic function as a value) fails with
  "comparison operators cannot be chained", while `apply(gen<i32>, 3)`
  works, and the compiler's own hint for `let f: fn(i32) -> i32 = gen`
  says "e.g. `gen<i32>`".

**Options:** (a) keep `<...>` and specify the rule; (b) a turbofish such as
`gen.<i32>` or `gen::<i32>`; (c) square brackets `gen[i32]` (conflicts
with indexing).

**Recommendation:** (a), with two changes: also accept the generic reading
before a newline, `;`, `}` and `]`, so `let f = gen<i32>` works; and make
the one ambiguous case (a comparison inside a call's arguments followed by
`>` and `(`) a compile error that asks for parentheses around the
comparison. Comparisons cannot be chained, so nothing else is ambiguous.
Write the rule into the reference.

**Before 1.0:** yes (the first change alters how existing code may parse).

### 13. `.` for every path

**Now:** `.` separates everything: modules (`fs.read`), associated items
(`Point.new`, `T.Item`, `i32.MAX`), enum variants (`Shape.Circle`) and
fields. A local variable shadows a module of the same name (`let helper =
3` makes `helper.f()` a method call on an `i32`). `xeroc test` prints test
names as `greeting::test_hello`.

**Recommendation:** keep `.`, and write the lookup order (locals, then
items and imports, then the prelude) into the reference. Change the test
report to `greeting.test_hello`, so the one place that uses `::` goes away
(the report is not covered by the compatibility policy, but `xeroc test
<filter>` users type it).

**Before 1.0:** the lookup order is already the behavior; document it. The
test name format: yes, change before 1.0.

## C. Lexical syntax

### 14. `~` is an undocumented alias for `!`

**Now:** `~x` is parsed as `!x` (bitwise not on integers, logical not on
`bool`). The reference does not mention it.

**Recommendation:** remove it, and keep `~` unused. One operator is enough.

**Before 1.0:** yes.

### 15. Attributes: `#`, `@` and `?`

**Now:** the lexer produces `#`, `@` and `?`, and the parser rejects all
three. The roadmap wants `#[inline]`, `#[cold]` and layout attributes, and
the compatibility policy wants a way to mark items deprecated.

**Options:** (a) `#[name(args)]` before an item, as in Rust; (b)
`@name(args)`, as in Python, Java and Zig's builtins.

**Recommendation:** (a): `#[inline]`, `#[cold]`, `#[repr(packed)]`,
`#[align(16)]`, `#[deprecated("use x")]`. `#` is free, and the form is
familiar to most systems programmers. Keep `@` and `?` reserved: no `?`
operator, since `try` is the one way to propagate errors.

**Before 1.0:** no (all three are errors today), but deciding the form now
lets `#[deprecated]` arrive in the first 1.x release.

### 16. Integer literals and suffixes

**Now:** `42`, `1_000`, `0xFF`, `0b1010`, `0o777`, with suffixes `i8` to
`i64`, `isize`, `u8` to `u64`, `usize`, `f32`, `f64`. Notes:

* In hex, `f32` is digits: `0xFFf32` is `0xFFF32` (as in Rust).
* An untyped literal takes its type from an `as` cast: `300 as u8` is
  "integer literal 300 is out of range for `u8`", and `-1 as u8` likewise,
  where C and Rust convert.
* There are no 128-bit types (`1u128` is a parse error).

**Recommendation:** keep the current rules and document them (the cast
rule is a feature: it catches a likely mistake). 128-bit types can be
added later.

**Before 1.0:** no.

### 17. Character literals are bytes

**Now:** `'a'` is a `u8`, and only ASCII is allowed (`'é'` is an error).
There is no `char` type.

**Options:** (a) keep `'a'` as a byte forever, and if a Unicode scalar
type is ever added, give it its own literal (`c'é'`); (b) add a `char`
type now and make `'a'` a `char`, with `b'a'` for bytes.

**Recommendation:** (a). Strings are UTF-8 bytes, and byte-level code is
what systems programs mostly need. The choice must be made before 1.0,
because `'a'` cannot change type afterwards.

**Before 1.0:** yes.

### 18. String escapes and UTF-8

**Now:** escapes are `\n \t \r \0 \\ \" \' \xNN`. `\xNN` above `\x7F` in a
string literal produces a `&str` that is not valid UTF-8 (`"\xff\xfe"`
compiles, and its `to_upper()` prints replacement characters). Slicing a
`&str` in the middle of a multi-byte character is not checked either:
`&"héllo"[0..2]` gives invalid UTF-8. There is no `\u{...}`.

**Options:** (a) promise that `&str` is always UTF-8: reject `\x80`–`\xFF`
in string literals, check character boundaries when slicing (one compare,
at run time), add `\u{...}`; (b) declare `&str` "bytes, usually UTF-8".

**Recommendation:** (a). The reference already says `&str` is UTF-8, and
string methods are easier to make correct when that is true. `\u{...}` is
additive and can come later; the other two changes reject or stop programs
that run today.

**Before 1.0:** yes.

### 19. Raw strings, byte strings and multi-line strings

**Now:** none of `r"..."`, `r#"..."#` or `b"..."` exists (each is a parse
error). A string literal may span lines, and keeps its line breaks as
written, including a `\r` from a file checked out with CRLF line endings,
so the same source can give different strings on Windows.

**Recommendation:** add `r"..."` and `r#"..."#` in 1.x (additive). Decide
now that a line break inside a literal is always `\n`, whatever the file
uses.

**Before 1.0:** the line-break rule: yes. The new literals: no.

### 20. Line breaks that end statements

**Now:** a statement ends at a line break, except after a binary operator
or before a line starting with `.`. A line that starts with an operator is
a new statement:

```xero fragment
let c = a
    - 2          // a separate statement: c == a, and `-2` is thrown away
let d = p
    || q         // a closure `|| q`, thrown away: d == p
```

Both compile without a warning. `* 2` on its own line is rejected only by
accident (it is read as a dereference).

**Options:** (a) treat a line starting with a binary operator as a
continuation; (b) keep the rule, and reject an expression statement that
has no effect (an unused arithmetic result, a closure or a literal that is
never used), with a hint to put the operator at the end of the previous
line.

**Recommendation:** (b). (a) is ambiguous for `-`, `*`, `&` and `|`, which
are also prefix operators or closures. (b) turns a silent bug into an
error.

**Before 1.0:** yes.

### 21. Format strings

**Now:** with one argument, `println("{}")` prints `{}` and
`println("{{")` prints `{{`: a single string is not a format string. With
more arguments, the first is a format string, and `{{` prints `{`.

**Recommendation:** always treat a literal first argument as a format
string, so `println("{}")` is an error (missing argument) and `{{` always
means `{`. One rule, checked at compile time.

**Before 1.0:** yes (it changes the output of existing programs).

## D. Items, patterns and methods

### 22. The `module` declaration is not checked

**Now:** `module name` at the top of a file is optional and is not
compared with anything: a file `helper.xr` that says `module wrongname`
compiles and is imported as `helper`.

**Options:** (a) check that it matches the path it is imported by; (b)
remove the declaration.

**Recommendation:** (a): a declaration that may be wrong is worse than
none, and the name is useful to readers and tools.

**Before 1.0:** yes.

### 23. Positional construction of structs with named fields

**Now:** a struct with named fields can also be built positionally:
`User(String.from("Bipul"), 25)`. (It is rejected when a field is not
visible.) Tuple structs (`struct P(i32, i32)`) do not exist.

**Options:** (a) keep; (b) remove; (c) keep, and add tuple structs.

**Recommendation:** (b). With positional construction, the order of a
struct's fields becomes part of its public API: reordering fields, which
should be harmless, breaks callers. If unnamed fields are wanted, add
tuple structs later.

**Before 1.0:** yes.

### 24. Bare enum variants in patterns

**Now:** when the value matched is an enum, a bare name in a pattern that
is one of its variants means that variant: `Red => ...` matches
`Color.Red`. Any other bare name is a binding that matches everything, so
a misspelt variant (`Grn => ...`) silently becomes a catch-all, and the
arms after it never run; that compiles without a warning today. This is not
in the reference.

**Options:** (a) require qualified names (`Color.Red`) in patterns; (b)
keep, document, and make an arm that can never match an error.

**Recommendation:** (b). The short form is pleasant, and the
unreachable-arm error catches the typo (`Grn` followed by more arms).
Also warn when a catch-all binding is capitalized like a variant.

**Before 1.0:** yes (both parts reject programs that compile today).

### 25. Extension methods (`impl i32 { ... }`)

**Now:** any module can add methods to any type, and they are visible
everywhere, whether or not the module is imported. A method added this way
silently replaces a standard one: `impl<T> Vec<T> { fn len(&self) -> usize
{ 99 } }` makes every `v.len()` return 99. Two modules that add a method
of the same name to the same type make the build fail inside LLVM
("invalid redefinition of function '<i32>.squared'") instead of reporting
an error.

**Options:** (a) keep; (b) extension methods are visible only in modules
that import the module defining them, and defining a method that the type
already has is an error.

**Recommendation:** (b). Without it, adding a method to a standard type in
a 1.x release, or adding a dependency, can change or break code in other
packages. The duplicate-definition crash is a bug to fix either way.

**Before 1.0:** yes.

### 26. Smaller gaps that can wait

All of these are errors today, so adding them later is compatible:

* struct literal shorthand `Point { x, y }` (patterns already allow it);
* enum variants with named fields (`Move { x: i32, y: i32 }`);
* `if x is Some(v) && v > 3` (bindings in a longer condition);
* loop labels (choose a form that does not start with `'`, which is taken
  by byte literals: for example `outer: loop { ... break outer }`);
* `fn main() -> Result<(), E>` (today `main` returns `()` or `i32`).

## E. Related standard library decisions

These are not syntax, but they are just as hard to change after 1.0.

### 27. `Print` and `Display`

**Now:** `println(x)` uses the `Print` trait and takes `x` by value, so
`println(name)` moves a `String` away; `println("{}", x)` uses `Display`
and borrows. A type that implements `Display` cannot be printed with
`println(x)`.

**Recommendation:** one trait. Make the one-argument form mean
`println("{}", x)`, borrowing its argument, and keep `Print` internal.

**Before 1.0:** yes.

### 28. Internal helpers in the prelude

**Now:** the prelude makes public helpers that compiler-generated code
calls: `write_str`, `write_u64`, `write_i64`, `write_f64`, `str_eq`,
`fmt__piece`, `fmt__display`, `fmt__pad`, `hash_of`, `borrow_as`, and
others. User code can call them (`write_f64(1, 2.5)` prints `2.5`).

**Recommendation:** hide them before 1.0 (a private module the compiler
reaches directly, or a visibility the compiler can see past). The
compatibility policy already excludes them, but hiding them is better than
a rule.

**Before 1.0:** yes.

## Summary of decisions needed

| # | Item | Recommendation | Before 1.0? |
|---|---|---|---|
| 1 | `own` | unreserve | no (cheap now) |
| 2 | `borrow`, `borrow mut` | remove; `&` and `&mut` only | **yes** |
| 3 | `private` | remove | **yes** |
| 4 | `move x` on copy types | make it an error | **yes** |
| 5 | `copy struct` vs `Copy` | keep the modifier; trait for bounds only; fix the hint | **yes** (confirm) |
| 6 | `drop x`, `drop { }` | keep; no `Drop` trait | **yes** (confirm) |
| 7 | `extends` | keep; fix the reference's wording | no |
| 8 | foreign functions | keep body-less `unsafe fn`; reserve `extern` | **yes** (reserve) |
| 9 | `dyn` | make it a keyword | **yes** |
| 10 | future words | reserve `extern`, `dyn`, `yield`, `macro`, `union` | **yes** |
| 11 | `dyn A + Send` | `+` list like `impl`; `&dyn A + Send` = `&(dyn A + Send)` | no (settle with 9) |
| 12 | generic args in expressions | keep `<>`; accept before newline/`;`/`}`; error on the ambiguous case | **yes** |
| 13 | `.` paths; `::` in test names | keep `.`; document lookup order; test names `a.test_x` | **yes** (test names) |
| 14 | `~` alias of `!` | remove | **yes** |
| 15 | attributes | `#[...]`; keep `@` and `?` reserved | no (decide the form) |
| 16 | integer literals | keep; document hex and `as` rules | no |
| 17 | `'a'` is a byte | keep; a future Unicode type gets its own literal | **yes** |
| 18 | `\xNN` and `&str` slicing | `&str` always UTF-8: reject `\x80`+, check boundaries; add `\u{}` later | **yes** |
| 19 | raw/byte strings; CRLF in literals | add raw strings in 1.x; line breaks in literals are `\n` | **yes** (CRLF rule) |
| 20 | lines starting with an operator | reject effect-free expression statements | **yes** |
| 21 | `println("{}")` | literal first argument is always a format string | **yes** |
| 22 | `module` declaration | check it against the import path | **yes** |
| 23 | positional construction of named structs | remove | **yes** |
| 24 | bare variants in patterns | keep; unreachable arms are errors | **yes** |
| 25 | extension methods | visible where imported; no redefinition; fix the LLVM crash | **yes** |
| 26 | shorthand, struct variants, `is ... &&`, labels, `main -> Result` | add in 1.x | no |
| 27 | `Print` vs `Display` | one trait; `println(x)` borrows | **yes** |
| 28 | internal prelude helpers | hide | **yes** |
