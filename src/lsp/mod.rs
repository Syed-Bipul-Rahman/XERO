//! `xeroc lsp`: a language server (the Language Server Protocol, JSON-RPC
//! 2.0 over stdin/stdout with `Content-Length` framing) for editors.
//!
//! Diagnostics come from the real front end (parser, checker, borrow
//! checker) run on the editor's unsaved text; go to definition, hover and
//! completion use what the checker records while checking
//! (`check::record`). Messages are handled one at a time; edits that arrive
//! together are checked once, after the last of them (a natural debounce).
//! Projects are resolved read-only: the server never fetches dependencies
//! or writes `xero.lock`. Only protocol messages go to stdout; logs go to
//! stderr.

pub mod analysis;
pub mod features;
pub mod json;
pub mod text;

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use analysis::{analyze, Analysis};
use features::{range_json, CompletionCx};
use json::Json;
use text::{path_to_uri, uri_to_path, LineIndex};

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
const INTERNAL_ERROR: i32 = -32603;
const SERVER_NOT_INITIALIZED: i32 = -32002;

struct Doc {
    path: PathBuf,
    text: String,
    /// Needs checking (changed since the last analysis).
    dirty: bool,
    /// The analysis of the current text, once checked.
    analysis: Option<Analysis>,
    /// The last analysis in which the file parsed (for completion while
    /// the text is incomplete).
    good: Option<Analysis>,
    /// The last document symbols (for when the text does not parse).
    symbols: Option<Json>,
    /// The diagnostics its own analysis found in it.
    own_diags: Vec<Json>,
}

impl Doc {
    /// The text changed: the analysis is out of date (but kept for
    /// completion if the text parsed).
    fn retire(&mut self) {
        if let Some(a) = self.analysis.take() {
            if a.checked {
                self.good = Some(a);
            }
        }
    }
}

struct Server {
    out: std::io::Stdout,
    docs: HashMap<String, Doc>,
    /// For each checked document: the URIs it published diagnostics to.
    published: HashMap<String, HashSet<String>>,
    initialized: bool,
    shutdown: bool,
}

/// Read one message: `None` at the end of input.
fn read_message(r: &mut impl BufRead) -> std::io::Result<Option<String>> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let l = line.trim_end_matches(['\r', '\n']);
        if l.is_empty() {
            if len.is_some() {
                break;
            }
            continue;
        }
        if let Some((k, v)) = l.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().ok();
            }
        }
    }
    let n = len.unwrap_or(0);
    if n > 1 << 30 {
        return Err(std::io::Error::other("message too large"));
    }
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf)?;
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

/// Run the server on stdin/stdout. Returns the process exit code.
pub fn run() -> i32 {
    // the checker recurses deeply on deeply nested code
    let h = std::thread::Builder::new()
        .name("xeroc-lsp".into())
        .stack_size(256 << 20)
        .spawn(serve);
    match h.map(|h| h.join()) {
        Ok(Ok(code)) => code,
        _ => 1,
    }
}

fn serve() -> i32 {
    let (tx, rx) = mpsc::channel::<Option<String>>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut r = stdin.lock();
        loop {
            match read_message(&mut r) {
                Ok(Some(m)) => {
                    if tx.send(Some(m)).is_err() {
                        break;
                    }
                }
                Ok(None) | Err(_) => {
                    let _ = tx.send(None);
                    break;
                }
            }
        }
    });
    let mut s = Server {
        out: std::io::stdout(),
        docs: HashMap::new(),
        published: HashMap::new(),
        initialized: false,
        shutdown: false,
    };
    // a panic (a checker bug) fails one message, not the server: the
    // default hook reports it on stderr
    loop {
        let Ok(Some(msg)) = rx.recv() else {
            // the client went away without `exit`
            return 1;
        };
        let mut batch = vec![msg];
        while let Ok(m) = rx.try_recv() {
            match m {
                Some(m) => batch.push(m),
                None => break,
            }
        }
        for m in batch {
            if let Some(code) = s.handle_text(&m) {
                return code;
            }
        }
        s.check_dirty();
    }
}

impl Server {
    fn send(&mut self, msg: Json) {
        let body = msg.to_string();
        let mut o = self.out.lock();
        let _ = write!(o, "Content-Length: {}\r\n\r\n{}", body.len(), body);
        let _ = o.flush();
    }

    fn respond(&mut self, id: Json, result: Json) {
        self.send(Json::obj([
            ("jsonrpc", Json::str("2.0")),
            ("id", id),
            ("result", result),
        ]));
    }

    fn respond_err(&mut self, id: Json, code: i32, message: &str) {
        self.send(Json::obj([
            ("jsonrpc", Json::str("2.0")),
            ("id", id),
            (
                "error",
                Json::obj([("code", Json::num(code)), ("message", Json::str(message))]),
            ),
        ]));
    }

    fn notify(&mut self, method: &str, params: Json) {
        self.send(Json::obj([
            ("jsonrpc", Json::str("2.0")),
            ("method", Json::str(method)),
            ("params", params),
        ]));
    }

    /// Handle one message; `Some(code)` to exit.
    fn handle_text(&mut self, text: &str) -> Option<i32> {
        let msg = match Json::parse(text) {
            Ok(m) => m,
            Err(e) => {
                self.respond_err(Json::Null, PARSE_ERROR, &format!("invalid JSON: {e}"));
                return None;
            }
        };
        let id = msg.get("id").clone();
        let Some(method) = msg.get("method").as_str().map(str::to_string) else {
            // a response to a request of ours (we send none), or garbage
            if !id.is_null() && msg.get("result").is_null() && msg.get("error").is_null() {
                self.respond_err(id, INVALID_REQUEST, "a message needs a `method`");
            }
            return None;
        };
        if method == "exit" {
            return Some(if self.shutdown { 0 } else { 1 });
        }
        let params = msg.get("params").clone();
        let is_request = !id.is_null();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.dispatch(&method, &params, is_request)
        }));
        match r {
            Ok(Some(Ok(result))) if is_request => self.respond(id, result),
            Ok(Some(Err((code, m)))) if is_request => self.respond_err(id, code, &m),
            // a notification sent with an id still gets an answer
            Ok(None) if is_request => self.respond(id, Json::Null),
            Ok(_) => {}
            Err(_) => {
                eprintln!("xeroc lsp: internal error while handling `{method}`");
                if is_request {
                    self.respond_err(id, INTERNAL_ERROR, "internal error in xeroc");
                }
            }
        }
        None
    }

    /// `None` for notifications.
    fn dispatch(
        &mut self,
        method: &str,
        params: &Json,
        is_request: bool,
    ) -> Option<Result<Json, (i32, String)>> {
        if !self.initialized && method != "initialize" {
            return is_request.then(|| Err((SERVER_NOT_INITIALIZED, "not initialized".into())));
        }
        if self.shutdown && is_request {
            return Some(Err((INVALID_REQUEST, "the server is shutting down".into())));
        }
        let uri = params
            .at(&["textDocument", "uri"])
            .as_str()
            .unwrap_or("")
            .to_string();
        match method {
            "initialize" => {
                self.initialized = true;
                Some(Ok(capabilities()))
            }
            "initialized"
            | "$/cancelRequest"
            | "$/setTrace"
            | "workspace/didChangeConfiguration" => None,
            "shutdown" => {
                self.shutdown = true;
                Some(Ok(Json::Null))
            }
            "textDocument/didOpen" => {
                let text = params.at(&["textDocument", "text"]).as_str().unwrap_or("");
                // only Xero files (a client may open others, e.g. `xero.toml`)
                let lang = params.at(&["textDocument", "languageId"]).as_str();
                let xero =
                    |p: &PathBuf| lang == Some("xero") || p.extension().is_some_and(|e| e == "xr");
                if let Some(path) = uri_to_path(&uri).filter(xero) {
                    self.docs.insert(
                        uri,
                        Doc {
                            path,
                            text: text.to_string(),
                            dirty: true,
                            analysis: None,
                            good: None,
                            symbols: None,
                            own_diags: Vec::new(),
                        },
                    );
                }
                None
            }
            "textDocument/didChange" => {
                if let Some(d) = self.docs.get_mut(&uri) {
                    for c in params.get("contentChanges").as_array().unwrap_or(&[]) {
                        apply_change(&mut d.text, c);
                    }
                    d.dirty = true;
                    d.retire();
                }
                None
            }
            "textDocument/didSave" => {
                // other files may depend on the saved one
                for d in self.docs.values_mut() {
                    d.dirty = true;
                }
                None
            }
            "textDocument/didClose" => {
                self.docs.remove(&uri);
                let to: Vec<String> = self
                    .published
                    .remove(&uri)
                    .map(|s| s.into_iter().collect())
                    .unwrap_or_default();
                for u in to.into_iter().chain([uri]) {
                    if !self.docs.contains_key(&u) {
                        self.publish(&u, Vec::new());
                    }
                }
                None
            }
            "textDocument/formatting" => Some(self.formatting(&uri)),
            "textDocument/documentSymbol" => Some(self.symbols(&uri)),
            "textDocument/definition" => Some(self.at_position(&uri, params, features::definition)),
            "textDocument/hover" => Some(self.at_position(&uri, params, features::hover)),
            "textDocument/completion" => Some(self.completion(&uri, params)),
            _ if is_request => Some(Err((
                METHOD_NOT_FOUND,
                format!("unsupported method `{method}`"),
            ))),
            _ => None,
        }
    }

    // ---------------------------------------------------------- checking

    /// Check every edited document and publish its diagnostics.
    fn check_dirty(&mut self) {
        let dirty: Vec<String> = self
            .docs
            .iter()
            .filter(|(_, d)| d.dirty)
            .map(|(u, _)| u.clone())
            .collect();
        for uri in dirty {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.ensure_analysis(&uri);
            }));
            if r.is_err() {
                eprintln!("xeroc lsp: internal error while checking {uri}");
                if let Some(d) = self.docs.get_mut(&uri) {
                    d.dirty = false;
                }
            }
        }
    }

    /// The text of open documents, else the file system.
    fn reader(&self) -> impl Fn(&Path) -> std::io::Result<String> + '_ {
        move |p: &Path| {
            for d in self.docs.values() {
                if d.path == p {
                    return Ok(d.text.clone());
                }
            }
            for d in self.docs.values() {
                if features::same_file(&d.path, p) {
                    return Ok(d.text.clone());
                }
            }
            std::fs::read_to_string(p)
        }
    }

    /// Check `uri` if it changed, and publish its diagnostics.
    fn ensure_analysis(&mut self, uri: &str) {
        let Some(d) = self.docs.get(uri) else { return };
        if !d.dirty && d.analysis.is_some() {
            return;
        }
        let path = d.path.clone();
        let a = analyze(&path, &self.reader());
        let diags = self.diagnostics(uri, &a);
        let d = self.docs.get_mut(uri).unwrap();
        d.dirty = false;
        d.retire();
        d.analysis = Some(a);
        let prev = self.published.remove(uri).unwrap_or_default();
        let mut now = HashSet::new();
        now.insert(uri.to_string());
        for u in diags.keys() {
            now.insert(u.clone());
        }
        let mut diags = diags;
        let own = diags.get(uri).cloned().unwrap_or_default();
        for u in prev.difference(&now) {
            // an open file that is checked itself keeps its own diagnostics
            let keep = match self.docs.get(u) {
                Some(d) if d.analysis.is_some() => d.own_diags.clone(),
                _ => Vec::new(),
            };
            self.publish(u, keep);
        }
        for u in &now {
            let ds = diags.remove(u).unwrap_or_default();
            self.publish(u, ds);
        }
        self.published.insert(uri.to_string(), now);
        self.docs.get_mut(uri).unwrap().own_diags = own;
    }

    /// The analysis to use for completion when the current one did not parse.
    fn good_analysis(&self, uri: &str) -> Option<&Analysis> {
        let d = self.docs.get(uri)?;
        match &d.analysis {
            Some(a) if a.checked => Some(a),
            _ => d.good.as_ref(),
        }
    }

    fn publish(&mut self, uri: &str, diags: Vec<Json>) {
        self.notify(
            "textDocument/publishDiagnostics",
            Json::obj([("uri", Json::str(uri)), ("diagnostics", Json::Arr(diags))]),
        );
    }

    /// Diagnostics by URI. Those in files without one (the standard
    /// library, generated code) are shown at the top of the checked file;
    /// problems of the project's manifest are shown in `xero.toml`.
    fn diagnostics(&self, uri: &str, a: &Analysis) -> HashMap<String, Vec<Json>> {
        let mut out: HashMap<String, Vec<Json>> = HashMap::new();
        let open_uri = |p: &Path| {
            self.docs
                .iter()
                .find(|(_, d)| features::same_file(&d.path, p))
                .map(|(u, _)| u.clone())
                .unwrap_or_else(|| path_to_uri(p))
        };
        for d in &a.diags {
            let (target, range, message) = match (a.real_path(d.span.file), a.range(d.span)) {
                (Some(p), Some(r)) => (open_uri(&p), r, d.message_with_help()),
                _ => {
                    let where_ = a
                        .file(d.span.file)
                        .filter(|_| d.span != Default::default())
                        .map(|f| {
                            let (l, c) = f.lines.position(&f.text, d.span.lo as usize);
                            format!(" (in {}:{}:{})", f.path, l + 1, c + 1)
                        })
                        .unwrap_or_default();
                    (
                        uri.to_string(),
                        ((0, 0), (0, 0)),
                        format!(
                            "{}{where_}{}",
                            d.message,
                            &d.message_with_help()[d.message.len()..]
                        ),
                    )
                }
            };
            let related: Vec<Json> = d
                .notes
                .iter()
                .filter_map(|(sp, m)| {
                    Some(Json::obj([
                        ("location", features::location(a, *sp)?),
                        ("message", Json::str(m.clone())),
                    ]))
                })
                .collect();
            let mut o = vec![
                ("range".to_string(), range_json(range)),
                ("severity".to_string(), Json::num(1)),
                ("source".to_string(), Json::str("xeroc")),
                ("message".to_string(), Json::str(message)),
            ];
            if !related.is_empty() {
                o.push(("relatedInformation".to_string(), Json::Arr(related)));
            }
            out.entry(target).or_default().push(Json::Obj(o));
        }
        for p in &a.project_problems {
            out.entry(open_uri(&p.path)).or_default().push(Json::obj([
                ("range", range_json(((p.line, 0), (p.line, p.end)))),
                ("severity", Json::num(1)),
                ("source", Json::str("xeroc")),
                ("message", Json::str(p.message.clone())),
            ]));
        }
        out
    }

    // ---------------------------------------------------------- requests

    fn doc(&self, uri: &str) -> Result<&Doc, (i32, String)> {
        self.docs
            .get(uri)
            .ok_or((INVALID_PARAMS, format!("document `{uri}` is not open")))
    }

    fn formatting(&mut self, uri: &str) -> Result<Json, (i32, String)> {
        let d = self.doc(uri)?;
        match features::formatting(&d.text) {
            Ok(edits) => Ok(edits),
            Err(e) => {
                eprintln!("xeroc lsp: cannot format {uri}: {e}");
                Ok(Json::Null)
            }
        }
    }

    fn symbols(&mut self, uri: &str) -> Result<Json, (i32, String)> {
        let d = self.doc(uri)?;
        let syms = features::document_symbols(&d.text);
        let d = self.docs.get_mut(uri).unwrap();
        match syms {
            Some(s) => {
                d.symbols = Some(s.clone());
                Ok(s)
            }
            None => Ok(d.symbols.clone().unwrap_or(Json::Arr(Vec::new()))),
        }
    }

    fn offset(&self, uri: &str, params: &Json) -> Result<usize, (i32, String)> {
        let d = self.doc(uri)?;
        let (Some(line), Some(col)) = (
            params.at(&["position", "line"]).as_u32(),
            params.at(&["position", "character"]).as_u32(),
        ) else {
            return Err((INVALID_PARAMS, "missing position".into()));
        };
        Ok(LineIndex::new(&d.text).offset(&d.text, line, col))
    }

    fn at_position(
        &mut self,
        uri: &str,
        params: &Json,
        f: fn(&Analysis, &str, usize) -> Json,
    ) -> Result<Json, (i32, String)> {
        let off = self.offset(uri, params)?;
        self.ensure_analysis(uri);
        let d = self.doc(uri)?;
        Ok(match (&d.analysis, &d.good) {
            (Some(a), _) if a.checked => f(a, &d.text, off),
            // the text does not parse now: the last analysis that did is
            // still right before the first change
            (_, Some(g)) if unchanged_before(&g.files[0].text, &d.text, off) => f(g, &d.text, off),
            (Some(a), _) => f(a, &d.text, off),
            _ => Json::Null,
        })
    }

    fn completion(&mut self, uri: &str, params: &Json) -> Result<Json, (i32, String)> {
        let off = self.offset(uri, params)?;
        self.ensure_analysis(uri);
        let d = self.doc(uri)?;
        let text = d.text.clone();
        let path = d.path.clone();
        let (cx, p0) = features::completion_cx(&text, off);
        let prefix = text[p0..off.max(p0)].to_string();
        // the text without what is being typed: `recv.pre|` -> `recv|`,
        // `pre|` -> `|`, which more often checks
        let cut = match cx {
            CompletionCx::Member { dot, .. } => dot,
            CompletionCx::Scope | CompletionCx::Nothing => p0,
        };
        let with_root = |s: &Server, root_text: &str| {
            let read = s.reader();
            analyze(&path, &|p: &Path| {
                if p == path.as_path() {
                    Ok(root_text.to_string())
                } else {
                    read(p)
                }
            })
        };
        let patched = format!("{}{}", &text[..cut], &text[off..]);
        let items = match cx {
            CompletionCx::Nothing => Vec::new(),
            CompletionCx::Member { recv_lo, dot } => {
                let a = with_root(self, &patched);
                features::member_completion(&a, &text, recv_lo, dot)
            }
            CompletionCx::Scope => {
                let current = self.docs[uri].analysis.as_ref().filter(|a| a.checked);
                match current {
                    Some(a) => features::scope_completion(a, off),
                    None => {
                        let a = with_root(self, &patched);
                        if a.checked {
                            features::scope_completion(&a, cut)
                        } else {
                            match self.good_analysis(uri) {
                                Some(g) => features::scope_completion(g, off),
                                // never parsed: its names by a lenient
                                // scan, and the prelude (from an empty file)
                                None => {
                                    let empty = with_root(self, "");
                                    let mut items = features::lenient_scope(&text, off);
                                    items.extend(features::scope_completion(&empty, 0));
                                    items
                                }
                            }
                        }
                    }
                }
            }
        };
        Ok(Json::obj([
            ("isIncomplete", Json::Bool(false)),
            ("items", Json::Arr(features::filter_prefix(items, &prefix))),
        ]))
    }
}

/// Are `old` and `new` the same up to the end of the line after `off`?
fn unchanged_before(old: &str, new: &str, off: usize) -> bool {
    let end = new[off.min(new.len())..]
        .find('\n')
        .map(|i| off + i)
        .unwrap_or(new.len());
    old.len() >= end && new.is_char_boundary(end) && old.as_bytes()[..end] == new.as_bytes()[..end]
}

/// Apply one `contentChanges` entry: a whole new text, or a range edit.
fn apply_change(text: &mut String, c: &Json) {
    let Some(new) = c.get("text").as_str() else {
        return;
    };
    let r = c.get("range");
    if r.is_null() {
        *text = new.to_string();
        return;
    }
    let li = LineIndex::new(text);
    let pos = |k: &str| {
        let p = r.get(k);
        li.offset(
            text,
            p.get("line").as_u32().unwrap_or(0),
            p.get("character").as_u32().unwrap_or(0),
        )
    };
    let (a, b) = (pos("start"), pos("end"));
    let (a, b) = (a.min(b), a.max(b));
    text.replace_range(a..b, new);
}

fn capabilities() -> Json {
    Json::obj([
        (
            "capabilities",
            Json::obj([
                (
                    "textDocumentSync",
                    Json::obj([
                        ("openClose", Json::Bool(true)),
                        ("change", Json::num(1)),
                        ("save", Json::obj([("includeText", Json::Bool(false))])),
                    ]),
                ),
                ("hoverProvider", Json::Bool(true)),
                ("definitionProvider", Json::Bool(true)),
                ("documentSymbolProvider", Json::Bool(true)),
                ("documentFormattingProvider", Json::Bool(true)),
                (
                    "completionProvider",
                    Json::obj([("triggerCharacters", Json::Arr(vec![Json::str(".")]))]),
                ),
            ]),
        ),
        (
            "serverInfo",
            Json::obj([
                ("name", Json::str("xeroc")),
                ("version", Json::str(env!("CARGO_PKG_VERSION"))),
            ]),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing() {
        let input = "Content-Length: 2\r\n\r\n{}Content-Type: x\r\ncontent-length: 4\r\n\r\nnull";
        let mut r = std::io::BufReader::new(input.as_bytes());
        assert_eq!(read_message(&mut r).unwrap().as_deref(), Some("{}"));
        assert_eq!(read_message(&mut r).unwrap().as_deref(), Some("null"));
        assert_eq!(read_message(&mut r).unwrap(), None);
    }

    #[test]
    fn incremental_changes() {
        let mut t = "fn main() {\n    let é = 1\n}\n".to_string();
        let c = Json::parse(
            r#"{"range":{"start":{"line":1,"character":8},"end":{"line":1,"character":9}},"text":"x"}"#,
        )
        .unwrap();
        apply_change(&mut t, &c);
        assert_eq!(t, "fn main() {\n    let x = 1\n}\n");
        apply_change(&mut t, &Json::parse(r#"{"text":"all"}"#).unwrap());
        assert_eq!(t, "all");
    }

    #[test]
    fn unchanged_prefix() {
        assert!(unchanged_before("ab\ncd", "ab\nxy", 1));
        assert!(!unchanged_before("ab\ncd", "ab\nxy", 4));
    }
}
