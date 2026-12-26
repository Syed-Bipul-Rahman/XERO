# 9. Modules and projects

This chapter shows how a program is split into modules, and then builds a
small program in two parts: a library, `textstats`, that finds the most
frequent words of a text, and a program, `wordfreq`, that uses it on a
file.

## Modules

Every source file is a **module**. A module uses the items of another with
`import`, and decides which of its own items others may use with `pub`:
everything else is private to the file.

Here is a program in two files, in a directory `convert`:

```xero
// convert/temperature.xr
module temperature

pub fn to_fahrenheit(celsius: f64) -> f64 {
    celsius * scale() + 32.0
}

fn scale() -> f64 {
    9.0 / 5.0
}
```

```xero
// convert/main.xr
import temperature

fn main() {
    println(temperature.to_fahrenheit(100.0))
}
```

```console
$ xeroc run convert/main.xr
212.0
```

`import temperature` loads `temperature.xr` from the directory of the main
file, and binds the name `temperature`: the module's items are used as
`temperature.to_fahrenheit`. `module temperature` at the top of the file
names the module. It is optional, but if it is there it must match the
path the module is imported by: the compiler checks it.

`scale` is not `pub`, so only `temperature.xr` can use it:

```xero
// convert/main.xr
import temperature

fn main() {
    println(temperature.scale())
}
```

```console
$ xeroc check convert/main.xr
error: `scale` is private to module `temperature`
  --> convert/main.xr:5:25
  |
5 |     println(temperature.scale())
  |                         ^^^^^

error: could not compile due to 1 previous error
```

Struct fields are private too, unless they are marked `pub`. That lets a
module change how a type works inside without breaking the code that uses
it.

There are three forms of `import`:

```xero fragment
import std.fs                    // binds `fs`: fs.read_to_string(...)
import std.net.{TcpStream}       // binds the listed items directly
import convert.temperature as t  // loads convert/temperature.xr, binds `t`
```

Modules of the standard library start with `std.`; the prelude (`println`,
`Vec`, `HashMap`, `Option`, ...) needs no import.

## A library

Create the library with `xeroc new --lib`:

```console
$ xeroc new --lib textstats
created library `textstats` in textstats/
    cd textstats && xeroc test
$ cd textstats
$ rm tests/basics.xr
```

A library has a `src/lib.xr` instead of a `src/main.xr`, and no `main`
function. Its first module handles single words:

```xero
// src/words.xr
module words

/// `word` in lower case, without punctuation around it.
pub fn normalize(word: &str) -> String {
    strip_punctuation(word).to_lower()
}

fn strip_punctuation(word: &str) -> &str {
    let mut start: usize = 0
    let mut end = word.len()
    while start < end && is_punctuation(word.byte_at(start)) {
        start += 1
    }
    while end > start && is_punctuation(word.byte_at(end - 1)) {
        end -= 1
    }
    &word[start..end]
}

fn is_punctuation(b: u8) -> bool {
    b == '.' || b == ',' || b == '!' || b == '?' || b == ';' || b == ':'
}
```

Only `normalize` is `pub`; the two helper functions are private.

`src/lib.xr` is the library's main module, the one that `import textstats`
loads:

```xero
// src/lib.xr
module textstats

import textstats.words

/// The `n` most frequent words of `text`, with their counts.
pub fn top_words(text: &str, n: usize) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap.new()
    for w in text.split_whitespace() {
        *counts.get_or_insert_with(words.normalize(w), || 0) += 1
    }
    let mut list: Vec<(String, usize)> = Vec.new()
    for (word, count) in counts.iter() {
        list.push((word.clone(), *count))
    }
    // most frequent first; equally frequent words in alphabetical order
    list.sort_by(|a, b| if a.1 != b.1 { compare(b.1, a.1) } else { compare(&a.0, &b.0) })
    while list.len() > n {
        list.pop()
    }
    list
}
```

`import textstats.words` loads `src/words.xr` of the package `textstats`,
and binds the name `words`. A library imports its own modules with its
package name in front, as every user of the library does.

A test file imports what it tests:

```xero
// tests/words.xr
import textstats
import textstats.words

fn test_normalize() {
    assert_eq(words.normalize("Hello,").as_str(), "hello")
}

fn test_top_words() {
    let top = textstats.top_words("a b a c b a", 2)
    assert_eq(top.len(), 2)
    assert_eq(top[0].0.as_str(), "a")
    assert_eq(top[1].1, 2)
}
```

```console
$ xeroc test
test words.test_normalize ... ok
test words.test_top_words ... ok

2 passed, 0 failed
```

## A program with a dependency

Now the program. Create it next to the library:

```console
$ cd ..
$ xeroc new wordfreq
created program `wordfreq` in wordfreq/
    cd wordfreq && xeroc run
$ cd wordfreq
$ rm src/greeting.xr tests/greeting.xr
```

Dependencies are listed in `xero.toml`:

```toml
# xero.toml
[package]
name = "wordfreq"
version = "0.1.0"

[dependencies]
textstats = { path = "../textstats" }
```

The program reads the file named on its command line:

```xero
// src/main.xr
import std.env
import std.fs
import textstats

fn main() {
    let path = env.arg(1) catch {
        eprintln("usage: wordfreq <file>")
        return
    }
    let text = fs.read_to_string(path) catch e {
        eprintln("{}: {}", path, e)
        return
    }
    for (word, count) in textstats.top_words(text.as_str(), 3) {
        println("{:>3} {}", count, word)
    }
}
```

`env.arg(1)` is the first argument, or `None`. `eprintln` prints to the
standard error stream. Arguments for the program go after `--`:

```console
$ echo "The cat sat. The cat ran! The dog sat, then ran." > poem.txt
$ xeroc run -- poem.txt
   updated xero.lock
     textstats: added (path ../textstats)
  3 the
  2 cat
  2 ran
$ xeroc run -- missing.txt
missing.txt: no such file or directory
```

The first build of a project with dependencies writes `xero.lock`:

```console
$ cat xero.lock
# xero.lock: the exact dependencies of this project, written by xeroc.
# Commit it; do not edit it by hand (`xeroc update` moves git dependencies).
version = 1

[[package]]
name = "textstats"
path = "../textstats"
```

## Dependencies from git

A dependency can also come from a git repository, at a tag, a branch or a
commit:

```toml
[dependencies]
textstats = { git = "https://github.com/someone/textstats", rev = "v1.2.0" }
```

`xeroc build` fetches it into `build/deps`, and writes the exact commit it
got into `xero.lock`. From then on, every build uses that commit, even if the
tag or branch moves, so everyone who builds the project gets the same code.
That is why `xero.lock` should be committed with the project.

* `xeroc update` moves every git dependency to the newest commit of its
  `rev`, and `xeroc update textstats` just that one.
* `--locked` (`xeroc build --locked`, `xeroc test --locked`) fails instead
  of changing `xero.lock`. Use it in CI, so a build never silently uses
  other code than the one you reviewed.

Dependencies of dependencies are included automatically. The
[reference](../LANGUAGE.md#13-projects-tests-formatting-and-debugging)
describes the manifest and the lock file in full.

Next: [Closures and iterators](10-closures-iterators.md).
