# Standard library review (before 1.0)

A naming and consistency pass over every public item in `std/*.xr` (the OS
layer `std/sys/*` is internal and was not reviewed). Each section lists what
changed in this pass, and what was looked at and deliberately left alone,
with the reason. "Later" items are recommendations, not decisions.

## Conventions the library follows

These held almost everywhere and were used to judge the exceptions:

- Containers have `len` and `is_empty`; `clear`; `iter` (and `iter_mut`
  where elements can change).
- `get`/`get_mut` return an `Option`; the panicking way in is indexing
  (`v[i]`, `map[&k]`) or an explicitly named method (`Vec.at`).
- Wrappers that hold one value (`Box`, `MutexGuard`) use `get`, `get_mut`,
  `set`, and `into_inner` to take it out.
- Constructors are `new`, `with_capacity`, `from_*`; conversions are
  `as_*` (borrow, cheap), `to_*` (new value), `into_*` (consumes).
- Every operation that asks the OS for something fails with `io.Error`.
- Something that is simply absent is an `Option`; something that went wrong
  is a `Result`.

## prelude

Left alone:

- `str.parse_int` / `str.parse_float` (no general `parse`). A generic
  `parse<T>` needs a `FromStr`-style trait; the two concrete names are clear
  and can stay next to a generic `parse` when it arrives.
- `str_eq`, `borrow_as`, `hash_of`, `write_str`/`write_u64`/`write_i64`/
  `write_f64` and the `fmt__*` functions are public because the compiler or
  other modules call them. **Later:** a way to keep compiler/std helpers out
  of the public surface (or a `__` prefix convention, as `fmt__` already
  uses) before 1.0, so they are not covered by the stability promise.
- `Option` and `Result` have slightly different method sets (`Option` has
  `filter`, `or`, `as_mut`, `take`; `Result` has `map_err`, `ok`, `err`,
  `unwrap_err`). The gaps (`Result.or`, `Result.as_mut`, `Option.or_else`,
  `map_or`) are additions, which the stability promise allows later.
- `Iterator.count()` counts everything while `Vec.count(f)` counts matches
  (see std.vec).

## std.io

Changed:

- New `io.Error` (`code`, `message`, `is_not_found`, `==`, `Display`,
  `Print`) and `io.error_from(code)`: the one error type for OS operations,
  with the errno message table moved here from `std.fs`.
- `read_into` returns `Result<usize, io.Error>` (was `Result<usize, i32>`
  with a raw errno).
- `write_all` returns `Result<(), io.Error>` (was `Result<usize, i32>`; the
  count was always `bytes.len()`), matching `File.write`.
- Removed `io.exit_process`: it duplicated `process.exit` and nothing used it.

Left alone:

- No `Error.kind()` enum: `code()` plus `is_not_found()` covers what the
  library and tests need. **Later:** if more predicates are wanted, prefer a
  small `ErrorKind` enum over a growing list of `is_*` methods.
- `read_into` vs `File.read`: same operation, but `read` on a bare `fd`
  would read oddly at the call site (`io.read(0, ...)`).

## std.fs

Changed:

- `fs.Error` is now `pub type Error = io.Error` and `fs.error_from` a thin
  wrapper over `io.error_from`, so code naming them keeps compiling. (A type
  alias cannot be used as a value path, e.g. `fs.Error { ... }`, but the
  field was private, so outside code could never write that anyway.)
- `File.read`/`File.write` reuse `io.read_into`/`io.write_all`.

Left alone:

- `fs.remove` (a file) next to `remove_dir`/`remove_dir_all`. Rust calls it
  `remove_file`; `remove` is unambiguous here because directories have their
  own names.
- `fs.read(path)` returns the bytes while `File.read(buf)` fills a buffer;
  same split as Rust, and the free function is the common one.
- `fs.c_path` is public only because `std.env` uses it. **Later:** hide it
  (see "prelude" on helper visibility).
- `exists`/`is_file`/`is_dir` return `bool` and treat errors as "no"; that
  is their documented job.
- `Metadata.len` without `is_empty`: it is a file size, not a container.

## std.env

Changed: `current_dir`/`set_current_dir` name `io.Error`.

Left alone:

- `var` returns `Option` (unset or not UTF-8), not `Result`: there is
  nothing a caller can do differently between the two cases.
- `set_var`/`remove_var` panic on an invalid name: that is a programming
  error, not an environment condition.
- `entries()` is public only for `std.process`. **Later:** hide it.

## std.process

Changed: every function returns `Result<_, io.Error>` (the error type was
already `fs.Error`, now its canonical name).

Left alone: `run` (an `Output` with `status`) vs `status` (just the code);
the names read well.

## std.mem

Changed: `mem.realloc_array` renamed `mem.realloc`, to pair with `alloc` and
`dealloc` (`alloc` also takes an element count, so the `_array` suffix
suggested a difference that is not there). Only `std.vec` called it.

Left alone: `copy_values` (a `memmove` of `T`s; the name says it copies
values, not bytes).

## std.vec

Left alone:

- `at`/`at_mut` (panicking) next to `get`/`get_mut` (`Option`) and `v[i]`.
  `at` is redundant with indexing but is used throughout the tests and
  examples, and in places where an index expression does not fit (method
  chains). Keep, documented as "panics when out of range".
- `Vec.count(f)` takes a predicate while `Iterator.count()` takes none.
  `Vec` has `len` for the plain count, so there is no ambiguity in practice;
  renaming (`count_where`) was not worth breaking callers.
- `map`/`filter`/`any`/`all`/`count`/`position` take `Fn`, `for_each` takes
  `FnMut`, and the `Iterator` versions take `FnMut`. **Later:** relax the
  `Vec` methods to `FnMut`; that is a widening, so it can be done after 1.0
  without breaking anyone.

## std.string

Left alone:

- `String.equals(&str)`: `String == &str` does not type-check (`Eq` is
  `Self`-only), so `equals` is the way to compare a `String` with a literal.
  **Later:** if `Eq` gains a right-hand-side parameter like `Add<Rhs>`,
  `equals` can go.
- `push_int` without `push_uint`/`push_float`: `format` covers the rest.

## std.collections

Changed: `TreeMap.get`, `get_mut`, `contains_key` and `remove` take any
`&Q` where `K: Borrow<Q>`, like `HashMap`, so a `TreeMap<String, V>` is
looked up with a `&str` (before, it needed `&w.to_string()`).

Left alone:

- `get_or_insert_with` exists on `HashMap` only. **Later:** add it to
  `TreeMap` (an addition).
- No `iter_mut`/`values_mut` on the maps or `VecDeque`. **Later:** additions.
- `HashSet.iter` returns `Keys<T, ()>`; it works, but the type leaks the
  implementation. **Later:** a named `SetIter<T>` before 1.0 if the return
  type is to be part of the promise.

## std.math

Left alone: `pow_int(i64, u32)` duplicates `i64.pow`, and `math.abs`
duplicates the integer `abs` methods. They are generic or convenient free
functions, used in tests; harmless.

## std.thread

Changed: `thread.sleep_ms(ms: u64)` replaced by `thread.sleep(d: Duration)`,
the same as `time.sleep`, so every sleep in the library takes a `Duration`.
Nothing in the tests or examples called `sleep_ms`.

Left alone: `thread.yield_now` and `task.yield_now` share a name but do
different things (yield the OS thread vs. a future that yields to the
executor); each is right for its module.

## std.sync

Changed: `Channel.is_empty` added next to `Channel.len`.

Left alone: `Atomic.compare_exchange` returns `bool` (whether it swapped),
not Rust's `Result<T, T>`. **Later:** decide before 1.0 whether callers need
the current value on failure; changing the return type afterwards would be
breaking.

## std.time and std.task

No changes. `Duration` (`from_*`/`as_*`, `saturating_sub`, `is_zero`),
`Instant` (`now`, `elapsed`, `duration_since`), `sleep`, `sleep_async`,
`since_epoch`, and `task` (`block_on`, `join`, `yield_now`, `Executor`) are
consistent with each other.
