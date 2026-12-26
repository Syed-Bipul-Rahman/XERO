//! Running the front end (parser, checker, borrow checker; no code
//! generation) on a file and its imports, with the editor's unsaved text,
//! and keeping what the checker recorded about names and types.

use std::path::{Path, PathBuf};

use crate::check::record::Recorder;
use crate::check::{Checker, Target};
use crate::diag::{Diagnostic, SourceMap, Span};
use crate::driver::{load_with, Emit, Frontend, FrontendError, Libc, Options};

use super::text::LineIndex;

pub struct File {
    /// A path, or a name in `<...>` for the standard library.
    pub path: String,
    pub text: String,
    pub lines: LineIndex,
}

/// The result of checking one root file.
pub struct Analysis {
    /// By file id; the root is file 0.
    pub files: Vec<File>,
    pub diags: Vec<Diagnostic>,
    /// Whether every file parsed (so the checker ran).
    pub checked: bool,
    pub rec: Recorder,
    /// Problems of the project (in `xero.toml`).
    pub project_problems: Vec<FileProblem>,
}

/// A problem with a project's manifest or dependencies, shown in a file
/// that is not checked itself (`xero.toml`): its path, the 0-based line, the
/// line's length in UTF-16 units, and the message.
#[derive(Clone, Debug)]
pub struct FileProblem {
    pub path: PathBuf,
    pub line: u32,
    pub end: u32,
    pub message: String,
}

/// What a project contributes to checking one of its files.
#[derive(Clone, Default)]
struct ProjectInfo {
    module_dirs: Vec<PathBuf>,
    packages: Vec<(String, PathBuf)>,
    problems: Vec<FileProblem>,
}

type Stamp = (Option<std::time::SystemTime>, Option<std::time::SystemTime>);

/// Resolved projects by manifest, valid while `xero.toml` and `xero.lock`
/// keep their modification times.
static PROJECTS: std::sync::Mutex<Vec<(PathBuf, Stamp, ProjectInfo)>> =
    std::sync::Mutex::new(Vec::new());

fn mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// The project around `dir`, resolved read-only: no git is run and
/// `xero.lock` is not written (dependencies come from `build/deps`; those
/// not fetched yet are reported).
fn project_info(dir: &Path) -> ProjectInfo {
    let Some(pdir) = dir
        .ancestors()
        .find(|d| d.join(crate::project::MANIFEST).is_file())
    else {
        return ProjectInfo::default();
    };
    let manifest = pdir.join(crate::project::MANIFEST);
    let stamp = (mtime(&manifest), mtime(&pdir.join(crate::lock::LOCKFILE)));
    let mut cache = PROJECTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, st, info)) = cache.iter().find(|(m, _, _)| *m == manifest) {
        if *st == stamp {
            return info.clone();
        }
    }
    let text = std::fs::read_to_string(&manifest).unwrap_or_default();
    // the line that mentions `name` in the manifest (else the first)
    let problem = |name: Option<&str>, message: String| {
        let lines: Vec<&str> = text.lines().collect();
        let line = name
            .and_then(|n| {
                lines.iter().position(|l| {
                    let t = l.trim_start();
                    t.starts_with(n) && t[n.len()..].trim_start().starts_with('=')
                })
            })
            .unwrap_or(0);
        let end = lines
            .get(line)
            .map(|l| l.encode_utf16().count() as u32)
            .unwrap_or(0);
        FileProblem {
            path: manifest.clone(),
            line: line as u32,
            end,
            message,
        }
    };
    let mut info = ProjectInfo::default();
    match crate::project::Project::find(pdir) {
        Err(e) => info.problems.push(problem(None, e)),
        Ok(p) => {
            let opts = crate::project::ResolveOptions {
                offline: true,
                ..Default::default()
            };
            match p.resolve(&opts) {
                Ok(r) => {
                    info.packages = r.packages;
                    for e in r.problems {
                        let name = e.split('`').nth(1).map(str::to_string);
                        info.problems.push(problem(name.as_deref(), e));
                    }
                }
                Err(e) => info.problems.push(problem(None, e)),
            }
            info.module_dirs.push(p.src());
            if let Ok((_, true)) = p.root() {
                info.packages.push((p.manifest.name.clone(), p.src()));
            }
        }
    }
    cache.retain(|(m, _, _)| *m != manifest);
    cache.push((manifest, stamp, info.clone()));
    info
}

/// The options `xeroc check` would use for `root`: inside a project (a
/// directory with `xero.toml`), its `src/` and its dependencies resolve.
fn options_for(root: &Path) -> (Options, Vec<FileProblem>) {
    let info = project_info(root.parent().unwrap_or(Path::new(".")));
    let opts = Options {
        input: root.to_path_buf(),
        output: None,
        emit: Emit::Xir,
        opt_level: 0,
        target: crate::target::host(),
        lib: true,
        intel_syntax: true,
        libc: Libc::Auto,
        overflow_checks: None,
        module_dirs: info.module_dirs,
        packages: info.packages,
        root_suffix: None,
        debug: false,
        display_base: None,
    };
    (opts, info.problems)
}

/// Check `root`, reading files through `read`.
pub fn analyze(root: &Path, read: &dyn Fn(&Path) -> std::io::Result<String>) -> Analysis {
    let (opts, project_problems) = options_for(root);
    let mut fe = Frontend {
        sm: SourceMap::default(),
    };
    let rec = Recorder::shared();
    let mut checked = false;
    let diags = match load_with(&mut fe, root, &opts, read) {
        Err(FrontendError::Diags(ds)) => ds,
        Err(FrontendError::Io(e)) => vec![Diagnostic::new(Span::default(), e)],
        Ok((modules, root_idx, _libc)) => {
            checked = true;
            let mut ck = Checker::new(Target {
                ptr_bits: opts.target.ptr_bits,
            });
            ck.overflow_checks = opts.overflow_checks_on();
            ck.panic_on_checks = opts.target.hosted;
            ck.sources = fe.sm.files.iter().map(|f| f.text.clone()).collect();
            ck.recorder = Some(rec.clone());
            match ck.run(modules, root_idx, true) {
                Ok(_) => Vec::new(),
                Err(ds) => ds,
            }
        }
    };
    let rec = std::mem::take(&mut *rec.borrow_mut());
    let files = fe
        .sm
        .files
        .into_iter()
        .map(|f| File {
            lines: LineIndex::new(&f.text),
            path: f.path,
            text: f.text,
        })
        .collect();
    Analysis {
        files,
        diags,
        checked,
        rec,
        project_problems,
    }
}

impl Analysis {
    pub fn file(&self, id: u32) -> Option<&File> {
        self.files.get(id as usize)
    }

    /// The real file behind file `id`, if it has one.
    pub fn real_path(&self, id: u32) -> Option<PathBuf> {
        let f = self.file(id)?;
        if f.path.starts_with('<') || f.path.ends_with("(derived Clone)") {
            return None;
        }
        Some(PathBuf::from(&f.path))
    }

    /// The LSP range of `span`.
    pub fn range(&self, span: Span) -> Option<((u32, u32), (u32, u32))> {
        let f = self.file(span.file)?;
        Some((
            f.lines.position(&f.text, span.lo as usize),
            f.lines.position(&f.text, span.hi.max(span.lo) as usize),
        ))
    }

    /// The source text of the line containing `span`'s start, without
    /// indentation, a trailing `{` or `,`.
    pub fn decl_line(&self, span: Span) -> Option<String> {
        let f = self.file(span.file)?;
        let lo = (span.lo as usize).min(f.text.len());
        let start = f.text[..lo].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let end = f.text[lo..]
            .find('\n')
            .map(|i| lo + i)
            .unwrap_or(f.text.len());
        let mut l = f.text[start..end].trim();
        // a trailing comment
        if let Some(i) = l.find("//") {
            if !l[..i].contains('"') {
                l = l[..i].trim_end();
            }
        }
        let l = l.trim_end_matches('{').trim_end_matches(',').trim_end();
        Some(l.to_string())
    }

    /// The `///` comment lines directly above the line of `span`.
    pub fn doc_comment(&self, span: Span) -> Option<String> {
        let f = self.file(span.file)?;
        let lo = (span.lo as usize).min(f.text.len());
        let start = f.text[..lo].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let mut lines = Vec::new();
        for l in f.text[..start].lines().rev() {
            let t = l.trim();
            match t.strip_prefix("///") {
                Some(d) => lines.push(d.strip_prefix(' ').unwrap_or(d).to_string()),
                None => break,
            }
        }
        if lines.is_empty() {
            return None;
        }
        lines.reverse();
        Some(lines.join("\n"))
    }

    /// The smallest recorded name at byte `off` of file 0, with its target.
    /// Names the compiler made up (desugared code) carry the span of what
    /// they stand for: they count only where that span is the name itself,
    /// or starts with it (`println(...)`).
    pub fn ref_at(&self, off: usize) -> Option<(Span, Span)> {
        let text = &self.files.first()?.text;
        let is_ident =
            |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        let off = off as u32;
        self.rec
            .refs
            .iter()
            .filter(|(s, _)| s.file == 0 && s.lo <= off && off <= s.hi && s.lo < s.hi)
            .filter_map(|(s, d)| {
                let t = text.get(s.lo as usize..s.hi as usize)?;
                if is_ident(t) {
                    return Some((*s, *d));
                }
                // the name of the declaration, at the start of the span
                let f = self.file(d.file)?;
                let name = f.text.get(d.lo as usize..d.hi as usize)?;
                let after = t.as_bytes().get(name.len()).copied().unwrap_or(b' ');
                let s2 = Span::new(0, s.lo, s.lo + name.len() as u32);
                (is_ident(name)
                    && t.starts_with(name)
                    && !(after.is_ascii_alphanumeric() || after == b'_')
                    && off <= s2.hi)
                    .then_some((s2, *d))
            })
            .min_by_key(|(s, _)| (s.hi - s.lo, s.lo))
    }

    /// The smallest typed expression or variable at byte `off` of file 0.
    pub fn type_at(&self, off: usize) -> Option<(Span, &str)> {
        let off = off as u32;
        self.rec
            .types
            .iter()
            .filter(|(s, _)| s.file == 0 && s.lo <= off && off <= s.hi && s.lo < s.hi)
            .min_by_key(|(s, _)| (s.hi - s.lo, s.lo))
            .map(|(s, t)| (*s, t.as_str()))
    }
}
