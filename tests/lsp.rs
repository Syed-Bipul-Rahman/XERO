//! `xeroc lsp`: drive the language server as an editor would, over
//! stdin/stdout.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use xeroc::lsp::json::Json;
use xeroc::lsp::text::path_to_uri;

struct Client {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Json>,
    next_id: u32,
}

impl Client {
    fn start() -> Client {
        Client::start_with_path(None)
    }

    /// With `PATH` set to `path` (to put a fake `git` first).
    fn start_with_path(path: Option<&str>) -> Client {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_xeroc"));
        if let Some(p) = path {
            cmd.env("PATH", p);
        }
        let mut child = cmd
            .arg("lsp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start xeroc lsp");
        let stdin = child.stdin.take().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = channel();
        std::thread::spawn(move || loop {
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if out.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let l = line.trim();
                if l.is_empty() {
                    break;
                }
                let (k, v) = l.split_once(':').expect("a header");
                assert_eq!(k, "Content-Length", "unexpected header `{l}`");
                len = v.trim().parse().unwrap();
            }
            let mut buf = vec![0; len];
            out.read_exact(&mut buf).unwrap();
            let text = String::from_utf8(buf).unwrap();
            let msg = Json::parse(&text).unwrap_or_else(|e| panic!("bad JSON {text:?}: {e}"));
            if tx.send(msg).is_err() {
                return;
            }
        });
        Client {
            child,
            stdin,
            rx,
            next_id: 0,
        }
    }

    fn send(&mut self, msg: Json) {
        let body = msg.to_string();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
        self.stdin.flush().unwrap();
    }

    fn recv(&mut self) -> Json {
        self.rx
            .recv_timeout(Duration::from_secs(60))
            .expect("no message from the server")
    }

    fn notify(&mut self, method: &str, params: Json) {
        self.send(Json::obj([
            ("jsonrpc", Json::str("2.0")),
            ("method", Json::str(method)),
            ("params", params),
        ]));
    }

    /// Send a request and return its response (skipping notifications).
    fn request(&mut self, method: &str, params: Json) -> Json {
        self.next_id += 1;
        let id = self.next_id;
        self.send(Json::obj([
            ("jsonrpc", Json::str("2.0")),
            ("id", Json::num(id)),
            ("method", Json::str(method)),
            ("params", params),
        ]));
        loop {
            let m = self.recv();
            if m.get("id").as_u32() == Some(id) {
                return m;
            }
        }
    }

    /// The next diagnostics published for `uri`.
    fn diagnostics_for(&mut self, uri: &str) -> Vec<Json> {
        loop {
            let m = self.recv();
            if m.get("method").as_str() == Some("textDocument/publishDiagnostics")
                && m.at(&["params", "uri"]).as_str() == Some(uri)
            {
                return m
                    .at(&["params", "diagnostics"])
                    .as_array()
                    .unwrap()
                    .to_vec();
            }
        }
    }

    fn initialize(&mut self) {
        self.request("initialize", Json::obj([("capabilities", Json::obj([]))]));
    }

    fn finish(mut self) {
        let r = self.request("shutdown", Json::Null);
        assert!(r.get("error").is_null());
        self.notify("exit", Json::Null);
        let status = self.child.wait().unwrap();
        assert!(status.success(), "{status}");
    }
}

fn open(c: &mut Client, uri: &str, text: &str) {
    c.notify(
        "textDocument/didOpen",
        Json::obj([(
            "textDocument",
            Json::obj([
                ("uri", Json::str(uri)),
                ("languageId", Json::str("xero")),
                ("version", Json::num(1)),
                ("text", Json::str(text)),
            ]),
        )]),
    );
}

fn change(c: &mut Client, uri: &str, version: u32, text: &str) {
    c.notify(
        "textDocument/didChange",
        Json::obj([
            (
                "textDocument",
                Json::obj([("uri", Json::str(uri)), ("version", Json::num(version))]),
            ),
            (
                "contentChanges",
                Json::Arr(vec![Json::obj([("text", Json::str(text))])]),
            ),
        ]),
    );
}

fn doc(uri: &str) -> Json {
    Json::obj([("textDocument", Json::obj([("uri", Json::str(uri))]))])
}

fn at(uri: &str, line: u32, character: u32) -> Json {
    Json::obj([
        ("textDocument", Json::obj([("uri", Json::str(uri))])),
        (
            "position",
            Json::obj([
                ("line", Json::num(line)),
                ("character", Json::num(character)),
            ]),
        ),
    ])
}

fn range(j: &Json) -> (u32, u32, u32, u32) {
    let p = |k: &str, f: &str| j.at(&[k, f]).as_u32().unwrap();
    (
        p("start", "line"),
        p("start", "character"),
        p("end", "line"),
        p("end", "character"),
    )
}

fn labels(r: &Json) -> Vec<String> {
    r.at(&["result", "items"])
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i.get("label").as_str().unwrap().to_string())
        .collect()
}

/// Where a definition request at (line, col) leads: (uri, line, column).
fn def_at(c: &mut Client, uri: &str, line: u32, col: u32) -> Option<(String, u32, u32)> {
    let r = c.request("textDocument/definition", at(uri, line, col));
    let l = r.get("result");
    let u = l.get("uri").as_str()?.to_string();
    let (sl, sc, _, _) = range(l.get("range"));
    Some((u, sl, sc))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("xeroc-lsp-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

const GEOMETRY: &str = "module geometry

/// A point in the plane.
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    /// The distance to the origin, squared.
    pub fn norm2(&self) -> f64 {
        self.x * self.x + self.y * self.y
    }
}

pub fn origin() -> Point {
    Point { x: 0.0, y: 0.0 }
}
";

// line 10: an error whose range is measured in UTF-16 code units
const BAD: &str = "import geometry

/// Adds one.
fn inc(n: i32) -> i32 {
    n + 1
}

fn main() {
    let p = geometry.origin()
    let s = \"é\"
    let k = inc(\"😀é\")
    println(k)
    println(p.norm2())
}
";

const GOOD: &str = "import geometry

/// Adds one.
fn inc(n: i32) -> i32 {
    n + 1
}

fn main() {
    let p = geometry.origin()
    let s = \"é\"
    let k = inc(41)
    println(k)
    println(p.norm2())
}
";

fn project() -> PathBuf {
    let dir = scratch("session");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("xero.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src/geometry.xr"), GEOMETRY).unwrap();
    // on disk, `main.xr` is stale: the server must check the editor's text
    std::fs::write(dir.join("src/main.xr"), "fn main() {}\n").unwrap();
    dir
}

fn uri_of(p: &Path) -> String {
    path_to_uri(p)
}

#[test]
fn language_server_session() {
    let dir = project();
    let main_uri = uri_of(&dir.join("src/main.xr"));
    let geo_uri = uri_of(&dir.join("src/geometry.xr"));
    let mut c = Client::start();

    // requests before `initialize` are refused
    let r = c.request("textDocument/hover", at(&main_uri, 0, 0));
    assert_eq!(r.at(&["error", "code"]).as_f64(), Some(-32002.0));

    let r = c.request(
        "initialize",
        Json::obj([
            ("processId", Json::Null),
            ("rootUri", Json::str(uri_of(&dir))),
            ("capabilities", Json::obj([])),
        ]),
    );
    let caps = r.at(&["result", "capabilities"]);
    for cap in [
        "hoverProvider",
        "definitionProvider",
        "documentSymbolProvider",
        "documentFormattingProvider",
    ] {
        assert_eq!(caps.get(cap), &Json::Bool(true), "{cap}");
    }
    assert_eq!(caps.at(&["textDocumentSync", "change"]).as_u32(), Some(1));
    c.notify("initialized", Json::obj([]));

    // an error, in the unsaved text
    open(&mut c, &main_uri, BAD);
    let ds = c.diagnostics_for(&main_uri);
    assert_eq!(ds.len(), 1, "{ds:?}");
    // `"😀é"` starts at column 16 and is 5 UTF-16 code units long (8 bytes)
    assert_eq!(range(ds[0].get("range")), (10, 16, 10, 21));
    assert_eq!(
        ds[0].get("message").as_str(),
        Some("mismatched types: expected `i32`, found `&str`")
    );
    assert_eq!(ds[0].get("severity").as_u32(), Some(1));

    // a suggested fix is part of the message
    change(&mut c, &main_uri, 2, &GOOD.replace("inc(41)", "inx(41)"));
    let ds = c.diagnostics_for(&main_uri);
    assert_eq!(ds.len(), 1, "{ds:?}");
    assert_eq!(
        ds[0].get("message").as_str(),
        Some("cannot find function `inx` in this scope\nhelp: a similar name exists: `inc`")
    );

    // fixed: the diagnostics are cleared
    change(&mut c, &main_uri, 3, GOOD);
    assert!(c.diagnostics_for(&main_uri).is_empty());

    // document symbols
    let r = c.request("textDocument/documentSymbol", doc(&main_uri));
    let syms = r.get("result").as_array().unwrap();
    let names: Vec<&str> = syms
        .iter()
        .map(|s| s.get("name").as_str().unwrap())
        .collect();
    assert_eq!(names, ["inc", "main"]);
    assert_eq!(syms[0].get("kind").as_u32(), Some(12));
    assert_eq!(range(syms[0].get("selectionRange")), (3, 3, 3, 6));
    assert_eq!(range(syms[0].get("range")), (3, 0, 5, 1));

    // go to definition: across modules, a local variable, a method, a function
    assert_eq!(
        def_at(&mut c, &main_uri, 8, 22),
        Some((geo_uri.clone(), 15, 7))
    );
    assert_eq!(
        def_at(&mut c, &main_uri, 11, 12),
        Some((main_uri.clone(), 10, 8))
    );
    assert_eq!(
        def_at(&mut c, &main_uri, 12, 16),
        Some((geo_uri.clone(), 10, 11))
    );
    assert_eq!(
        def_at(&mut c, &main_uri, 10, 13),
        Some((main_uri.clone(), 3, 3))
    );
    // a module: its `module` line
    assert_eq!(
        def_at(&mut c, &main_uri, 0, 9),
        Some((geo_uri.clone(), 0, 7))
    );

    // hover: a variable's type; a function's signature and doc comment
    let r = c.request("textDocument/hover", at(&main_uri, 12, 12));
    let h = r.at(&["result", "contents", "value"]).as_str().unwrap();
    assert!(h.contains("let p: Point"), "{h}");
    assert_eq!(range(r.at(&["result", "range"])), (12, 12, 12, 13));
    let r = c.request("textDocument/hover", at(&main_uri, 12, 17));
    let h = r.at(&["result", "contents", "value"]).as_str().unwrap();
    assert!(h.contains("pub fn norm2(&self) -> f64"), "{h}");
    assert!(h.contains("The distance to the origin, squared."), "{h}");
    let r = c.request("textDocument/hover", at(&main_uri, 10, 13));
    let h = r.at(&["result", "contents", "value"]).as_str().unwrap();
    assert!(
        h.contains("fn inc(n: i32) -> i32") && h.contains("Adds one."),
        "{h}"
    );

    // completion: after `p.`, and names in scope
    let typing = GOOD.replace("    println(k)\n", "    println(k)\n    p.\n");
    change(&mut c, &main_uri, 4, &typing);
    let l = labels(&c.request("textDocument/completion", at(&main_uri, 12, 6)));
    for want in ["x", "y", "norm2"] {
        assert!(l.iter().any(|x| x == want), "{want} in {l:?}");
    }
    let typing = GOOD.replace("    println(k)\n", "    println(k)\n    in\n");
    change(&mut c, &main_uri, 5, &typing);
    let l = labels(&c.request("textDocument/completion", at(&main_uri, 12, 6)));
    assert!(l.iter().any(|x| x == "inc"), "{l:?}");

    // formatting: one edit replacing the whole document (which does not
    // end with a newline yet)
    let messy = "fn main()  {\nlet x=1\n    println( x )\n}";
    change(&mut c, &main_uri, 6, messy);
    let r = c.request("textDocument/formatting", doc(&main_uri));
    let edits = r.get("result").as_array().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(range(edits[0].get("range")), (0, 0, 3, 1));
    assert_eq!(
        edits[0].get("newText").as_str(),
        Some("fn main() {\n    let x = 1\n    println(x)\n}\n")
    );

    // an unsupported request
    let r = c.request("textDocument/rename", at(&main_uri, 0, 0));
    assert_eq!(r.at(&["error", "code"]).as_f64(), Some(-32601.0));

    c.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn survives_bad_input() {
    let mut c = Client::start();
    // invalid JSON: a parse error response, and the server goes on
    let body = "{not json";
    write!(c.stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
    c.stdin.flush().unwrap();
    let m = c.recv();
    assert_eq!(m.at(&["error", "code"]).as_f64(), Some(-32700.0));
    c.initialize();
    let dir = scratch("bad");
    let uri = path_to_uri(&dir.join("scratch.xr"));
    open(&mut c, &uri, "fn main() {\n    let x = (1 +\n");
    let ds = c.diagnostics_for(&uri);
    assert_eq!(ds.len(), 1);
    for (l, ch) in [(0, 0), (1, 9), (1, 99), (99, 0)] {
        for m in [
            "textDocument/hover",
            "textDocument/definition",
            "textDocument/completion",
        ] {
            let r = c.request(m, at(&uri, l, ch));
            assert!(r.get("error").is_null(), "{m}: {r}");
        }
    }
    let r = c.request("textDocument/documentSymbol", doc(&uri));
    assert!(r.get("error").is_null());
    c.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

// closures, spawn blocks, format arguments and `for` loops are desugared;
// names in them still lead to their own declarations
const DESUGARED: &str = "fn main() {
    let first = 1
    let second = 2
    let f = |a: i32| a + first + second
    println(f(1))
    let v: Vec<i32> = Vec.new()
    for x in v {
        println(\"{} {}\", x, first)
    }
    let h = spawn move {
        println(second)
    }
    h.join()
}

fn pick<T>(a: T, b: T) -> T {
    a
}
";

#[test]
fn definitions_in_desugared_code() {
    let dir = scratch("desugar");
    let uri = path_to_uri(&dir.join("main.xr"));
    let mut c = Client::start();
    c.initialize();
    open(&mut c, &uri, DESUGARED);
    assert!(c.diagnostics_for(&uri).is_empty());
    let local = |l, col| Some((uri.clone(), l, col));
    // captured by a closure: `first`, `second`; the parameter `a`
    assert_eq!(def_at(&mut c, &uri, 3, 26), local(1, 8));
    assert_eq!(def_at(&mut c, &uri, 3, 34), local(2, 8));
    assert_eq!(def_at(&mut c, &uri, 3, 22), local(3, 13));
    // a type name inside the closure is not a variable
    assert_eq!(def_at(&mut c, &uri, 3, 17), None);
    let r = c.request("textDocument/hover", at(&uri, 3, 17));
    let h = r.at(&["result", "contents", "value"]).as_str().unwrap();
    assert!(h.contains("i32") && !h.contains("let"), "{h}");
    // the closure's type is readable
    let r = c.request("textDocument/hover", at(&uri, 4, 12));
    let h = r.at(&["result", "contents", "value"]).as_str().unwrap();
    assert!(h.contains("let f: |i32| -> i32"), "{h}");
    // the iterable of `for`, not the `iter` call made for it
    assert_eq!(def_at(&mut c, &uri, 6, 13), local(5, 8));
    // format arguments, and the formatting function itself
    assert_eq!(def_at(&mut c, &uri, 7, 25), local(6, 8));
    assert_eq!(def_at(&mut c, &uri, 7, 29), local(1, 8));
    let (u, _, _) = def_at(&mut c, &uri, 7, 10).unwrap();
    assert!(u.ends_with("std.prelude.xr"), "{u}");
    // captured by a spawn block
    assert_eq!(def_at(&mut c, &uri, 10, 17), local(2, 8));
    // a generic parameter
    assert_eq!(def_at(&mut c, &uri, 15, 14), local(15, 8));
    c.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn completion_details() {
    let dir = scratch("complete");
    let uri = path_to_uri(&dir.join("main.xr"));
    let mut c = Client::start();
    c.initialize();
    // a file that has never parsed: its names, by a lenient scan, and the prelude
    let broken = "import std.io\n\nfn helper(x: i32) -> i32 {\n    x\n}\n\nfn main() {\n    let count = (1 +\n    he\n";
    open(&mut c, &uri, broken);
    let l = labels(&c.request("textDocument/completion", at(&uri, 8, 6)));
    assert!(l.iter().any(|x| x == "helper"), "{l:?}");
    let l = labels(&c.request("textDocument/completion", at(&uri, 8, 4)));
    for want in ["helper", "count", "io", "main", "println", "let"] {
        assert!(l.iter().any(|x| x == want), "{want} in {l:?}");
    }
    // the prelude's helpers for compiler-generated code are not offered
    for hidden in [
        "fmt__display",
        "fmt__piece",
        "write_str",
        "str_eq",
        "hash_of",
    ] {
        assert!(!l.iter().any(|x| x == hidden), "{hidden} in {l:?}");
    }
    // a Vec's private fields and helpers are not offered outside std.vec
    // (its method `len` is, though a private field has that name too)
    let text = "fn main() {\n    let v: Vec<i32> = Vec.new()\n    v.\n}\n";
    change(&mut c, &uri, 2, text);
    let l = labels(&c.request("textDocument/completion", at(&uri, 2, 6)));
    for want in ["push", "len"] {
        assert!(l.iter().any(|x| x == want), "{want} in {l:?}");
    }
    for hidden in ["ptr", "cap", "grow"] {
        assert!(!l.iter().any(|x| x == hidden), "{hidden} in {l:?}");
    }
    // after a number, nothing
    change(
        &mut c,
        &uri,
        3,
        "fn main() {\n    let v = 1\n    let n = 1.\n}\n",
    );
    let r = c.request("textDocument/completion", at(&uri, 2, 14));
    assert!(labels(&r).is_empty(), "{r}");
    // a notification sent with an id gets an answer
    let r = c.request("initialized", Json::obj([]));
    assert!(r.get("result").is_null() && r.get("error").is_null(), "{r}");
    let r = c.request("$/cancelRequest", Json::obj([("id", Json::num(99))]));
    assert!(r.get("error").is_null(), "{r}");
    c.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A project whose git dependency has not been fetched: the server runs no
/// git, writes no `xero.lock`, and says what to do in `xero.toml`.
#[cfg(unix)]
#[test]
fn unfetched_git_dependency() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("gitdep");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let marker = dir.join("git-was-run");
    let git = bin.join("git");
    std::fs::write(
        &git,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let proj = dir.join("app");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(
        proj.join("xero.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nstrutil = { git = \"https://example.invalid/strutil\" }\n",
    )
    .unwrap();
    let main = "import strutil\n\nfn main() {\n    println(strutil.f())\n}\n";
    std::fs::write(proj.join("src/main.xr"), main).unwrap();
    let uri = path_to_uri(&proj.join("src/main.xr"));
    let toml_uri = path_to_uri(&proj.join("xero.toml"));
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut c = Client::start_with_path(Some(&path));
    c.initialize();
    open(&mut c, &uri, main);
    let ds = c.diagnostics_for(&toml_uri);
    assert_eq!(ds.len(), 1, "{ds:?}");
    let m = ds[0].get("message").as_str().unwrap();
    assert!(
        m.contains("`strutil` is not fetched yet") && m.contains("xeroc build"),
        "{m}"
    );
    assert_eq!(range(ds[0].get("range")).0, 5);
    // edits do not try again
    change(&mut c, &uri, 2, &format!("{main}\n"));
    c.request("textDocument/hover", at(&uri, 0, 0));
    c.finish();
    assert!(!marker.exists(), "git was run");
    assert!(!proj.join("xero.lock").exists(), "xero.lock was written");
    assert!(!proj.join("build").exists(), "build/ was created");
    let _ = std::fs::remove_dir_all(&dir);
}
