## Unreleased

* Fixes a use-after-free: a reference stored into a `Mutex` with `MutexGuard.set` or `Mutex.with` (also a `Mutex` inside a `Box`, `Vec`, map, struct or trait object) could outlive what it points to. The borrow checker now rejects it.

* Adds "Learn Xero", a tutorial in `docs/guide/` whose every example is compiled and run by the test suite, and `docs/COMPATIBILITY.md`, the stability policy for 1.x.
* Declares the minimum Rust version for building `xeroc`: 1.82.

The syntax freeze before 1.0 (see `docs/proposals/SYNTAX_FREEZE.md`). These changes are breaking:

* Removes `borrow x`/`borrow mut x` (write `&x`/`&mut x`), the `private` keyword (items are private unless `pub`), `~` as a synonym of `!`, and building a struct with named fields positionally (`Point(1, 2)`).
* Reserves `dyn` as a keyword and `extern`, `yield`, `macro`, `union`, `#[...]`, `@` and `?` for later; `own` is an ordinary name again.
* Changes `&str` to always be valid UTF-8: `\x80`-`\xFF` escapes are rejected in string literals, and slicing a `&str` inside a character panics. Line breaks inside string literals are always `\n`.
* Rejects statements that do nothing (a line starting with `- 2` was silently a separate statement), an `if` without `else` used as a value, and a generic call that can be misread as two comparisons.
* Changes printing: `println(x)` (and `print`, `eprint`, `eprintln`, `format`) borrows `x` and formats it with `Display`; the `Print` trait is removed (implement `Display`). A literal first argument is always a format string, so `println("{}")` is an error; write `{{` and `}}` for braces.
* Rejects `move x` on a copy type, a `module` declaration that does not match the file's import path, and a match arm that can never match (including `_` after arms that cover every case, and an arm after a misspelt variant, which is a catch-all binding).
* Changes extension methods (an `impl` for another module's type or a built-in type): they are visible only where their module is imported, and cannot replace an existing method.
* Hides the prelude's internal helpers from user code; test names are written `module.test_name`.

* Changes error messages: they point at the right place, add notes (where a value was moved or borrowed, the declared return type) and `help:` lines with the fix (`let mut x`, `&v`, `.clone()`, `Some(x)`, the missing match arms, the import to add), suggest similar names, and no longer show internal names. The language server shows the help too.
* Adds lexical scopes to debug information (shadowed variables are told apart) and shows enums with their variant and fields in the debugger.

* Fixes leaks when `try`, `return`, `throw`, `break` or `continue` leaves in the middle of a struct, array or tuple literal or a call's arguments: the values already built are dropped.
* Fixes the compiler hanging on polymorphically recursive types (`struct L<T> { next: Option<Box<L<(T, T)>>> }`); they are now an error.
* Adds assigning a struct field again after moving it out (`d.s = f(d.s)`), and moving a closure's captures out one at a time.
* Adds generic functions as values with explicit type arguments at the end of an expression (`let f = id<i32>`), or inferred from the expected function type.
* Changes float printing: the shortest digits that read back as the same value, in full (`1e20` printed `inf`, `1e-7` printed `0.0`); `{:.N}` rounds the exact value half to even; `math.sqrt` is correctly rounded.
* Adds `Display` for `Result`, `contains` on `Vec` and slices, and `rev()` on ranges and slice iterators (`DoubleEndedIterator`).
* Fixes a dependency's own `import` lines resolving in the depending project; files inside a project now use its modules and dependencies, and diagnostics show project-relative paths.
* Changes two methods with the same name for the same type in different modules from an LLVM crash to an error; a discarded future is now an error where it is discarded; `return 5` in a function without a result type is an error.
* Fixes type inference for named functions passed as closures, `fold(0, ...)` over `usize`, and array literals passed as slices.

* Adds `dyn Trait + Send` and `+ Sync`, and closures as trait objects (`Box<dyn Fn(i32) -> i32>`, `Box<dyn FnOnce() + Send>`): a job queue of boxed closures can now feed worker threads.
* Changes how a future is judged `Send`/`Sync`: by everything it keeps across an `.await`, not only by its arguments.
* Adds `async -> T { ... }` blocks, in which `try`, `throw` and `return` work.
* Adds moving struct fields one at a time inside `async fn`s.
* Adds associated constants as array lengths: `[u8; Self.SIZE]`, `[T; Buf.N]`.

## 0.10.0

* Adds `xero.lock`: the exact commit of every git dependency (and the whole dependency graph), written on the first build and used by later builds; `xeroc update [name]` moves git dependencies to the newest commit of their rev, and `--locked` (for CI) fails instead of changing the lock. A cached build needs no git.
* Restricts what a dependency's `xero.toml` may say: dependency names must be plain names, git URLs use only the https, http, ssh, git and file transports and may not look like options, and a git dependency's path dependencies must be inside its repository.
* Adds async networking to `std.net`: `AsyncTcpListener`, `AsyncTcpStream` (`connect`, `read`, `write`, `write_all`, `write_str`, `read_to_end`, ...) and `AsyncUdpSocket`, driven by a reactor thread, so one thread can serve many connections with `std.task`.
* Fixes `try` and `throw` inside `async fn`s, which produced invalid code.
* Fixes `xeroc fmt` refusing a file without a final line break.
* Adds `xeroc lsp`, a language server: errors as you type (for unsaved text, across a project), go to definition, hover with types and doc comments, completion, document outline and formatting. It never fetches dependencies. `editors/vscode` has a VS Code extension with syntax highlighting.
* Fixes large programs being rejected as having "too many generic instantiations"; runaway generic recursion is now caught in milliseconds.
* Changes how large values (more than two pointers) are compiled: they are built in place and passed by pointer instead of as LLVM aggregate values. Async code holding buffers of a few KB now compiles in about a second instead of minutes, and a 64 KB local array no longer crashes LLVM.
* Changes the main thread's stack on Windows to 8 MB, as on Linux and macOS (it was 1 MB).
* Adds the license files: Xero is MIT OR Apache-2.0.

## 0.9.0

* Adds the `Send` and `Sync` traits: `spawn` and `thread.start` require what they take (and return) to be thread-safe. The compiler decides both from a type's parts; raw pointers and `dyn` objects are neither, and a type built on them opts in with `unsafe impl Send for T {}` (the only use of `unsafe impl`). `Vec`, `Box`, `VecDeque`, `Mutex`, `Channel` and `Atomic` state their thread safety this way. Errors name the variable and the field that is not thread-safe.
* Adds `std.net`: `TcpListener` (`bind`, `accept`, `incoming`), `TcpStream` (`connect`, `read`, `write`, `write_all`, `read_to_string`, `shutdown_write`, ...), `UdpSocket` (`bind`, `send_to`, `recv_from`) and `SocketAddr`/`Ipv4Addr`, over IPv4 on Linux (system calls), macOS and Linux with libc, and Windows (Winsock). `localhost` works; other host names are not resolved yet.
* Adds `io.Error`, the one error type for everything that asks the operating system (`fs`, `env`, `process`, `io`, `net`), with `code`, `message` and `is_not_found`; `fs.Error` is the same type. `io.read_into` and `io.write_all` return it instead of a raw `errno`.
* Changes `thread.sleep_ms(ms)` to `thread.sleep(Duration)`, and renames `mem.realloc_array` to `mem.realloc`; removes `io.exit_process` (use `process.exit`).
* Adds lookups by borrowed key to `TreeMap` (a `String`-keyed map takes a `&str`), and `Channel.is_empty`.
* Changes the errors for a misplaced `spawn`, `async` or `.await`, which wrongly said those were not implemented.
* Fixes printing the same `&str` twice with format arguments failing to borrow-check.
* Fixes several examples in the language reference.

## 0.8.0

* Adds `xeroc fmt`, a formatter: it keeps line breaks and comments and sets indentation, spacing and blank lines; `--check` reports unformatted files. Formatting is checked never to change a program's tokens. The repository's own code is formatted with it.
* Adds debug information with `-g`: gdb and lldb can break on functions, step by source line, show backtraces, and print arguments and locals with their types (structs by field, arrays, `&str`, enums by name). CodeView and a `.pdb` on Windows; a `.dSYM` on macOS.
* Adds `process.run_with_input`, which pipes input into a program while collecting its output; a program that stops reading early is fine.
* Adds `env.set_var` and `env.remove_var`, seen by `env.var` and by the programs `std.process` starts.
* Adds `Metadata.modified()`: when a file last changed.
* Changes `time.sleep_async` to share one timer thread among all sleeping tasks instead of starting a thread per sleep.
* Adds moving a field out of a function's result: `run(...).unwrap().stdout`; the rest of the result is dropped at once.
* Adds `Vec.swap_remove`.
* Fixes calling a method on a module constant: `os.NAME.len()`.
* Changes the libc OS layer (macOS, and Linux with `--libc`) to use `stat` (`statx` on Linux), which also gives sizes of files that cannot be opened.

## 0.7.0

* Adds projects: `xeroc new <name>` (or `--lib`) creates a directory with a `xero.toml` manifest, `src/` and `tests/`; inside it `xeroc build`, `run`, `check` and `test` need no file name, and `build` writes `build/<name>`.
* Adds dependencies in `xero.toml`, by path or by git URL and tag (fetched into `build/deps`), imported by the package's name (`import geometry`, `import geometry.shapes`).
* Adds `xeroc test`: every `fn test_...()` in `tests/*.xr` runs in its own process with overflow checks and is reported as ok or FAILED with its output; `xeroc test name` filters. Adds `assert_eq` and `assert_ne`, which show both values.
* Adds moving fields out of a struct or tuple one at a time: after `take(out.stdout)` the other fields stay usable and are destroyed at the end of the scope.
* Adds the `Copy` trait (for bounds; implemented by the compiler for copy types) and the `Clone` trait with `clone()`, implemented for the standard types and derived for every `copy` type, plus `Vec.extend_from_slice` and slice `to_vec`.
* Adds associated constants: `const NAME: Type = value` in impls and traits (with optional defaults), used as `Type.NAME`, `Self.NAME` or `T.NAME`; any type, structs included.
* Adds `MIN`, `MAX` and `BITS` to the integer types, `MAX`, `MIN_POSITIVE` and `EPSILON` to the float types, and the integer methods `wrapping_*`, `checked_*`, `overflowing_*` and `saturating_*` (add, sub, mul), `pow`, `abs` and `signum`.
* Adds overflow checks: integer `+`, `-` and `*` panic on overflow below `-O2` (and in tests); `--overflow-checks` and `--no-overflow-checks` choose explicitly. The standard library always wraps.
* Adds `TreeMap<K, V>`, an ordered map, and `VecDeque<T>`, a double-ended queue, to `std.collections` and the prelude.
* Changes method lookup on a reference receiver to try `&self` methods of the referenced type first, so traits can be implemented for references; adds `Eq` and `Ord` for `&T`, so `Vec<&String>.sort()` works.
* Changes `Option<&T>`, `Option<Box<T>>` and `Option<fn(...)>` to the size of one pointer.
* Changes failed bounds, slice and division checks to print a panic message (`panic: index out of bounds`) instead of exiting silently.
* Fixes a generic call whose result is discarded inferring its type parameters as `()`, which let calls skip their trait bounds.
* Fixes calls that pass a `&mut` collection holding references, plus other references, being rejected when those other references could not be stored in it (sorting a `Vec<&String>`).

## 0.6.0

* Adds format strings: `format("{} of {}", a, b)` returns a `String`, and `print`, `println`, `eprint` and `eprintln` take arguments too. The string is checked at compile time: `{}`, `{0}`, width and alignment (`{:>8}`, `{:-^20}`, `{:05}`), precision (`{:.2}`) and `{:x}`, `{:X}`, `{:b}`, `{:o}`. A wrong number of arguments is a compile error.
* Adds the `Display` trait, used by `{}`; it is implemented for numbers, `bool`, `str`, `String`, `Option` and references, and your types can implement it.
* Adds `std.collections` with `HashMap<K, V>` (`insert`, `get`, `get_mut`, `remove`, `contains_key`, `get_or_insert_with`, `iter`, `keys`, `values`, `map[&key]`) and `HashSet<T>`. A `HashMap<String, V>` is searched with a `&str`.
* Adds the `Hash` trait and `Hasher`, implemented for integers, `bool`, `str`, `String`, references and tuples, and `Borrow` for lookups by a borrowed form.
* Adds `std.time`: `Duration`, `Instant` (`now`, `elapsed`), `sleep`, `since_epoch`, and `sleep_async` for async code.
* Adds `std.process`: `run` waits for a program and collects its output and exit code, `status` runs one with this program's input and output, and `exit`.
* Adds directories to `std.fs`: `create_dir`, `create_dir_all`, `remove_dir`, `remove_dir_all`, `read_dir`, `rename`, `metadata` (`is_file`, `is_dir`, `len`), `exists`, `is_file`, `is_dir`, `parent` and `join`.
* Adds environment variables and the current directory to `std.env`: `var`, `vars`, `current_dir` and `set_current_dir`.
* Adds string methods: `find`, `rfind`, `contains`, `starts_with`, `ends_with`, `trim`, `trim_start`, `trim_end`, `split`, `split_once`, `split_whitespace`, `lines`, `bytes`, `replace`, `repeat`, `to_upper`, `to_lower`, `to_string`, `parse_int` and `parse_float`, and `String` `+` and `+=` with a `&str`.
* Adds `Option` and `Result` helpers: `map`, `and_then`, `unwrap_or_else`, `or`, `filter`, `as_ref`, `as_mut`, `take` and `map_err`.
* Adds `Ord` for `str` and `String`, so lists of names can be sorted.
* Adds the `Deref` and `DerefMut` traits: methods of `str` work on a `String`, of slices on a `Vec`, and of `T` on a `Box<T>`, and `&String` is accepted where a `&str` is expected.
* Adds `async { }` and `async move { }` blocks.
* Adds `+=` and the other compound assignments on move-only types, through the `AddAssign` family of traits or as `a = a + b`.
* Adds bounds on associated types: `I: Iterator<Item = i32>` and `impl Iterator<Item = i32>`.
* Adds `where` clauses that bound the enclosing impl's parameters on one method.
* Lets items from `iter_mut()` outlive the next call, so several can be held or collected at once; adds the `rebind` intrinsic that makes this possible.
* Infers the type of an untyped literal from a trait bound: `m.get(&10)` on a map with `i64` keys.
* Infers the element type of `&[]` from the slice it is passed as.
* Changes "no method found" errors to name the unmet bound when the method exists for other type arguments.

## 0.5.0

* Adds generic traits with default type arguments (`trait Mul<Rhs = Self>`) and associated types (`type Item`, written `T.Item` and `Self.Item`).
* Adds static functions in traits, called as `T.zero()` or `Self.name()`.
* Changes the arithmetic operator traits to take the right operand's type and an `Output` type, so `vector * 2.0` and a `Vec2 * Vec2 -> f64` dot product can both be defined.
* Adds `Index` and `IndexMut`: `a[i]` on your own types, and `v[i]`, `v[i] = x` and `&mut v[i]` on `Vec`.
* Adds slicing a `Vec` or `String` with ranges: `&v[1..3]`.
* Adds the `Iterator` trait with `map`, `filter`, `enumerate`, `take`, `skip`, `zip`, `chain`, `fold`, `for_each`, `count`, `last`, `any`, `all`, `find`, `position`, `min`, `max`, `sum` and `collect`.
* Adds `for` loops over any iterator, and `for x in &v`, `for x in &mut v` and `for x in v` on `Vec`.
* Adds ranges as values (`(1..=10).map(|x| x * x).sum()`), and `iter()` and `iter_mut()` on slices and arrays.
* Adds struct patterns: `let Point { x, y } = p`, `Point { x: 0, .. } => ...`.
* Adds bindings inside `|` patterns: `Ok(s) | Err(s) => s`.
* Adds `impl Trait` return types, so functions can return closures (`-> impl Fn(i32) -> i32`) and iterators.
* Adds trait objects: `&dyn Trait`, `&mut dyn Trait` and `Box<dyn Trait>`, with methods called through a vtable.
* Adds `async fn` and `.await`, compiled to state machines with no allocation and no required runtime.
* Adds `Future`, `Poll`, `Context` and `Waker` to the prelude, and `std.task` with `block_on`, `yield_now`, `join` and a single-threaded `Executor`.
* Adds LLVM and lld inside `xeroc` (the `llvm` cargo feature, used by the release builds): no clang install is needed, and Linux executables and WebAssembly modules link without any other tool.
* Changes comparisons between two references to compare the values they refer to.
* Fixes the borrow checker treating every `&mut` argument of a type with references as storing a `&mut Context`.

## 0.4.0

* Adds Xero's own runtime on Linux: programs make system calls directly and no longer use the C library, so executables are small and static ("hello, world" is about 9 KB) and run on any Linux system of the same architecture.
* Adds the runtime's memory allocator (built on `mmap`, with an arena per thread), threads (`clone` and futexes) and program entry point.
* Adds cross-compiling Linux executables for ARM64 and RISC-V (`--target aarch64-linux`, `--target riscv64-linux`) with only `lld` installed.
* Adds `--libc` and `--no-libc`; a program that declares C functions is linked with the C library automatically.
* Adds `std.fs`: `File` (`open`, `create`, `append`, `read`, `read_all`, `read_to_string`, `write`, `write_str`), closed when destroyed, plus `read_to_string`, `read`, `write`, `remove` and a printable `Error`.
* Adds `std.env` with `args`, `arg` and `arg_count`.
* Adds `std.os` with `NAME`, `ARCH` and `POINTER_BITS`.
* Adds `String.from_utf8`, `as_bytes`, `into_bytes` and `std.string.is_utf8`.
* Adds the `syscall` intrinsic for raw Linux system calls, and `os_argc`/`os_argv`.
* Changes `std.io` functions to return positive `errno` values as errors.
* Changes threads to get 8 MiB stacks on every OS (macOS and Windows defaulted to 512 KiB and 1 MiB).
* Fixes `%` on floating-point values computed at run time failing to link on Linux.
* Fixes `std.io.read_into` failing to compile.

## 0.3.0

* Adds threads: `spawn { ... }` runs a block on a new OS thread and returns a handle whose `join()` gives the block's value.
* Adds scoped threads: a thread is joined when its handle is destroyed, so it can borrow local variables, and data races are compile errors.
* Adds `spawn move { ... }`, which moves the values a thread uses into it.
* Adds `std.sync`: `Mutex<T>` (with `lock()` guards and `with`), `Channel<T>` (`send`, `recv`, `try_recv`, `close`), `Atomic<T>` and `AtomicBool`.
* Adds `std.thread` with `start`, `sleep_ms` and `yield_now`; threads use POSIX threads on Linux and macOS and `kernel32` on Windows.
* Adds `FnOnce` closures: a `move` closure that moves a captured value out can be called once, and `FnOnce(A) -> R` bounds accept any closure.
* Adds atomic intrinsics `atomic_load`, `atomic_store`, `atomic_swap`, `atomic_add`, `atomic_sub`, `atomic_cas` and `fence`.
* Infers the element type of literal arrays (`[0; 4]`) from later use.
* Allows patterns to move out of temporaries: `while ch.recv() is Some(job)`.
* Changes `forget` to require `unsafe`.
* Fixes `Box.new(&local)` and values sent into a channel not keeping their data borrowed.
* Fixes values with a `drop` block being destroyed after data they borrow.
* Fixes enums whose only fields are zero-sized, such as `Option<()>`, failing to compile.

## 0.2.0

* Adds closures: `|a, b| a + b`, `|x: i32| -> i32 { ... }` and `move |x| ...`, captured by reference (`&mut` when mutated) or by value.
* Adds `Fn(A) -> R` and `FnMut(A) -> R` bounds; generic functions taking closures are specialized per closure and inlined.
* Adds function pointer types `fn(A) -> R`: named functions and closures without captures can be stored, passed and returned.
* Adds calling closures stored in struct fields: `self.on_click(x)`.
* Adds operator traits `Eq`, `Ord`, `Add`, `Sub`, `Mul`, `Div`, `Rem` and `Neg`, so `==`, `<`, `+` and the rest work on your own types, plus `Ordering` and `compare`.
* Adds slicing with ranges: `&arr[1..3]`, `&text[7..]`, `&v[..n]`, `&arr[a..=b]`, including `&mut` slices.
* Adds references inside structs and enums (`struct Parser { input: &str }`) without lifetime annotations.
* Adds `Vec` methods `map`, `filter`, `for_each`, `any`, `all`, `count`, `position`, `sort_by` and `sort`.
* Infers the type of untyped literals from later use: `let mut total = 0` becomes `u64` after `total += x` with `x: u64`.
* Fixes references read out of containers or returned from functions not keeping their data borrowed, which could allow a dangling reference.
* Fixes `v.push(&local)` into a `Vec<&T>` from an inner scope not being rejected.
* Fixes `&mut` call arguments skipping the mutability check.

## 0.1.0

* Initial release of Xero and its compiler, `xeroc`, which generates native code through LLVM.
* Adds structs, enums with data, tuples, arrays, slices, `&str` and type aliases.
* Adds traits with default methods and supertraits (`extends`), generics with bounds and `where` clauses, and extension methods on any type.
* Adds `if`, `match` with exhaustiveness checking, `if x is Pattern`, `for`, `while`, `loop`, `break` and `continue`.
* Adds compile-time ownership, moves and borrow checking that rejects use after move, aliased mutation and dangling references.
* Adds deterministic destruction with `drop` blocks, and `copy` types.
* Adds error handling with `Result`, `Option`, `try`, `throw` and `catch`.
* Adds modules with `import`, `pub` visibility, `const`, `static` and `static mut`.
* Adds `unsafe` blocks, raw pointers, C interop (including variadic functions), `export fn`, inline `asm` and `volatile_load`/`volatile_store`.
* Adds the standard library: `print`/`println`, `Vec`, `String`, `Box`, `std.math` and `std.io`.
* Adds compilation for Linux, macOS, Windows, WebAssembly and bare-metal ARM and RISC-V.
* Adds one-command installers for Linux, macOS (`install.sh`) and Windows (`install.ps1`), which verify checksums and install clang when it is missing.
* Requires clang from LLVM 15 or newer, and reports a clear error when only an older clang is installed.
