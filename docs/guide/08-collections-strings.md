# 8. Collections and strings

## Two kinds of string

Xero has two string types, and the difference follows from chapter 5:

* `String` **owns** its text. It lives in heap memory, can grow and change,
  and frees its memory when it is destroyed.
* `&str` **borrows** text that is stored somewhere else: in a `String`, or
  in the program itself, as string literals are. It cannot change the text.

Functions that only read text take a `&str`; that accepts both literals and
borrowed `String`s. Functions that build or keep text use `String`.

```xero
// strings.xr
fn initial(name: &str) -> &str {
    &name[0..1]
}

fn main() {
    let literal: &str = "world"
    let mut owned = String.from("hello")     // a String with a copy of the text
    owned.push_str(", ")
    owned += literal
    owned.push_byte('!')
    println(owned)
    println(owned.len())                     // in bytes
    println(initial(literal))
    println(initial(&owned))                 // a &String works as a &str
    let built = format("{}-{}", literal, 42)  // format returns a String
    println(built)
    let back: &str = built.as_str()
    println(back)
}
```

```text
hello, world!
13
w
h
world-42
world-42
```

Text is UTF-8, and `len()` counts bytes, not letters: `"héllo".len()` is 6.
Slicing with `&s[a..b]` takes bytes `a` to `b`. A `&str` is always valid
UTF-8, so a slice that would cut a character in two stops the program:

```xero
// cut.xr
fn main() {
    let word = "héllo"
    println(&word[0..1])
    println(&word[0..2])
}
```

```console
$ xeroc run cut.xr
h
panic: string slice range is not on a character boundary (inside a multi-byte UTF-8 character)
```

`find` and the other methods return byte positions that are safe to slice
at.

### String methods

```xero
// string_methods.xr
fn main() {
    let s = "  The quick brown fox  "
    let t = s.trim()
    println(t)
    println(t.to_upper())
    println(t.contains("quick"))
    println(t.starts_with("The"))
    println("{}", t.find("quick"))
    println(t.replace("quick", "slow"))
    for word in t.split_whitespace() {
        print("[{}]", word)
    }
    println("")
    if "key=value".split_once("=") is Some((k, v)) {
        println("{} -> {}", k, v)
    }
    let n = "42".parse_int().unwrap()
    println(n + 1)
    println("ab".repeat(3))
    for line in "one\ntwo".lines() {
        println(line)
    }
}
```

```text
The quick brown fox
THE QUICK BROWN FOX
true
true
Some(4)
The slow brown fox
[The][quick][brown][fox]
key -> value
43
ababab
one
two
```

The whole list (`split`, `rfind`, `ends_with`, `trim_start`, `bytes`,
`parse_float`, ...) is in the
[reference](../LANGUAGE.md#10-the-standard-library). Methods that return
parts of a string, such as `trim` and `split`, return `&str`s that borrow
the original: no copying.

### Formatting

`format`, `print` and `println` accept options inside the braces:

```xero
// format.xr
fn main() {
    println("[{:>6}] [{:<6}] [{:^6}]", 1, 2, 3)
    println("[{:*^9}]", "mid")
    println("{:.2} {:08.3}", 3.14159, 2.5)
    println("{:x} {:X} {:b} {:o}", 255, 255, 5, 8)
    println("{:05}", -42)
    println("{0} and {0} again; {{braces}}", "this")
}
```

```text
[     1] [2     ] [  3   ]
[***mid***]
3.14 0002.500
ff FF 101 10
-0042
this and this again; {braces}
```

`{:>6}` aligns right in 6 columns, `<` left and `^` centered, `{:*^9}` pads
with `*`, `{:.2}` shows two digits after the point, `{:05}` pads a number
with zeros, `{:x}` is hexadecimal and `{0}` is the first argument again.
The format string is checked when the program compiles.

## Slices

A slice, `&[T]`, borrows a run of elements stored somewhere else: in an
array, a `Vec`, or another slice. It is a pointer and a length. A function
that takes a slice works with all of them:

```xero
// slices.xr
fn sum(values: &[i32]) -> i32 {
    let mut total = 0
    for v in values {
        total += *v
    }
    total
}

fn main() {
    let array = [1, 2, 3, 4, 5]
    println(sum(&array))
    println(sum(&array[1..3]))         // elements 1 and 2
    println(sum(&array[3..]))          // from 3 to the end
    let v = array.to_vec()
    println(sum(&v[..2]))              // the first two
}
```

```text
15
5
9
3
```

## `Vec`: a growable list

```xero
// vec.xr
fn main() {
    let mut v: Vec<i32> = Vec.new()
    v.push(30)
    v.push(10)
    v.push(20)
    println(v.len())
    println(v[0])
    v[0] = 35
    v.sort()
    for x in &v {
        print("[{}]", x)
    }
    println("")
    println("{}", v.pop())
    println("{}", v.get(5))
    v.insert(0, 5)
    v.remove(1)
    println(v.len())
    for x in &mut v {
        *x *= 2
    }
    println(v[0] + v[1])
}
```

```text
3
30
[10][20][35]
Some(35)
None
2
50
```

`v.contains(&35)` tells whether a value is in a vector or slice. The type of
the elements is needed when the vector is created:
`Vec<i32>.new()`, or `Vec.new()` with the type written on the variable, as
here. `v[i]` panics when `i` is out of bounds; `v.get(i)` returns an
`Option` instead.

`for x in &v` borrows the elements one by one; `for x in &mut v` borrows
them so they can be changed; and `for x in v` moves them out of the vector,
which is destroyed in the process.

## Maps and sets

The prelude has four more collections:

| Type | What it is |
|---|---|
| `HashMap<K, V>` | a map from keys to values, in no particular order |
| `TreeMap<K, V>` | a map that keeps its keys sorted |
| `HashSet<T>` | a set of values, each at most once |
| `VecDeque<T>` | a queue that can grow and shrink at both ends |

Here they are, counting words:

```xero
// word_count.xr
fn main() {
    let text = "the cat and the hat and the bat"
    let mut counts: HashMap<String, i32> = HashMap.new()
    for word in text.split_whitespace() {
        *counts.get_or_insert_with(word.to_string(), || 0) += 1
    }
    println(counts["the"])                   // a &str finds a String key
    println(counts.contains_key("dog"))
    if counts.get("cat") is Some(n) {
        println("cat: {}", n)
    }

    // the same counts, sorted by word
    let mut sorted: TreeMap<String, i32> = TreeMap.new()
    for (word, n) in counts.iter() {
        sorted.insert(word.clone(), *n)
    }
    for (word, n) in sorted.iter() {
        println("{:>4} {}", n, word)
    }

    let mut letters: HashSet<u8> = HashSet.new()
    for b in text.bytes() {
        letters.insert(b)
    }
    println(letters.len())                   // distinct bytes, the space included

    let mut queue: VecDeque<i32> = VecDeque.new()
    queue.push_back(2)
    queue.push_back(3)
    queue.push_front(1)
    while queue.pop_front() is Some(x) {
        print(x)
    }
    println("")
}
```

```text
3
false
cat: 1
   2 and
   1 bat
   1 cat
   1 hat
   3 the
9
123
```

`get_or_insert_with(key, || 0)` returns a reference to the value for `key`,
inserting 0 first if the key is new, and `*... += 1` increases it. (`|| 0` is
a closure that returns 0, called only when the key is missing.)

Keys of a `HashMap` or `HashSet` need the `Hash` and `Eq` traits, and keys of
a `TreeMap` need `Ord`. Numbers, strings, and tuples of them have all three;
your own types can implement them.

Next: [Modules and projects](09-modules-projects.md).
