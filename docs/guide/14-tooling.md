# 14. Tooling

Everything in this chapter is part of `xeroc`; there is nothing else to
install.

## Formatting

`xeroc fmt` formats source code in the standard style, so that nobody has
to argue about it. Given this file:

```xero
// messy.xr
fn   area(w:f64,h:f64)->f64{
    w*h
}

fn main() {
  let a=area(2.0,  3.0)
      println(a)
}
```

```console
$ xeroc fmt --check messy.xr
messy.xr
1 file(s) need formatting: run `xeroc fmt`
$ xeroc fmt messy.xr
formatted messy.xr
$ cat messy.xr
// messy.xr
fn area(w: f64, h: f64) -> f64 {
    w * h
}

fn main() {
    let a = area(2.0, 3.0)
    println(a)
}
```

`xeroc fmt` with no file names, in a project, formats `src/` and `tests/`.
`--check` changes nothing; it lists the files that need formatting and
fails if there are any, which makes it useful in CI.

The formatter sets indentation (four spaces), spacing and blank lines, but
keeps your line breaks and comments, since a line break ends a statement in
Xero. It never changes what a program means: its output is checked to
consist of exactly the same tokens as its input.

## Editors

`xeroc lsp` is a *language server*: editors start it and talk to it using
the Language Server Protocol. It gives an editor:

* errors as you type, from the same parser, type checker and borrow checker
  as `xeroc check`, across all the files of a project;
* go to definition, also into the standard library;
* hover: the type of a variable or expression, and the signature and `///`
  comment of a function or type;
* completion: names in scope, and after `x.` the fields and methods of `x`;
* the outline of a file, and formatting.

For Visual Studio Code, the Xero repository has an extension in
[`editors/vscode`](../../editors/vscode); its README explains how to install
it. Other editors with LSP support need two things: to run `xeroc lsp` for
`.xr` files, and to know that a project's root is the directory with
`xero.toml`. In Neovim, for example:

```lua
vim.filetype.add({ extension = { xr = "xero" } })
vim.api.nvim_create_autocmd("FileType", {
  pattern = "xero",
  callback = function()
    vim.lsp.start({ name = "xeroc", cmd = { "xeroc", "lsp" },
      root_dir = vim.fs.root(0, { "xero.toml", ".git" }) })
  end,
})
```

The language server never downloads dependencies: run `xeroc build` once in
a project with git dependencies.

## Debugging

`-g` adds debug information to an executable, for gdb and lldb. Build with
`-O0` as well, or the optimizer removes many variables:

```xero
// area.xr
struct Point {
    x: i32
    y: i32
}

fn area(p: &Point, scale: i64) -> i64 {
    let w = p.x as i64
    let h = p.y as i64
    w * h * scale
}

fn main() {
    let p = Point { x: 3, y: 4 }
    println(area(&p, 2))
}
```

```console
$ xeroc build -g -O0 area.xr
$ ./area
24
```

A session in gdb looks like this (the addresses will differ; `h` has no
value yet, since line 9 has not run):

```text
$ gdb -q ./area
(gdb) break area
Breakpoint 1 at 0x40107e: file area.xr, line 8.
(gdb) run
Breakpoint 1, area (p=0x7fffffffb9a0, scale=2) at area.xr:8
8	    let w = p.x as i64
(gdb) next
9	    let h = p.y as i64
(gdb) print *p
$1 = {x = 3, y = 4}
(gdb) info locals
w = 3
h = 0
(gdb) backtrace
#0  area (p=0x7fffffffb9a0, scale=2) at area.xr:9
#1  0x000000000040111d in main () at area.xr:15
#2  0x0000000000401636 in main ()
```

Functions have their names from the source, so `break area` works, and so
do stepping, backtraces and printing variables: numbers, references,
strings, structs, arrays and enums without data are shown as values. On
Windows, `-g` writes a `.pdb` file for the Visual Studio debugger.

## Other useful options

| Command or option | What it does |
|---|---|
| `xeroc check` | all the checks, no executable: the fastest way to find errors |
| `-O0` ... `-O3`, `-Os` | optimization level; the default is `-O2` |
| `--overflow-checks` | check integer overflow even at `-O2` (chapter 2) |
| `--emit asm`, `--emit llvm` | write assembly or LLVM IR instead of an executable, to see what the compiler made of your code |
| `--target aarch64-linux` | build for another system; `xeroc targets` lists them |
| `-o <path>` | where to write the output |
| `--locked` | in a project: fail instead of changing `xero.lock` (chapter 9) |

Linux programs need no C library, so building for another Linux
architecture needs nothing else: `xeroc build --target riscv64-linux app.xr`
writes an executable for a RISC-V board.

That is the end of the guide. From here, the
[language reference](../LANGUAGE.md) describes every feature in full, the
[examples](../../examples) show complete programs, and the
[changelog](../../CHANGELOG.md) says what changed in each release.
