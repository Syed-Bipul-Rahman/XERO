//! The language features: document symbols, go to definition, hover,
//! completion and formatting. Each takes the document's text (and an
//! analysis of it) and returns the LSP result as JSON.

use std::path::{Path, PathBuf};

use crate::ast::{self, ItemKind};
use crate::check::record::{Member, SymKind};
use crate::diag::Span;

use super::analysis::Analysis;
use super::json::Json;
use super::text::{path_to_uri, LineIndex};

pub fn pos_json((line, col): (u32, u32)) -> Json {
    Json::obj([("line", Json::num(line)), ("character", Json::num(col))])
}

pub fn range_json(r: ((u32, u32), (u32, u32))) -> Json {
    Json::obj([("start", pos_json(r.0)), ("end", pos_json(r.1))])
}

fn span_range(text: &str, li: &LineIndex, s: Span) -> Json {
    range_json((
        li.position(text, s.lo as usize),
        li.position(text, s.hi as usize),
    ))
}

// ------------------------------------------------------------ symbols

/// The symbols of a document (parsed on its own); `None` if it does not parse.
pub fn document_symbols(text: &str) -> Option<Json> {
    let toks = crate::lexer::lex(0, text).ok()?;
    let m = crate::parser::parse_module(0, toks).ok()?;
    let li = LineIndex::new(text);
    let src = |s: Span| {
        text.get(s.lo as usize..s.hi as usize)
            .unwrap_or("")
            .to_string()
    };
    let sym = |name: String, kind: u32, range: Span, sel: Span, children: Vec<Json>| {
        let mut o = vec![
            ("name".to_string(), Json::str(name)),
            ("kind".to_string(), Json::num(kind)),
            ("range".to_string(), span_range(text, &li, range.to(sel))),
            ("selectionRange".to_string(), span_range(text, &li, sel)),
        ];
        if !children.is_empty() {
            o.push(("children".to_string(), Json::Arr(children)));
        }
        Json::Obj(o)
    };
    let fn_sym = |f: &ast::FnDecl, kind: u32| {
        sym(f.name.name.clone(), kind, f.span, f.name.span, Vec::new())
    };
    let mut out = Vec::new();
    for it in &m.items {
        let s = match &it.kind {
            ItemKind::Import(_) => continue,
            ItemKind::Fn(f) => sym(f.name.name.clone(), 12, it.span, f.name.span, Vec::new()),
            ItemKind::Struct(d) => {
                let fields = d
                    .fields
                    .iter()
                    .map(|f| {
                        sym(
                            f.name.name.clone(),
                            8,
                            f.name.span.to(f.ty.span),
                            f.name.span,
                            Vec::new(),
                        )
                    })
                    .collect();
                sym(d.name.name.clone(), 23, it.span, d.name.span, fields)
            }
            ItemKind::Enum(d) => {
                let vs = d
                    .variants
                    .iter()
                    .map(|v| {
                        sym(
                            v.name.name.clone(),
                            22,
                            v.name.span,
                            v.name.span,
                            Vec::new(),
                        )
                    })
                    .collect();
                sym(d.name.name.clone(), 10, it.span, d.name.span, vs)
            }
            ItemKind::Trait(t) => {
                let ms = t.methods.iter().map(|f| fn_sym(f, 6)).collect();
                sym(t.name.name.clone(), 11, it.span, t.name.span, ms)
            }
            ItemKind::Impl(i) => {
                let name = match &i.trait_ref {
                    Some(t) => format!("impl {} for {}", src(t.span), src(i.self_ty.span)),
                    None => format!("impl {}", src(i.self_ty.span)),
                };
                let ms = i.methods.iter().map(|(_, f)| fn_sym(f, 6)).collect();
                sym(name, 19, it.span.to(i.span), i.self_ty.span, ms)
            }
            ItemKind::TypeAlias { name, .. } => {
                sym(name.name.clone(), 26, it.span, name.span, Vec::new())
            }
            ItemKind::Const { name, .. } => {
                sym(name.name.clone(), 14, it.span, name.span, Vec::new())
            }
            ItemKind::Static { name, .. } => {
                sym(name.name.clone(), 13, it.span, name.span, Vec::new())
            }
        };
        out.push(s);
    }
    Some(Json::Arr(out))
}

// ----------------------------------------------------------- locations

/// Where a declaration is, for the editor: its file (the standard
/// library's sources are written to a cache directory) and range.
pub fn location(a: &Analysis, def: Span) -> Option<Json> {
    let path = match a.real_path(def.file) {
        Some(p) => p,
        None => std_file(a, def.file)?,
    };
    // a module: its `module a.b` line, if it has one
    let mut def = def;
    if def.lo == 0 && def.hi == 0 {
        let text = &a.file(def.file)?.text;
        let mut at = 0;
        for l in text.split_inclusive('\n') {
            if let Some(rest) = l.strip_prefix("module ") {
                let name = rest.trim_end();
                let lo = at + "module ".len();
                def = Span::new(def.file, lo as u32, (lo + name.len()) as u32);
                break;
            }
            at += l.len();
        }
    }
    Some(Json::obj([
        ("uri", Json::str(path_to_uri(&path))),
        ("range", range_json(a.range(def)?)),
    ]))
}

/// The per-user directory for the standard library's sources:
/// `$XDG_CACHE_HOME` or `~/.cache` (Unix), `~/Library/Caches` (macOS),
/// `%LOCALAPPDATA%` (Windows), then `xeroc/std-<version>`. Created private
/// (0700 on Unix); `None` if it, or a directory on the way that xeroc
/// creates, is a symbolic link.
fn std_cache_dir() -> Option<PathBuf> {
    let env_dir = |k: &str| {
        std::env::var_os(k)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let base = if cfg!(windows) {
        env_dir("LOCALAPPDATA")?
    } else if cfg!(target_os = "macos") {
        env_dir("HOME")?.join("Library").join("Caches")
    } else {
        env_dir("XDG_CACHE_HOME").or_else(|| Some(env_dir("HOME")?.join(".cache")))?
    };
    let xeroc = base.join("xeroc");
    let dir = xeroc.join(format!("std-{}", env!("CARGO_PKG_VERSION")));
    for d in [&base, &xeroc, &dir] {
        match std::fs::symlink_metadata(d) {
            Ok(m) if m.file_type().is_symlink() && d != &base => return None,
            Ok(m) if !m.is_dir() && !m.file_type().is_symlink() => return None,
            Ok(_) => {}
            Err(_) => {
                let mut b = std::fs::DirBuilder::new();
                #[cfg(unix)]
                std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
                b.create(d).ok()?;
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for d in [&xeroc, &dir] {
            let m = std::fs::symlink_metadata(d).ok()?;
            if m.permissions().mode() & 0o077 != 0 {
                std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).ok()?;
            }
        }
    }
    Some(dir)
}

/// A standard library module's source, written out so editors can open it.
fn std_file(a: &Analysis, file: u32) -> Option<PathBuf> {
    let f = a.file(file)?;
    let name = f.path.strip_prefix('<')?.strip_suffix('>')?;
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dir = std_cache_dir()?;
    let p = dir.join(format!("{safe}.xr"));
    match std::fs::symlink_metadata(&p) {
        Ok(m) if m.file_type().is_symlink() || !m.is_file() => return None,
        Ok(_) if std::fs::read(&p).ok().as_deref() == Some(f.text.as_bytes()) => return Some(p),
        _ => {}
    }
    // a new file (never through an existing name), then renamed into place
    let tmp = dir.join(format!(".{safe}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut o| std::io::Write::write_all(&mut o, f.text.as_bytes()));
    if written.is_err() || std::fs::rename(&tmp, &p).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    Some(p)
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The identifier around byte `off`.
fn word_at(text: &str, off: usize) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    let off = off.min(b.len());
    let mut lo = off;
    while lo > 0 && is_ident(b[lo - 1]) {
        lo -= 1;
    }
    let mut hi = off;
    while hi < b.len() && is_ident(b[hi]) {
        hi += 1;
    }
    (lo < hi).then_some((lo, hi))
}

/// The innermost function of file 0 containing `off`.
fn enclosing_fn(a: &Analysis, off: usize) -> Option<Span> {
    let off = off as u32;
    a.rec
        .fns
        .iter()
        .filter(|s| s.file == 0 && s.lo <= off && off <= s.hi)
        .min_by_key(|s| s.hi - s.lo)
        .copied()
}

/// The declaration the name at `off` refers to.
pub fn definition_span(a: &Analysis, text: &str, off: usize) -> Option<(Span, Span)> {
    if let Some(r) = a.ref_at(off) {
        return Some(r);
    }
    // not resolved by the checker (e.g. inside a function that failed to
    // check, or a variable captured by a closure): the nearest earlier
    // variable of that name in the same function, a generic parameter, else
    // an item of the module or the prelude
    let (lo, hi) = word_at(text, off)?;
    let name = &text[lo..hi];
    let at = Span::new(0, lo as u32, hi as u32);
    // a field or method name (after `.`) is never a variable or an item
    if text[..lo].trim_end().ends_with('.') {
        return None;
    }
    if let Some(f) = enclosing_fn(a, off) {
        if let Some(l) = a
            .rec
            .locals
            .iter()
            .filter(|l| l.name == name && l.span.file == 0)
            .filter(|l| l.span.lo >= f.lo && l.span.hi <= lo as u32)
            .max_by_key(|l| l.span.lo)
        {
            return Some((at, l.span));
        }
    }
    if let Some(g) = generic_param(text, off, name) {
        return Some((at, g));
    }
    let item = |path_or_file: Result<&str, u32>, imported_ok: bool| {
        let m = a.rec.modules.iter().find(|m| match path_or_file {
            Ok(p) => m.path == p,
            Err(f) => m.file == f,
        })?;
        let it = m
            .items
            .iter()
            .find(|i| i.name == name && (imported_ok || i.public && !i.imported))?;
        it.def
    };
    let d = item(Err(0), true)
        .or_else(|| item(Ok("std.prelude"), false))
        .or_else(|| {
            let (mpath, _) = crate::check::PRELUDE_TYPES
                .iter()
                .find(|(_, n)| *n == name)?;
            item(Ok(mpath), false)
        })?;
    Some((at, d))
}

/// The generic parameter `name` declared by the item (or method) around
/// `off`, from the document parsed on its own.
fn generic_param(text: &str, off: usize, name: &str) -> Option<Span> {
    let toks = crate::lexer::lex(0, text).ok()?;
    let m = crate::parser::parse_module(0, toks).ok()?;
    let off = off as u32;
    let inside = |s: Span| s.lo <= off && off <= s.hi;
    let find = |g: &ast::Generics| {
        g.params
            .iter()
            .chain(&g.outer)
            .find(|p| p.name.name == name)
            .map(|p| p.name.span)
    };
    for it in &m.items {
        if !inside(it.span) {
            continue;
        }
        let in_methods = |ms: &mut dyn Iterator<Item = &ast::FnDecl>| {
            ms.filter(|f| inside(f.span))
                .find_map(|f| find(&f.generics))
        };
        let r = match &it.kind {
            ItemKind::Fn(f) => find(&f.generics),
            ItemKind::Struct(d) => find(&d.generics),
            ItemKind::Enum(d) => find(&d.generics),
            ItemKind::TypeAlias { generics, .. } => find(generics),
            ItemKind::Trait(t) => in_methods(&mut t.methods.iter()).or_else(|| find(&t.generics)),
            ItemKind::Impl(i) => {
                in_methods(&mut i.methods.iter().map(|(_, f)| f)).or_else(|| find(&i.generics))
            }
            _ => None,
        };
        if r.is_some() {
            return r;
        }
    }
    None
}

pub fn definition(a: &Analysis, text: &str, off: usize) -> Json {
    match definition_span(a, text, off).and_then(|(_, d)| location(a, d)) {
        Some(l) => l,
        None => Json::Null,
    }
}

// ---------------------------------------------------------------- hover

pub fn hover(a: &Analysis, text: &str, off: usize) -> Json {
    let mut parts: Vec<String> = Vec::new();
    let mut span = None;
    if let Some((use_span, def)) = definition_span(a, text, off) {
        span = Some(use_span);
        if a.rec.local_spans.contains(&def) {
            let name = a
                .rec
                .locals
                .iter()
                .find(|l| l.span == def)
                .map(|l| l.name.clone())
                .unwrap_or_default();
            match a.rec.types.get(&def) {
                Some(t) if name == "self" => parts.push(format!("```xero\nself: {t}\n```")),
                Some(t) => parts.push(format!("```xero\nlet {name}: {t}\n```")),
                None => parts.push(format!("```xero\nlet {name}\n```")),
            }
        } else if def.lo == 0 && def.hi == 0 {
            // a module
            let path = a
                .rec
                .modules
                .iter()
                .find(|m| m.file == def.file)
                .map(|m| m.path.clone())
                .unwrap_or_default();
            parts.push(format!("```xero\nmodule {path}\n```"));
            if let Some(d) = module_doc(a, def.file) {
                parts.push(d);
            }
        } else {
            if let Some(l) = a.decl_line(def) {
                parts.push(format!("```xero\n{l}\n```"));
            }
            if use_span != def {
                if let Some(t) = a.rec.types.get(&use_span) {
                    parts.push(format!("type: `{t}`"));
                }
            }
            if let Some(d) = a.doc_comment(def) {
                parts.push(d);
            }
        }
    } else if let Some((lo, hi)) = word_at(text, off).filter(|&(lo, hi)| {
        crate::check::prim_type(&text[lo..hi]).is_some() && !text[..lo].ends_with('.')
    }) {
        // a primitive type's name
        span = Some(Span::new(0, lo as u32, hi as u32));
        parts.push(format!("```xero\n{}\n```", &text[lo..hi]));
    } else if let Some((s, t)) = a.type_at(off) {
        span = Some(s);
        parts.push(format!("```xero\n{t}\n```"));
    }
    let Some(span) = span else {
        return Json::Null;
    };
    if parts.is_empty() {
        return Json::Null;
    }
    let mut o = vec![(
        "contents".to_string(),
        Json::obj([
            ("kind", Json::str("markdown")),
            ("value", Json::str(parts.join("\n\n---\n\n"))),
        ]),
    )];
    if let Some(r) = a.range(span) {
        o.push(("range".to_string(), range_json(r)));
    }
    Json::Obj(o)
}

/// The `//` comment block at the top of a module's file.
fn module_doc(a: &Analysis, file: u32) -> Option<String> {
    let f = a.file(file)?;
    let lines: Vec<&str> = f
        .text
        .lines()
        .take_while(|l| l.trim_start().starts_with("//"))
        .map(|l| l.trim_start().trim_start_matches('/').trim())
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

// ----------------------------------------------------------- completion

const KEYWORDS: &[&str] = &[
    "module", "import", "pub", "let", "mut", "const", "static", "fn", "return", "if", "else",
    "match", "for", "while", "loop", "break", "continue", "struct", "enum", "trait", "impl",
    "type", "where", "move", "copy", "drop", "unsafe", "async", "await", "spawn", "try", "catch",
    "throw", "true", "false", "as", "in", "is", "self", "Self", "export", "extends", "dyn",
];

fn item_kind(k: SymKind) -> u32 {
    match k {
        SymKind::Fn => 3,
        SymKind::Method => 2,
        SymKind::Field => 5,
        SymKind::Local => 6,
        SymKind::Struct => 22,
        SymKind::Enum => 13,
        SymKind::Trait => 8,
        SymKind::Alias => 25,
        SymKind::Const => 21,
        SymKind::Static => 6,
        SymKind::Module => 9,
        SymKind::Variant => 20,
    }
}

fn item(label: &str, kind: u32, detail: Option<String>, doc: Option<String>) -> Json {
    let mut o = vec![
        ("label".to_string(), Json::str(label)),
        ("kind".to_string(), Json::num(kind)),
    ];
    if let Some(d) = detail.filter(|d| !d.is_empty()) {
        o.push(("detail".to_string(), Json::str(d)));
    }
    if let Some(d) = doc {
        o.push((
            "documentation".to_string(),
            Json::obj([("kind", Json::str("markdown")), ("value", Json::str(d))]),
        ));
    }
    Json::Obj(o)
}

/// What is being completed at `off`.
pub enum CompletionCx {
    /// `recv.prefix`: the receiver's range and the `.` offset.
    Member { recv_lo: usize, dot: usize },
    /// A bare name.
    Scope,
    /// Nothing to complete (after a number: `1.`).
    Nothing,
}

/// The completion context at `off`, and where the typed prefix starts.
pub fn completion_cx(text: &str, off: usize) -> (CompletionCx, usize) {
    let b = text.as_bytes();
    let off = off.min(b.len());
    let mut p0 = off;
    while p0 > 0 && is_ident(b[p0 - 1]) {
        p0 -= 1;
    }
    if p0 < off && b[p0].is_ascii_digit() {
        return (CompletionCx::Nothing, p0);
    }
    if p0 == 0 || b[p0 - 1] != b'.' || (p0 >= 2 && b[p0 - 2] == b'.') {
        return (CompletionCx::Scope, p0);
    }
    let dot = p0 - 1;
    // the receiver: names, `.`, and balanced (...) / [...]
    let mut i = dot;
    loop {
        while i > 0 && is_ident(b[i - 1]) {
            i -= 1;
        }
        if i > 0 && (b[i - 1] == b')' || b[i - 1] == b']') {
            let (close, open) = (b[i - 1], if b[i - 1] == b')' { b'(' } else { b'[' });
            let mut depth = 0;
            let mut j = i;
            while j > 0 {
                j -= 1;
                if b[j] == close {
                    depth += 1;
                } else if b[j] == open {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            if depth != 0 {
                break;
            }
            i = j;
            continue;
        }
        if i > 0 && b[i - 1] == b'.' && i >= 2 && b[i - 2] != b'.' {
            i -= 1;
            continue;
        }
        break;
    }
    if b.get(i).is_some_and(|c| c.is_ascii_digit()) {
        return (CompletionCx::Nothing, p0);
    }
    (CompletionCx::Member { recv_lo: i, dot }, p0)
}

/// Is file `f` the checked file's module?
fn same_module(a: &Analysis, f: u32) -> bool {
    f == 0
        || a.file(f)
            .zip(a.file(0))
            .is_some_and(|(x, root)| x.path == format!("{} (derived Clone)", root.path))
}

fn member_items(a: &Analysis, ms: &[Member], on_value: bool) -> Vec<Json> {
    ms.iter()
        .filter(|m| m.on_value == on_value || m.kind == SymKind::Field && on_value)
        // private members of types from other modules are not usable here
        .filter(|m| m.public || same_module(a, m.def.file))
        .map(|m| {
            let detail = match &m.ty {
                Some(t) => Some(t.clone()),
                None => a.decl_line(m.def),
            };
            item(&m.name, item_kind(m.kind), detail, a.doc_comment(m.def))
        })
        .collect()
}

/// Members after `recv.`, from an analysis of the text where the `.` and
/// what follows it are removed (so that the receiver is checked).
pub fn member_completion(a: &Analysis, text: &str, recv_lo: usize, dot: usize) -> Vec<Json> {
    let (lo, hi) = (recv_lo as u32, dot as u32);
    // a name: a module, a type, or a variable (also where the checker did
    // not get to it, e.g. after an earlier error in the function)
    let name_def = match word_at(text, recv_lo) {
        Some((wlo, whi)) if wlo == recv_lo && whi == dot => {
            definition_span(a, text, recv_lo).map(|(_, d)| d)
        }
        _ => None,
    };
    if let Some(def) = &name_def {
        if def.lo == 0 && def.hi == 0 {
            let Some(m) = a.rec.modules.iter().find(|m| m.file == def.file) else {
                return Vec::new();
            };
            return m
                .items
                .iter()
                .filter(|i| i.public && !i.imported)
                .map(|i| {
                    let detail = i.def.and_then(|d| a.decl_line(d));
                    let doc = i.def.and_then(|d| a.doc_comment(d));
                    item(&i.name, item_kind(i.kind), detail, doc)
                })
                .collect();
        }
        if let Some(key) = a.rec.type_keys.get(def) {
            if let Some(ms) = a.rec.members.get(key) {
                return member_items(a, ms, false);
            }
        }
        if a.rec.local_spans.contains(def) {
            if let Some(ms) = a
                .rec
                .member_keys
                .get(def)
                .and_then(|k| a.rec.members.get(k))
            {
                return member_items(a, ms, true);
            }
        }
    }
    let key = a
        .rec
        .member_keys
        .iter()
        .filter(|(s, _)| s.file == 0 && s.hi == hi && s.lo >= lo)
        .min_by_key(|(s, _)| s.lo)
        .or_else(|| {
            a.rec
                .member_keys
                .iter()
                .filter(|(s, _)| s.file == 0 && s.hi == hi)
                .min_by_key(|(s, _)| s.hi - s.lo)
        })
        .map(|(_, k)| k);
    match key.and_then(|k| a.rec.members.get(k)) {
        Some(ms) => member_items(a, ms, true),
        None => Vec::new(),
    }
}

/// Names visible at `off`: variables of the enclosing function declared
/// before it, the module's items and imports, the prelude, and keywords.
pub fn scope_completion(a: &Analysis, off: usize) -> Vec<Json> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(f) = enclosing_fn(a, off) {
        let mut ls: Vec<_> = a
            .rec
            .locals
            .iter()
            .filter(|l| l.span.file == 0 && l.span.lo >= f.lo && (l.span.hi as usize) <= off)
            .collect();
        ls.sort_by_key(|l| std::cmp::Reverse(l.span.lo));
        for l in ls {
            if seen.insert(l.name.clone()) {
                let t = a.rec.types.get(&l.span).cloned();
                out.push(item(&l.name, 6, t, None));
            }
        }
    }
    let mut add_module = |out: &mut Vec<Json>, path_or_file: Result<&str, u32>, all: bool| {
        let m = a.rec.modules.iter().find(|m| match path_or_file {
            Ok(p) => m.path == p,
            Err(f) => m.file == f,
        });
        let Some(m) = m else { return };
        for i in &m.items {
            if !all && (!i.public || i.imported) {
                continue;
            }
            // the prelude's helpers for generated code cannot be named
            if !all && crate::check::is_internal_name(&i.name) {
                continue;
            }
            if seen.insert(i.name.clone()) {
                let detail = i.def.and_then(|d| a.decl_line(d));
                let doc = i.def.and_then(|d| a.doc_comment(d));
                out.push(item(&i.name, item_kind(i.kind), detail, doc));
            }
        }
    };
    add_module(&mut out, Err(0), true);
    add_module(&mut out, Ok("std.prelude"), false);
    for (mpath, name) in crate::check::PRELUDE_TYPES {
        if let Some(m) = a.rec.modules.iter().find(|m| m.path == *mpath) {
            if let Some(i) = m.items.iter().find(|i| i.name == *name) {
                if seen.insert(i.name.clone()) {
                    let detail = i.def.and_then(|d| a.decl_line(d));
                    out.push(item(name, item_kind(i.kind), detail, None));
                }
            }
        }
    }
    for k in KEYWORDS {
        if seen.insert(k.to_string()) {
            out.push(item(k, 14, None, None));
        }
    }
    out
}

/// Names declared in `text` found by a lenient scan of its words (for a
/// file that has never parsed): items, imports, and variables before `off`.
pub fn lenient_scope(text: &str, off: usize) -> Vec<Json> {
    let b = text.as_bytes();
    let mut words: Vec<(usize, &str)> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
        } else if is_ident(c) {
            let s = i;
            while i < b.len() && is_ident(b[i]) {
                i += 1;
            }
            words.push((s, &text[s..i]));
        } else {
            if matches!(c, b'{' | b'}' | b',' | b'.') {
                words.push((i, &text[i..i + 1]));
            }
            i += 1;
        }
    }
    let ident = |w: &str| {
        w.as_bytes()
            .first()
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
    };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut add = |out: &mut Vec<Json>, name: &str, kind: u32| {
        if ident(name) && !KEYWORDS.contains(&name) && seen.insert(name.to_string()) {
            out.push(item(name, kind, None, None));
        }
    };
    for (k, &(pos, w)) in words.iter().enumerate() {
        let next = |n: usize| words.get(k + n).map(|x| x.1).unwrap_or("");
        match w {
            "fn" => add(&mut out, next(1), 3),
            "struct" => add(&mut out, next(1), 22),
            "enum" => add(&mut out, next(1), 13),
            "trait" => add(&mut out, next(1), 8),
            "const" => add(&mut out, next(1), 21),
            "static" | "type" => {
                let n = if next(1) == "mut" { next(2) } else { next(1) };
                add(&mut out, n, if w == "type" { 25 } else { 6 });
            }
            "let" if pos < off => {
                let n = if next(1) == "mut" { next(2) } else { next(1) };
                add(&mut out, n, 6);
            }
            "import" => {
                // `import a.b`, `import a.b as c`, `import a.{x, y}`
                let mut j = k + 1;
                let mut last = "";
                while let Some(&(_, x)) = words.get(j) {
                    if x == "." || ident(x) && (last.is_empty() || words[j - 1].1 == ".") {
                        if x != "." {
                            last = x;
                        }
                        j += 1;
                    } else {
                        break;
                    }
                }
                match words.get(j).map(|x| x.1) {
                    Some("as") => add(&mut out, next(j - k + 1), 9),
                    Some("{") => {
                        let mut m = j + 1;
                        while let Some(&(_, x)) = words.get(m) {
                            if ident(x) {
                                add(&mut out, x, 3);
                            } else if x != "," {
                                break;
                            }
                            m += 1;
                        }
                    }
                    _ => add(&mut out, last, 9),
                }
            }
            _ => {}
        }
    }
    out
}

/// Keep the items whose label starts with `prefix` (ignoring case).
pub fn filter_prefix(items: Vec<Json>, prefix: &str) -> Vec<Json> {
    let p = prefix.to_ascii_lowercase();
    items
        .into_iter()
        .filter(|i| {
            i.get("label")
                .as_str()
                .is_some_and(|l| l.to_ascii_lowercase().starts_with(&p))
        })
        .collect()
}

// ----------------------------------------------------------- formatting

/// A whole-document edit to the formatted text (none if already
/// formatted); `Err` if the text does not lex.
pub fn formatting(text: &str) -> Result<Json, String> {
    let out = crate::fmt::format_source(text)?;
    if out == text {
        return Ok(Json::Arr(Vec::new()));
    }
    let li = LineIndex::new(text);
    let end = li.position(text, text.len());
    Ok(Json::Arr(vec![Json::obj([
        ("range", range_json(((0, 0), end))),
        ("newText", Json::str(out)),
    ])]))
}

/// Is `p` the same file as `q`?
pub fn same_file(p: &Path, q: &Path) -> bool {
    p == q
        || match (p.canonicalize(), q.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_contexts() {
        let t = "let n = 1.\nfoo.ba";
        assert!(matches!(completion_cx(t, 10), (CompletionCx::Nothing, _)));
        match completion_cx(t, t.len()) {
            (CompletionCx::Member { recv_lo, dot }, p0) => {
                assert_eq!(&t[recv_lo..dot], "foo");
                assert_eq!(&t[p0..], "ba");
            }
            _ => panic!("expected a member context"),
        }
        let t = "a.b(c[1]).d";
        match completion_cx(t, t.len() - 1) {
            (CompletionCx::Member { recv_lo, dot }, _) => assert_eq!(&t[recv_lo..dot], "a.b(c[1])"),
            _ => panic!("expected a member context"),
        }
        assert!(matches!(completion_cx("x..y", 4), (CompletionCx::Scope, 3)));
    }

    #[test]
    fn lenient_names() {
        let t = "import std.io\nimport a.{x, y}\nimport b.c as d\nfn f( {\n    let mut q = \"fn no\"\n    let later = 1\n";
        let off = t.find("let later").unwrap();
        let names: Vec<String> = lenient_scope(t, off)
            .iter()
            .map(|i| i.get("label").as_str().unwrap().to_string())
            .collect();
        assert_eq!(names, ["io", "x", "y", "d", "f", "q"]);
    }
}
