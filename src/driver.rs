//! Compiler driver: module loading, the front-end pipeline, and invoking
//! LLVM (through clang) to produce assembly, objects and executables.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::check::{Checker, ParsedModule, Target};
use crate::diag::{Diagnostic, SourceMap, Span};
use crate::target::TargetInfo;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Emit {
    Exe,
    Obj,
    Asm,
    /// Optimized LLVM IR.
    Llvm,
    /// LLVM IR exactly as xeroc generates it, before optimization.
    LlvmRaw,
    /// Xero's own IR (debug dump).
    Xir,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub input: PathBuf,
    pub output: Option<PathBuf>,
    pub emit: Emit,
    pub opt_level: u8,
    pub target: TargetInfo,
    pub lib: bool,
    pub intel_syntax: bool,
    pub libc: Libc,
    /// Panic on integer overflow; `None`: only below `-O2`.
    pub overflow_checks: Option<bool>,
    /// More directories to look for imported modules in (after the root
    /// file's own), e.g. a project's `src` for its tests.
    pub module_dirs: Vec<PathBuf>,
    /// Packages (dependencies): `import name` is `<dir>/lib.xr` and
    /// `import name.a.b` is `<dir>/a/b.xr`.
    pub packages: Vec<(String, PathBuf)>,
    /// Source appended to the root file (the test runner's `main`).
    pub root_suffix: Option<String>,
    /// Emit debug information (`-g`).
    pub debug: bool,
    /// Show the paths of files under this directory (a project's) relative
    /// to it in diagnostics.
    pub display_base: Option<PathBuf>,
}

impl Options {
    pub fn overflow_checks_on(&self) -> bool {
        self.overflow_checks.unwrap_or(self.opt_level < 2)
    }

    /// Is the C library used, given whether the program declares C functions?
    pub fn uses_libc(&self, declares_c_fns: bool) -> bool {
        if !self.target.triple.contains("linux") {
            return self.target.hosted;
        }
        match self.libc {
            Libc::Yes => true,
            Libc::No => false,
            // objects and libraries are linked by someone else, usually with libc
            Libc::Auto => declares_c_fns || self.lib || self.emit == Emit::Obj,
        }
    }
}

/// Standard library modules, embedded in the compiler binary.
pub const STD_MODULES: &[(&str, &str)] = &[
    ("std.prelude", include_str!("../std/prelude.xr")),
    ("std.io", include_str!("../std/io.xr")),
    ("std.mem", include_str!("../std/mem.xr")),
    ("std.vec", include_str!("../std/vec.xr")),
    ("std.string", include_str!("../std/string.xr")),
    ("std.math", include_str!("../std/math.xr")),
    ("std.thread", include_str!("../std/thread.xr")),
    ("std.sync", include_str!("../std/sync.xr")),
    ("std.env", include_str!("../std/env.xr")),
    ("std.fs", include_str!("../std/fs.xr")),
    ("std.task", include_str!("../std/task.xr")),
    ("std.collections", include_str!("../std/collections.xr")),
    ("std.time", include_str!("../std/time.xr")),
    ("std.process", include_str!("../std/process.xr")),
    ("std.net", include_str!("../std/net.xr")),
];

/// The OS layer `std.sys`, chosen per target.
const SYS_UNIX: &str = include_str!("../std/sys/unix.xr");
const SYS_WINDOWS: &str = include_str!("../std/sys/windows.xr");
const SYS_NONE: &str = include_str!("../std/sys/none.xr");

const SYS_LINUX: &str = include_str!("../std/sys/linux.xr");

/// Which C library a program uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Libc {
    /// Use libc when the program declares C functions; otherwise (on Linux)
    /// run on Xero's own runtime.
    Auto,
    Yes,
    No,
}

fn sys_source(target: &TargetInfo, libc: bool) -> (&'static str, &'static str) {
    if target.triple.contains("windows") {
        ("<std.sys windows>", SYS_WINDOWS)
    } else if target.triple.contains("linux") && !libc {
        ("<std.sys linux>", SYS_LINUX)
    } else if target.hosted {
        ("<std.sys unix>", SYS_UNIX)
    } else {
        ("<std.sys none>", SYS_NONE)
    }
}

pub fn target_os(target: &TargetInfo) -> &'static str {
    let t = target.triple;
    if t.contains("linux") {
        "linux"
    } else if t.contains("apple") {
        "macos"
    } else if t.contains("windows") {
        "windows"
    } else if t.starts_with("wasm") {
        "wasm"
    } else {
        "none"
    }
}

pub fn target_arch(target: &TargetInfo) -> &'static str {
    match target.triple.split('-').next().unwrap_or("") {
        "arm64" | "aarch64" => "aarch64",
        "thumbv7em" => "arm",
        a if a.starts_with("riscv64") => "riscv64",
        a if a.starts_with("riscv32") => "riscv32",
        "wasm32" => "wasm32",
        _ => "x86_64",
    }
}

/// `std.os`: facts about the target, for programs.
fn os_module(target: &TargetInfo) -> String {
    format!(
        "// Facts about the compilation target.\n\nmodule std.os\n\n\
         /// \"linux\", \"macos\", \"windows\", \"wasm\" or \"none\" (bare metal).\n\
         pub const NAME: &str = \"{}\"\n\n\
         /// \"x86_64\", \"aarch64\", \"riscv64\", \"riscv32\", \"arm\" or \"wasm32\".\n\
         pub const ARCH: &str = \"{}\"\n\n\
         pub const POINTER_BITS: u32 = {}\n",
        target_os(target),
        target_arch(target),
        target.ptr_bits
    )
}

/// `std.sys.target`: constants and helpers the OS layer needs for this target.
fn sys_target_module(target: &TargetInfo) -> String {
    let mut s = String::from("// Generated by xeroc for this target.\n\nmodule std.sys.target\n\n");
    let os = target_os(target);
    let (rd, wr, creat, trunc, append, cloexec, errno) = match os {
        "linux" => (0, 1, 0x40, 0x200, 0x400, 0x80000, "__errno_location"),
        "macos" => (0, 1, 0x200, 0x400, 0x8, 0x1000000, "__error"),
        // _O_BINARY on both, and _O_NOINHERIT
        "windows" => (0x8000, 0x8001, 0x100, 0x200, 0x8, 0x80, "_errno"),
        _ => (0, 1, 0, 0, 0, 0, ""),
    };
    for (n, v) in [
        ("O_RDONLY", rd),
        ("O_WRONLY", wr),
        ("O_CREAT", creat),
        ("O_TRUNC", trunc),
        ("O_APPEND", append),
        ("O_CLOEXEC", cloexec),
    ] {
        s.push_str(&format!("pub const {n}: i32 = {v}\n"));
    }
    let arch = target_arch(target);
    // ENOTEMPTY, O_NONBLOCK, CLOCK_MONOTONIC, and where `readdir` puts the name
    let (enotempty, nonblock, monotonic, dirent_name) = match os {
        "linux" => (39, 0x800, 1, 19),
        "macos" if arch == "x86_64" => (66, 0x4, 6, 8),
        "macos" => (66, 0x4, 6, 21),
        "windows" => (41, 0, 0, 0),
        _ => (39, 0, 0, 0),
    };
    s.push_str(&format!(
        "pub const ENOTEMPTY: i32 = {enotempty}\npub const O_NONBLOCK: i32 = {nonblock}\n\
         pub const CLOCK_MONOTONIC: i32 = {monotonic}\npub const DIRENT_NAME: usize = {dirent_name}\n"
    ));
    // sockets: SOL_SOCKET, SO_REUSEADDR, SO_ERROR, SOCK_CLOEXEC (0: set
    // FD_CLOEXEC with fcntl), MSG_NOSIGNAL (0: use SO_NOSIGPIPE),
    // SO_NOSIGPIPE, and whether sockaddr_in starts with a length byte (BSD)
    // or a u16 family
    let (sol_socket, so_reuseaddr, so_error, sock_cloexec, msg_nosignal, so_nosigpipe, bsd) =
        match os {
            "macos" => (0xffff, 4, 0x1007, 0, 0, 0x1022, true),
            "windows" => (0xffff, 4, 0x1007, 0, 0, 0, false),
            _ => (1, 2, 4, 0x80000, 0x4000, 0, false),
        };
    s.push_str(&format!(
        "pub const SOL_SOCKET: i32 = {sol_socket}\npub const SO_REUSEADDR: i32 = {so_reuseaddr}\n\
         pub const SO_ERROR: i32 = {so_error}\n\
         pub const SOCK_CLOEXEC: i32 = {sock_cloexec}\npub const MSG_NOSIGNAL: i32 = {msg_nosignal}\n\
         pub const SO_NOSIGPIPE: i32 = {so_nosigpipe}\npub const SOCKADDR_BSD: bool = {bsd}\n"
    ));
    // the network error numbers (Windows: the C runtime's errno.h values,
    // which the OS layer maps WSA errors to)
    let net_errors: [(&str, i32, i32, i32); 11] = [
        // (name, Linux, macOS, Windows)
        ("EADDRINUSE", 98, 48, 100),
        ("EADDRNOTAVAIL", 99, 49, 101),
        ("ECONNABORTED", 103, 53, 106),
        ("ECONNRESET", 104, 54, 108),
        ("ECONNREFUSED", 111, 61, 107),
        ("ENOTCONN", 107, 57, 126),
        ("ETIMEDOUT", 110, 60, 138),
        ("ENETUNREACH", 101, 51, 118),
        ("EHOSTUNREACH", 113, 65, 110),
        // a non-blocking call that would wait (Windows: WSAEWOULDBLOCK, as
        // EWOULDBLOCK), and a non-blocking connect under way
        ("EAGAIN", 11, 35, 140),
        ("EINPROGRESS", 115, 36, 112),
    ];
    for (n, l, m, w) in net_errors {
        let v = match os {
            "macos" => m,
            "windows" => w,
            _ => l,
        };
        s.push_str(&format!("pub const {n}: i32 = {v}\n"));
    }
    if !errno.is_empty() {
        s.push_str(&format!(
            "\nunsafe fn {errno}() -> *i32\n\npub unsafe fn errno() -> i32 {{\n    *{errno}()\n}}\n"
        ));
    }
    if os == "linux" {
        let x86 = target_arch(target) == "x86_64";
        // (name, x86_64, generic table used by aarch64 and riscv64)
        let nrs: &[(&str, u32, u32)] = &[
            ("READ", 0, 63),
            ("WRITE", 1, 64),
            ("OPENAT", 257, 56),
            ("CLOSE", 3, 57),
            ("UNLINKAT", 263, 35),
            ("MMAP", 9, 222),
            ("MUNMAP", 11, 215),
            ("MREMAP", 25, 216),
            ("MPROTECT", 10, 226),
            ("EXIT", 60, 93),
            ("EXIT_GROUP", 231, 94),
            ("GETPID", 39, 172),
            ("GETTID", 186, 178),
            ("TGKILL", 234, 131),
            ("FUTEX", 202, 98),
            ("SCHED_YIELD", 24, 124),
            ("NANOSLEEP", 35, 101),
            ("CLONE", 56, 220),
            ("CLOCK_GETTIME", 228, 113),
            ("GETCWD", 79, 17),
            ("CHDIR", 80, 49),
            ("MKDIRAT", 258, 34),
            ("RENAMEAT2", 316, 276),
            ("STATX", 332, 291),
            ("GETDENTS64", 217, 61),
            ("PIPE2", 293, 59),
            ("DUP3", 292, 24),
            ("EXECVE", 59, 221),
            ("WAIT4", 61, 260),
            ("PPOLL", 271, 73),
            ("RT_SIGACTION", 13, 134),
            ("SOCKET", 41, 198),
            ("BIND", 49, 200),
            ("LISTEN", 50, 201),
            ("ACCEPT4", 288, 242),
            ("CONNECT", 42, 203),
            ("SENDTO", 44, 206),
            ("RECVFROM", 45, 207),
            ("GETSOCKNAME", 51, 204),
            ("GETPEERNAME", 52, 205),
            ("SETSOCKOPT", 54, 208),
            ("GETSOCKOPT", 55, 209),
            ("SHUTDOWN", 48, 210),
            ("FCNTL", 72, 25),
        ];
        s.push('\n');
        for (n, a, b) in nrs {
            s.push_str(&format!(
                "pub const SYS_{n}: usize = {}\n",
                if x86 { a } else { b }
            ));
        }
    }
    // `file_stat(path, out)`: out[0] = 1 file, 2 directory, 3 other;
    // out[1] = size; out[2] = modification time in ns since 1970.
    // Returns -errno on failure.
    match os {
        "linux" => s.push_str(
            "\npub unsafe fn file_stat(path: *u8, out: *u64) -> i32 {\n\
             \x20   // statx: the same layout on every architecture\n\
             \x20   let mut buf = [0u64; 32]\n\
             \x20   let p = &mut buf as *u64\n\
             \x20   let r = syscall(SYS_STATX, -100i32, path, 0, 0x7ff, p) as i32\n\
             \x20   if r < 0 {\n        return r\n    }\n\
             \x20   let mode = (*(((p as *u8) + 28) as *u16)) as u32 & 0xF000\n\
             \x20   *out = if mode == 0x8000 { 1 } else if mode == 0x4000 { 2 } else { 3 }\n\
             \x20   *(out + 1) = *(p + 5)\n\
             \x20   let sec = *(p + 14) as i64\n\
             \x20   let nsec = *((p + 15) as *u32) as u64\n\
             \x20   *(out + 2) = if sec < 0 { 0 } else { (sec as u64) * 1000000000 + nsec }\n\
             \x20   0\n}\n",
        ),
        "macos" => {
            // struct stat with 64-bit inodes: mode u16 at 4, mtime at 48, size at 96
            let f = if target_arch(target) == "x86_64" {
                "stat64"
            } else {
                "stat"
            };
            s.push_str(&format!(
                "\nunsafe fn {f}(path: *u8, buf: *u8) -> i32\n\n\
                 pub unsafe fn file_stat(path: *u8, out: *u64) -> i32 {{\n\
                 \x20   let mut buf = [0u64; 24]\n\
                 \x20   let b = &mut buf as *u64 as *u8\n\
                 \x20   if {f}(path, b) < 0 {{\n        return 0 - errno()\n    }}\n\
                 \x20   let mode = (*((b + 4) as *u16)) as u32 & 0xF000\n\
                 \x20   *out = if mode == 0x8000 {{ 1 }} else if mode == 0x4000 {{ 2 }} else {{ 3 }}\n\
                 \x20   *(out + 1) = *((b + 96) as *u64)\n\
                 \x20   let sec = *((b + 48) as *i64)\n\
                 \x20   let nsec = *((b + 56) as *i64)\n\
                 \x20   *(out + 2) = if sec < 0 {{ 0 }} else {{ (sec as u64) * 1000000000 + (nsec as u64) }}\n\
                 \x20   0\n}}\n"
            ));
        }
        _ => {}
    }
    s
}

pub struct Frontend {
    pub sm: SourceMap,
}

pub enum FrontendError {
    Diags(Vec<Diagnostic>),
    Io(String),
}

impl Frontend {
    pub fn render(&self, ds: &[Diagnostic]) -> String {
        let mut out = String::new();
        for d in ds {
            out.push_str(&d.render(&self.sm));
            out.push('\n');
        }
        let n = ds.len();
        out.push_str(&format!(
            "error: could not compile due to {} previous error{}\n",
            n,
            if n == 1 { "" } else { "s" }
        ));
        out
    }

    /// `render`, with the paths of files under `base` shown relative to it
    /// (the files keep those names afterwards).
    pub fn render_from(&mut self, ds: &[Diagnostic], base: Option<&Path>) -> String {
        if let Some(base) = base {
            for f in &mut self.sm.files {
                if let Ok(r) = Path::new(&f.path).strip_prefix(base) {
                    f.path = r.display().to_string();
                }
            }
        }
        let sm = &self.sm;
        let mut out = String::new();
        for d in ds {
            out.push_str(&d.render(sm));
            out.push('\n');
        }
        let n = ds.len();
        out.push_str(&format!(
            "error: could not compile due to {} previous error{}\n",
            n,
            if n == 1 { "" } else { "s" }
        ));
        out
    }
}

fn parse_file(
    sm: &mut SourceMap,
    path: String,
    text: String,
) -> Result<crate::ast::Module, Diagnostic> {
    let file = sm.add(path.clone(), text);
    let toks = crate::lexer::lex(file, &sm.file(file).text)?;
    let mut m = crate::parser::parse_module(file, toks)?;
    derive_clone(sm, &path, &mut m)?;
    Ok(m)
}

/// Every `copy` struct and enum gets `Clone` (a copy), unless the module
/// implements it already.
fn derive_clone(
    sm: &mut SourceMap,
    path: &str,
    m: &mut crate::ast::Module,
) -> Result<(), Diagnostic> {
    use crate::ast::{ItemKind, TypeKind};
    let implemented: Vec<String> = m
        .items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Impl(i) => match (&i.trait_ref, &i.self_ty.kind) {
                (Some(t), TypeKind::Path(p, _)) if matches!(&t.kind, TypeKind::Path(tp, _) if tp.last().is_some_and(|x| x.name == "Clone")) => {
                    p.last().map(|x| x.name.clone())
                }
                _ => None,
            },
            _ => None,
        })
        .collect();
    let mut text = String::new();
    for it in &m.items {
        let (name, generics, copy) = match &it.kind {
            ItemKind::Struct(d) => (&d.name, &d.generics, d.is_copy),
            ItemKind::Enum(d) => (&d.name, &d.generics, d.is_copy),
            _ => continue,
        };
        if !copy || implemented.contains(&name.name) {
            continue;
        }
        let params: Vec<&str> = generics
            .params
            .iter()
            .map(|g| g.name.name.as_str())
            .collect();
        let (g, a) = if params.is_empty() {
            (String::new(), String::new())
        } else {
            (
                format!("<{}>", params.join(", ")),
                format!("<{}>", params.join(", ")),
            )
        };
        let n = &name.name;
        text.push_str(&format!(
            "impl{g} Clone for {n}{a} {{\n    fn clone(&self) -> {n}{a} {{\n        *self\n    }}\n}}\n"
        ));
    }
    if text.is_empty() {
        return Ok(());
    }
    let file = sm.add(format!("{path} (derived Clone)"), text);
    let toks = crate::lexer::lex(file, &sm.file(file).text)?;
    let extra = crate::parser::parse_module(file, toks)?;
    m.items.extend(extra.items);
    Ok(())
}

/// The file of module `name`: in a package (dependency) if its first part
/// names one, else next to the root file, else in `opts.module_dirs`.
fn find_module(name: &str, root_dir: &Path, opts: &Options) -> PathBuf {
    // (a test file `tests/greeting.xr` importing `greeting` means the
    // project's module, not itself)
    let is_root = |p: &Path| p.canonicalize().ok() == opts.input.canonicalize().ok();
    let segs: Vec<&str> = name.split('.').collect();
    if let Some((_, dir)) = opts.packages.iter().find(|(n, _)| n == segs[0]) {
        let mut p = dir.clone();
        if segs.len() == 1 {
            p.push("lib");
        } else {
            for seg in &segs[1..] {
                p.push(seg);
            }
        }
        p.set_extension("xr");
        return p;
    }
    let in_dir = |d: &Path| {
        let mut p = d.to_path_buf();
        for seg in &segs {
            p.push(seg);
        }
        p.set_extension("xr");
        p
    };
    let first = in_dir(root_dir);
    if first.exists() && !is_root(&first) {
        return first;
    }
    for d in &opts.module_dirs {
        let p = in_dir(d);
        if p.exists() {
            return p;
        }
    }
    first
}

/// Load the root file and everything it (transitively) imports.
pub fn load(
    fe: &mut Frontend,
    root: &Path,
    opts: &Options,
) -> Result<(Vec<ParsedModule>, usize, bool), FrontendError> {
    load_with(fe, root, opts, &|p: &Path| std::fs::read_to_string(p))
}

/// `load`, reading source files with `read` (the language server reads
/// the unsaved text of files open in the editor).
pub fn load_with(
    fe: &mut Frontend,
    root: &Path,
    opts: &Options,
    read: &dyn Fn(&Path) -> std::io::Result<String>,
) -> Result<(Vec<ParsedModule>, usize, bool), FrontendError> {
    let target = &opts.target;
    // std.sys depends on whether libc is used, which depends on the
    // program's own C declarations: load it after everything else.
    let libc_choice: std::cell::Cell<Option<bool>> = std::cell::Cell::new(None);
    let mut text = read(root)
        .map_err(|e| FrontendError::Io(format!("cannot read `{}`: {e}", root.display())))?;
    if let Some(extra) = &opts.root_suffix {
        text.push('\n');
        text.push_str(extra);
    }
    let root_dir = root.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let ast = parse_file(&mut fe.sm, root.display().to_string(), text)
        .map_err(|d| FrontendError::Diags(vec![d]))?;
    let root_name = ast
        .name
        .as_ref()
        .map(|n| n.name.clone())
        .unwrap_or_else(|| "main".into());
    let mut modules = vec![ParsedModule {
        path: root_name.clone(),
        ast,
        is_std: false,
    }];
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(root_name);
    let mut queue: VecDeque<usize> = VecDeque::from([0]);
    let mut want = |name: &str,
                    span: Span,
                    modules: &mut Vec<ParsedModule>,
                    queue: &mut VecDeque<usize>,
                    sm: &mut SourceMap|
     -> Result<(), Diagnostic> {
        if name == "std.sys" && libc_choice.get().is_none() {
            return Ok(());
        }
        if !seen.insert(name.to_string()) {
            return Ok(());
        }
        let libc = libc_choice.get().unwrap_or(true);
        let (path, text, is_std) = if name == "std.sys" {
            let (path, src) = sys_source(target, libc);
            (path.to_string(), src.to_string(), true)
        } else if name == "std.sys.target" {
            (
                "<std.sys.target>".to_string(),
                sys_target_module(target),
                true,
            )
        } else if name == "std.os" {
            ("<std.os>".to_string(), os_module(target), true)
        } else if let Some((_, src)) = STD_MODULES.iter().find(|(n, _)| *n == name) {
            (format!("<{name}>"), src.to_string(), true)
        } else if name.starts_with("std.") {
            let d = Diagnostic::new(span, format!("unknown standard library module `{name}`"));
            let names = STD_MODULES.iter().map(|(n, _)| *n).chain(["std.os"]);
            return Err(match crate::check::similar_name(name, names) {
                Some(m) => d.help(format!("a module with a similar name exists: `{m}`")),
                None => d,
            });
        } else {
            let p = find_module(name, &root_dir, opts);
            let text = read(&p).map_err(|_| {
                Diagnostic::new(
                    span,
                    format!("module `{name}` not found (looked for `{}`)", p.display()),
                )
            })?;
            (p.display().to_string(), text, false)
        };
        let ast = parse_file(sm, path, text)?;
        // `module x` must name the module as it is imported (inside a
        // package, without the package's name)
        if let Some(decl) = &ast.name {
            // a package's modules are imported as `pkg.inner` from outside,
            // but named as inside the package (`inner`), the same as in the
            // package's own build
            let first = name.split('.').next().unwrap_or("");
            let in_package =
                opts.packages.iter().any(|(n, _)| n == first) && name.len() > first.len();
            let want = if in_package {
                &name[first.len() + 1..]
            } else {
                name
            };
            if !is_std && decl.name != want {
                return Err(Diagnostic::new(
                    decl.span,
                    format!(
                        "this file is imported as `{want}`, but it declares `module {}`",
                        decl.name
                    ),
                )
                .help(format!(
                    "write `module {want}`, or leave the declaration out"
                )));
            }
        }
        modules.push(ParsedModule {
            path: name.to_string(),
            ast,
            is_std,
        });
        queue.push_back(modules.len() - 1);
        Ok(())
    };
    for m in [
        "std.prelude",
        "std.mem",
        "std.vec",
        "std.string",
        "std.thread",
        "std.collections",
    ] {
        want(m, Span::default(), &mut modules, &mut queue, &mut fe.sm)
            .map_err(|d| FrontendError::Diags(vec![d]))?;
    }
    // the package (dependency) each loaded module belongs to: its own
    // imports of modules next to it mean those (`import words` in a
    // library is `<library>.words`)
    let package_of = |name: &str| {
        let first = name.split('.').next().unwrap_or("");
        opts.packages
            .iter()
            .any(|(n, _)| n == first)
            .then(|| first.to_string())
    };
    loop {
        while let Some(i) = queue.pop_front() {
            if let Some(pkg) = package_of(&modules[i].path) {
                for it in modules[i].ast.items.iter_mut() {
                    let crate::ast::ItemKind::Import(imp) = &mut it.kind else {
                        continue;
                    };
                    let first = imp.path[0].name.as_str();
                    if first == "std" || package_of(first).is_some() {
                        continue;
                    }
                    let name: Vec<&str> = imp.path.iter().map(|s| s.name.as_str()).collect();
                    let local = format!("{pkg}.{}", name.join("."));
                    if find_module(&local, &root_dir, opts).exists() {
                        let span = imp.path[0].span;
                        imp.path.insert(
                            0,
                            crate::ast::Ident {
                                name: pkg.clone(),
                                span: Span::new(span.file, span.lo, span.lo),
                            },
                        );
                    }
                }
            }
            let imports: Vec<(String, Span)> = modules[i]
                .ast
                .items
                .iter()
                .filter_map(|it| match &it.kind {
                    crate::ast::ItemKind::Import(imp) => Some((
                        imp.path
                            .iter()
                            .map(|s| s.name.as_str())
                            .collect::<Vec<_>>()
                            .join("."),
                        it.span,
                    )),
                    _ => None,
                })
                .collect();
            for (name, span) in imports {
                want(&name, span, &mut modules, &mut queue, &mut fe.sm)
                    .map_err(|d| FrontendError::Diags(vec![d]))?;
            }
        }
        if libc_choice.get().is_some() {
            break;
        }
        let declares_c = modules.iter().filter(|m| !m.is_std).any(|m| {
            m.ast
                .items
                .iter()
                .any(|it| matches!(&it.kind, crate::ast::ItemKind::Fn(f) if f.body.is_none()))
        });
        libc_choice.set(Some(opts.uses_libc(declares_c)));
        want(
            "std.sys",
            Span::default(),
            &mut modules,
            &mut queue,
            &mut fe.sm,
        )
        .map_err(|d| FrontendError::Diags(vec![d]))?;
    }
    Ok((modules, 0, libc_choice.get().unwrap()))
}

/// Run the front end and produce LLVM IR.
pub fn compile_to_llvm(
    fe: &mut Frontend,
    opts: &Options,
) -> Result<(String, String, bool), FrontendError> {
    let (modules, root, libc) = load(fe, &opts.input, opts)?;
    let root_file = modules[root].ast.file;
    let mut ck = Checker::new(Target {
        ptr_bits: opts.target.ptr_bits,
    });
    ck.overflow_checks = opts.overflow_checks_on();
    ck.panic_on_checks = opts.target.hosted;
    ck.sources = fe.sm.files.iter().map(|f| f.text.clone()).collect();
    let (prog, ck) = ck
        .run(modules, root, opts.lib)
        .map_err(FrontendError::Diags)?;
    let xir_dump = if opts.emit == Emit::Xir {
        format!("{:#?}", prog)
    } else {
        String::new()
    };
    let own_runtime = !libc && opts.target.triple.contains("linux");
    let ll = crate::codegen::generate(
        &ck,
        &prog,
        opts.target.triple,
        opts.target.ptr_bits,
        own_runtime,
        opts.debug.then(|| crate::codegen::DebugOptions {
            sm: &fe.sm,
            root_file,
            codeview: opts.target.triple.contains("windows"),
            optimized: opts.opt_level > 0,
        }),
    );
    Ok((ll, xir_dump, libc))
}

/// Oldest LLVM whose IR syntax (opaque `ptr` types) xeroc's output requires.
pub const MIN_LLVM: u32 = 15;

/// Major version from `clang --version` output ("... clang version 18.1.3 ...").
fn clang_major(cmd: &str) -> Option<u32> {
    let out = Command::new(cmd).arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let rest = &text[text.find("clang version ")? + "clang version ".len()..];
    rest.split(['.', ' ']).next()?.parse().ok()
}

/// Find a clang new enough for xeroc. `XERO_CLANG` wins; otherwise prefer
/// plain `clang`, then versioned binaries (`clang-21` ... `clang-15`).
pub fn find_clang() -> Result<String, String> {
    if let Ok(c) = std::env::var("XERO_CLANG") {
        if !c.is_empty() {
            return Ok(c);
        }
    }
    let mut too_old = None;
    let candidates = std::iter::once("clang".to_string())
        .chain((MIN_LLVM..=24).rev().map(|v| format!("clang-{v}")));
    for c in candidates {
        match clang_major(&c) {
            Some(v) if v >= MIN_LLVM => return Ok(c),
            // Apple clang reports its own version scheme; any recent Xcode works
            Some(v) if cfg!(target_os = "macos") && c == "clang" && v >= 14 => return Ok(c),
            Some(v) => too_old = too_old.or(Some((c, v))),
            None => {}
        }
    }
    Err(match too_old {
        Some((c, v)) => format!(
            "error: `{c}` is LLVM {v}, but Xero needs LLVM {MIN_LLVM} or newer\n  \
             install a newer clang (e.g. `sudo apt install clang-18`) or set XERO_CLANG\n"
        ),
        None => "error: clang not found; Xero uses clang (LLVM 15+) as its code generator\n  \
                 see https://github.com/Syed-Bipul-Rahman/XERO/blob/main/INSTALL.md or set XERO_CLANG\n"
            .to_string(),
    })
}

/// Build according to `opts`. Returns the output path.
pub fn build(opts: &Options) -> Result<PathBuf, String> {
    let mut fe = Frontend {
        sm: SourceMap::default(),
    };
    let (ll, xir, libc) = match compile_to_llvm(&mut fe, opts) {
        Ok(r) => r,
        Err(FrontendError::Diags(ds)) => {
            return Err(fe.render_from(&ds, opts.display_base.as_deref()))
        }
        Err(FrontendError::Io(e)) => return Err(format!("error: {e}\n")),
    };
    let stem = opts
        .input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out")
        .to_string();
    let default_out = match opts.emit {
        Emit::Exe => {
            if opts.target.triple.contains("windows") {
                format!("{stem}.exe")
            } else if opts.target.triple.starts_with("wasm") {
                format!("{stem}.wasm")
            } else {
                stem.clone()
            }
        }
        Emit::Obj => format!("{stem}.o"),
        Emit::Asm => format!("{stem}.s"),
        Emit::Llvm | Emit::LlvmRaw => format!("{stem}.ll"),
        Emit::Xir => format!("{stem}.xir"),
    };
    let out = opts
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from(default_out));
    match opts.emit {
        Emit::LlvmRaw => {
            std::fs::write(&out, ll)
                .map_err(|e| format!("error: cannot write `{}`: {e}\n", out.display()))?;
            return Ok(out);
        }
        Emit::Xir => {
            std::fs::write(&out, xir)
                .map_err(|e| format!("error: cannot write `{}`: {e}\n", out.display()))?;
            return Ok(out);
        }
        _ => {}
    }
    #[cfg(feature = "llvm")]
    if std::env::var_os("XERO_CLANG").is_none() {
        return build_builtin(opts, &ll, &out, &stem, libc);
    }
    let tmpdir = std::env::temp_dir().join(format!("xeroc-{}-{}", std::process::id(), stem));
    std::fs::create_dir_all(&tmpdir).map_err(|e| format!("error: {e}\n"))?;
    let ll_path = tmpdir.join(format!("{stem}.ll"));
    std::fs::write(&ll_path, &ll).map_err(|e| format!("error: {e}\n"))?;
    let mut cmd = Command::new(find_clang()?);
    cmd.arg("-Wno-override-module")
        .arg(format!("--target={}", opts.target.triple))
        .arg(format!("-O{}", opts.opt_level));
    if opts.debug {
        cmd.arg("-g");
    }
    cmd.arg("-x").arg("ir").arg(&ll_path).arg("-o").arg(&out);
    let is_x86 = opts.target.triple.starts_with("x86_64");
    match opts.emit {
        Emit::Asm => {
            cmd.arg("-S");
            if is_x86 && opts.intel_syntax {
                cmd.arg("-masm=intel");
            }
        }
        Emit::Obj => {
            cmd.arg("-c");
        }
        Emit::Llvm => {
            cmd.arg("-S").arg("-emit-llvm");
        }
        Emit::Exe => {
            if opts.target.triple.starts_with("wasm") {
                cmd.arg("-nostdlib")
                    .arg("-Wl,--no-entry")
                    .arg("-Wl,--export-dynamic");
            } else if !opts.target.hosted {
                return Err(format!("error: target `{}` has no operating system; use `--emit obj` and link with your own startup code\n", opts.target.name));
            }
            if opts.lib && !opts.target.triple.starts_with("wasm") {
                return Err("error: `--lib` produces an object; use `--emit obj`\n".into());
            }
            if opts.target.triple.contains("windows") {
                // Windows Sockets, for std.net
                cmd.arg("-lws2_32");
                // the main thread's stack: 8 MB, as on Linux and macOS
                // (Windows' default is 1 MB)
                cmd.arg(format!("-Wl,/STACK:{WINDOWS_STACK}"));
            }
            if opts.target.triple.contains("linux") {
                if libc {
                    cmd.arg("-pthread").arg("-lm");
                } else {
                    // Xero's own runtime: a static executable with no C library
                    cmd.args(["-nostdlib", "-static", "-no-pie", "-Wl,--gc-sections"]);
                    cmd.args(["-ffunction-sections", "-fdata-sections"]);
                    let native = cfg!(target_os = "linux")
                        && target_arch(&opts.target) == std::env::consts::ARCH;
                    if !native {
                        // the system linker only handles the host; lld handles every target
                        cmd.arg("-fuse-ld=lld");
                    }
                }
            }
        }
        _ => {}
    }
    if target_arch(&opts.target) == "aarch64" && opts.target.triple.contains("linux") {
        // atomics as instructions, not calls into libgcc
        cmd.arg("-mno-outline-atomics");
    }
    if opts.target.triple.starts_with("wasm") || !opts.target.hosted {
        cmd.arg("-ffreestanding");
    }
    let output = cmd.output().map_err(|e| {
        format!("error: failed to run clang ({e}); install LLVM/clang or set XERO_CLANG\n")
    })?;
    let _ = std::fs::remove_dir_all(&tmpdir);
    if !output.status.success() {
        let native =
            cfg!(target_os = "linux") && target_arch(&opts.target) == std::env::consts::ARCH;
        let hint = if opts.emit == Emit::Exe
            && libc
            && opts.target.triple.contains("linux")
            && !native
        {
            format!(
                "note: this program uses the C library, so linking it for `{}` needs that target's C library installed\n  \
                 (programs that declare no C functions use Xero's own runtime and cross-compile without one)\n",
                opts.target.name
            )
        } else {
            String::new()
        };
        return Err(format!(
            "error: LLVM backend failed\n{}{}{hint}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(out)
}

/// Build with the LLVM inside xeroc: code generation in-process, linking
/// with the built-in lld where no C library is involved, and with the
/// system's C toolchain (`cc`) where one is.
#[cfg(feature = "llvm")]
fn build_builtin(
    opts: &Options,
    ll: &str,
    out: &Path,
    stem: &str,
    libc: bool,
) -> Result<PathBuf, String> {
    use crate::llvm::{compile, lld, write, Output};
    let t = &opts.target;
    let triple = t.triple;
    let linux = triple.contains("linux");
    let wasm = triple.starts_with("wasm");
    // position-independent code where a system linker makes a PIE
    let pic = !wasm && t.hosted && (libc || !linux);
    let fail = |e: String| format!("error: {e}\n");
    match opts.emit {
        Emit::Llvm => {
            let ir = compile(ll, triple, opts.opt_level, pic, Output::Ir, false).map_err(fail)?;
            write(out, &ir).map_err(fail)?;
            return Ok(out.to_path_buf());
        }
        Emit::Asm => {
            let intel = opts.intel_syntax && triple.starts_with("x86_64");
            let asm =
                compile(ll, triple, opts.opt_level, pic, Output::Assembly, intel).map_err(fail)?;
            write(out, &asm).map_err(fail)?;
            return Ok(out.to_path_buf());
        }
        Emit::Obj => {
            let obj =
                compile(ll, triple, opts.opt_level, pic, Output::Object, false).map_err(fail)?;
            write(out, &obj).map_err(fail)?;
            return Ok(out.to_path_buf());
        }
        _ => {}
    }
    if !wasm && !t.hosted {
        return Err(format!("error: target `{}` has no operating system; use `--emit obj` and link with your own startup code\n", t.name));
    }
    if opts.lib && !wasm {
        return Err("error: `--lib` produces an object; use `--emit obj`\n".into());
    }
    let obj = compile(ll, triple, opts.opt_level, pic, Output::Object, false).map_err(fail)?;
    let tmpdir = std::env::temp_dir().join(format!("xeroc-{}-{}", std::process::id(), stem));
    std::fs::create_dir_all(&tmpdir).map_err(|e| format!("error: {e}\n"))?;
    let objext = if triple.contains("windows") {
        "obj"
    } else {
        "o"
    };
    let obj_path = tmpdir.join(format!("{stem}.{objext}"));
    write(&obj_path, &obj).map_err(fail)?;
    let o = obj_path.display().to_string();
    let outs = out.display().to_string();
    let r = if wasm {
        lld(
            "wasm-ld",
            &[
                o,
                "--no-entry".into(),
                "--export-dynamic".into(),
                "-o".into(),
                outs,
            ],
        )
    } else if linux && !libc {
        // Xero's own runtime: a static executable, nothing else to link
        lld(
            "ld.lld",
            &[
                "-static".into(),
                "--gc-sections".into(),
                "-z".into(),
                "noexecstack".into(),
                o,
                "-o".into(),
                outs,
            ],
        )
    } else {
        link_with_system(opts, &obj_path, out, libc)
    };
    if r.is_ok() && opts.debug && triple.contains("apple") {
        // macOS keeps debug info in the objects: collect it into a .dSYM
        // before they are deleted (best effort; lldb needs it)
        let _ = Command::new("dsymutil").arg(out).output();
    }
    let _ = std::fs::remove_dir_all(&tmpdir);
    r.map_err(|e| format!("error: {e}\n"))?;
    Ok(out.to_path_buf())
}

/// The main thread's stack size on Windows, in bytes: 8 MB, as on Linux
/// and macOS (the Windows default is 1 MB).
const WINDOWS_STACK: u32 = 8 * 1024 * 1024;

/// Link an object against the C library with the system's toolchain.
#[cfg(feature = "llvm")]
fn link_with_system(opts: &Options, obj: &Path, out: &Path, libc: bool) -> Result<(), String> {
    let t = &opts.target;
    let host_native =
        |os: &str| std::env::consts::OS == os && target_arch(t) == std::env::consts::ARCH;
    let os = target_os(t);
    if !host_native(os) {
        return Err(format!(
            "linking for `{}` with its C library needs that system's toolchain; build on that system, or use `--emit obj`",
            t.name
        ));
    }
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(c) = find_clang() {
        candidates.push(c);
    }
    if os == "windows" {
        candidates.push("link.exe".into());
    } else {
        candidates.push("cc".into());
    }
    for c in &candidates {
        let mut cmd = Command::new(c);
        if c.ends_with("link.exe") {
            // Visual Studio's linker, with the environment it needs
            #[cfg(windows)]
            if let Some(tool) =
                cc::windows_registry::find_tool("x86_64-pc-windows-msvc", "link.exe")
            {
                cmd = tool.to_command();
            }
            cmd.arg("/nologo")
                .arg(format!("/out:{}", out.display()))
                .arg(obj)
                .arg("/defaultlib:libcmt")
                .arg("/defaultlib:oldnames")
                // Windows Sockets, for std.net
                .arg("/defaultlib:ws2_32")
                .arg(format!("/STACK:{WINDOWS_STACK}"));
            if opts.debug {
                // a .pdb next to the executable
                cmd.arg("/debug");
            }
        } else {
            cmd.arg(obj).arg("-o").arg(out);
            if opts.debug {
                cmd.arg("-g");
            }
            if os == "linux" && libc {
                cmd.arg("-pthread").arg("-lm");
            }
            if os == "windows" {
                // Windows Sockets, for std.net
                cmd.arg("-lws2_32");
                cmd.arg(format!("-Wl,/STACK:{WINDOWS_STACK}"));
            }
        }
        match cmd.output() {
            Ok(o) if o.status.success() => return Ok(()),
            Ok(o) => {
                return Err(format!(
                    "linking failed\n{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                ))
            }
            Err(_) => continue,
        }
    }
    Err(match os {
        "macos" => "linking needs the Xcode Command Line Tools (`xcode-select --install`)".into(),
        "windows" => "linking needs the Visual Studio C++ Build Tools; run xeroc from a Developer Command Prompt, or install clang".into(),
        _ => "linking against the C library needs a C toolchain (`cc`); install gcc or clang, or drop `--libc`".into(),
    })
}
