# 6. Errors: `Result`, `try`, `throw` and `catch`

Xero has no exceptions. A function that can fail says so in its type, by
returning a `Result`, and the caller decides what to do about a failure.
Four short keywords make this convenient: `throw`, `try`, `catch`, and the
`Ok`/`Err` constructors.

## `Result`

`Result<T, E>` is an enum from the prelude with two variants: `Ok(value)`,
holding a `T`, and `Err(error)`, holding an `E`.

```xero
// result.xr
fn parse_percent(text: &str) -> Result<i64, &str> {
    let n = text.parse_int() catch {
        return Err("not a number")
    }
    if n < 0 || n > 100 {
        return Err("out of range")
    }
    Ok(n)
}

fn main() {
    for input in ["42", "250", "many"] {
        match parse_percent(input) {
            Ok(n) => println("{}%", n)
            Err(e) => println("{}: {}", input, e)
        }
    }
}
```

```text
42%
250: out of range
many: not a number
```

Like `Option`, a `Result` cannot be used as the value it may hold: the
caller has to look at it. (`parse_int` returns an `Option<i64>`, `None` when
the text is not a number; the `catch` after it is explained below.)

## `throw`

`throw e` is short for `return Err(e)`:

```xero fragment
if n < 0 || n > 100 {
    throw "out of range"
}
```

## `try`: pass the error on

Often a function cannot do anything useful about an error except report it
to its own caller. `try` does that: `try f()` gives the value inside an
`Ok`, or, for an `Err`, returns that error from the current function at
once.

```xero
// try.xr
fn parse_percent(text: &str) -> Result<i64, &str> {
    let n = text.parse_int() catch {
        throw "not a number"
    }
    if n < 0 || n > 100 {
        throw "out of range"
    }
    Ok(n)
}

/// The average of two percentages written as text.
fn average(a: &str, b: &str) -> Result<i64, &str> {
    let x = try parse_percent(a)
    let y = try parse_percent(b)
    Ok((x + y) / 2)
}

fn main() {
    println(average("40", "60"))
    println(average("40", "sixty"))
}
```

```text
Ok(50)
Err(not a number)
```

A `Result` prints as `Ok(...)` or `Err(...)`. `try` makes every place where
a function may stop early visible, which exceptions do not, and it compiles
to an ordinary branch: there is no hidden cost.

`try` also works on an `Option` in a function that returns an `Option`: a
`None` is returned at once.

## `catch`: handle the error here

`expr catch e { ... }` runs the block when `expr` is an `Err(e)` (or a
`None`, for an `Option`). The block either produces a replacement value or
leaves with `return`, `throw`, `break` or `continue`:

```xero
// catch.xr
fn parse_percent(text: &str) -> Result<i64, &str> {
    let n = text.parse_int() catch {
        throw "not a number"
    }
    if n < 0 || n > 100 {
        throw "out of range"
    }
    Ok(n)
}

fn main() {
    let mut total = 0
    for input in ["40", "x", "70", "300"] {
        let n = parse_percent(input) catch e {
            println("skipping {}: {}", input, e)
            continue
        }
        total += n
    }
    println(total)
    let fallback = parse_percent("?") catch { 50 }
    println(fallback)
}
```

```text
skipping x: not a number
skipping 300: out of range
110
50
```

Leave out the name (`catch { ... }`) when you don't need the error.

## Error types of your own

A string is fine for small programs. A library should return an enum, so its
callers can tell the errors apart, and implement `Display` so they can be
printed:

```xero
// config.xr
enum ConfigError {
    Missing(String)
    NotANumber(String)
}

impl Display for ConfigError {
    fn fmt(&self, out: &mut String) {
        match self {
            ConfigError.Missing(key) => out.push_str(format("missing `{}`", key).as_str())
            ConfigError.NotANumber(v) => out.push_str(format("`{}` is not a number", v).as_str())
        }
    }
}

/// Finds `key = number` in a text with one setting per line.
fn setting(text: &str, key: &str) -> Result<i64, ConfigError> {
    for line in text.lines() {
        if line.split_once("=") is Some((k, v)) {
            if k.trim() == key {
                let v = v.trim()
                let n = v.parse_int() catch {
                    throw ConfigError.NotANumber(v.to_string())
                }
                return Ok(n)
            }
        }
    }
    throw ConfigError.Missing(key.to_string())
}

fn main() {
    let config = "width = 4\nheight = 5\ndepth = deep"
    for key in ["width", "depth", "color"] {
        match setting(config, key) {
            Ok(n) => println("{} = {}", key, n)
            Err(ConfigError.Missing(k)) => println("no {}, using the default", k)
            Err(e) => println("error: {}", e)
        }
    }
}
```

```text
width = 4
error: `deep` is not a number
no color, using the default
```

`try` passes an error on as it is, so the error types must match. When
they don't, convert the error with `map_err`:

```xero
// map_err.xr
import std.fs

fn line_count(path: &str) -> Result<usize, String> {
    let text = try fs.read_to_string(path).map_err(|e| format("{}: {}", path, e))
    Ok(text.lines().count())
}

fn main() {
    let n = line_count("no-such-file.txt") catch e {
        println(e)
        0
    }
    println(n)
}
```

```text
no-such-file.txt: no such file or directory
0
```

`std.fs` returns errors of type `io.Error`, like every function that asks
the operating system for something. `|e| format(...)` is a *closure*, a
small function written inline (chapter 10).

## Panics: for bugs

Some errors are not something to recover from, but bugs: an index out of
bounds, a broken assumption. For those, the program *panics*: it prints a
message and stops at once.

```xero
// panic.xr
fn main() {
    let r: Result<i32, &str> = Err("boom")
    println("before")
    let n = r.unwrap()
    println("after")
}
```

```console
$ xeroc run panic.xr
before
panic: called `unwrap` on an `Err` value
```

`panic("message")` panics on purpose. `unwrap()` and `expect("message")`
panic on an `Err` or a `None`, and `assert` panics when its condition is
false. There is no way to catch a panic: it ends the whole program (with
exit code 1), and destructors do not run. Use `Result` for anything that can
go wrong in normal operation, such as a missing file or bad input, and panic
only when the program itself is wrong.

Next: [Traits and generics](07-traits-generics.md).
