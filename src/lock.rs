//! `xero.lock`: the exact dependency graph of a project.
//!
//! Written by xeroc next to `xero.toml` and meant to be committed, so every
//! checkout builds with the same dependency commits:
//!
//! ```toml
//! # xero.lock: the exact dependencies of this project, written by xeroc.
//! # Commit it; do not edit it by hand (`xeroc update` moves git dependencies).
//! version = 1
//!
//! [[package]]
//! name = "geometry"
//! path = "../geometry"
//!
//! [[package]]
//! name = "textutil"
//! git = "https://github.com/someone/textutil"
//! rev = "v1.2.0"
//! commit = "4f1c2d0e9b8a7f6e5d4c3b2a1f0e9d8c7b6a5f4e"
//! dependencies = ["strutil"]
//! ```
//!
//! One `[[package]]` per dependency, transitively, sorted by name. `path` is
//! as written in the manifest of the package that depends on it; `rev` is
//! the requested tag, branch or commit (absent for the default branch);
//! `commit` is the exact commit it resolved to; `dependencies` lists the
//! package's own dependencies (absent when it has none).

pub const LOCKFILE: &str = "xero.lock";
pub const LOCK_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lock {
    /// Sorted by name; names are unique.
    pub packages: Vec<LockedPackage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPackage {
    pub name: String,
    pub source: LockedSource,
    /// Sorted, without duplicates.
    pub dependencies: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockedSource {
    Path(String),
    Git {
        url: String,
        rev: Option<String>,
        commit: String,
    },
}

/// One difference between two locks, for `xeroc update` and error messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Added(LockedPackage),
    Removed(LockedPackage),
    Changed(LockedPackage, LockedPackage),
}

impl Lock {
    pub fn get(&self, name: &str) -> Option<&LockedPackage> {
        self.packages.iter().find(|p| p.name == name)
    }

    /// The lock file's text: deterministic for a given lock.
    pub fn render(&self) -> String {
        let mut s = String::from(
            "# xero.lock: the exact dependencies of this project, written by xeroc.\n\
             # Commit it; do not edit it by hand (`xeroc update` moves git dependencies).\n",
        );
        s.push_str(&format!("version = {LOCK_VERSION}\n"));
        for p in &self.packages {
            s.push_str(&format!("\n[[package]]\nname = \"{}\"\n", p.name));
            match &p.source {
                LockedSource::Path(path) => s.push_str(&format!("path = \"{path}\"\n")),
                LockedSource::Git { url, rev, commit } => {
                    s.push_str(&format!("git = \"{url}\"\n"));
                    if let Some(r) = rev {
                        s.push_str(&format!("rev = \"{r}\"\n"));
                    }
                    s.push_str(&format!("commit = \"{commit}\"\n"));
                }
            }
            if !p.dependencies.is_empty() {
                let list: Vec<String> = p.dependencies.iter().map(|d| format!("\"{d}\"")).collect();
                s.push_str(&format!("dependencies = [{}]\n", list.join(", ")));
            }
        }
        s
    }

    /// What changed from `self` to `new`, by package name.
    pub fn diff(&self, new: &Lock) -> Vec<Change> {
        let mut out = Vec::new();
        for p in &self.packages {
            match new.get(&p.name) {
                None => out.push(Change::Removed(p.clone())),
                Some(q) if q != p => out.push(Change::Changed(p.clone(), q.clone())),
                Some(_) => {}
            }
        }
        for q in &new.packages {
            if self.get(&q.name).is_none() {
                out.push(Change::Added(q.clone()));
            }
        }
        out.sort_by(|a, b| a.name().cmp(b.name()));
        out
    }
}

impl Change {
    pub fn name(&self) -> &str {
        match self {
            Change::Added(p) | Change::Removed(p) | Change::Changed(p, _) => &p.name,
        }
    }
}

impl std::fmt::Display for Change {
    /// `textutil: 4f1c2d0 -> 9a8b7c6`, `strutil: added (... at 1234567)`, ...
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Change::Added(p) => write!(f, "{}: added ({})", p.name, describe(&p.source)),
            Change::Removed(p) => write!(f, "{}: removed", p.name),
            Change::Changed(a, b) => match (&a.source, &b.source) {
                (
                    LockedSource::Git {
                        url: u1,
                        rev: r1,
                        commit: c1,
                    },
                    LockedSource::Git {
                        url: u2,
                        rev: r2,
                        commit: c2,
                    },
                ) if u1 == u2 => {
                    let at = |r: &Option<String>, c: &str| match r {
                        Some(r) if r1 != r2 => format!("{r} at {}", short(c)),
                        None if r1 != r2 => format!("(default branch) at {}", short(c)),
                        _ => short(c).to_string(),
                    };
                    if r1 == r2 && c1 == c2 {
                        write!(f, "{}: its dependencies changed", a.name)
                    } else {
                        write!(f, "{}: {} -> {}", a.name, at(r1, c1), at(r2, c2))
                    }
                }
                (s1, s2) if s1 != s2 => {
                    write!(f, "{}: {} -> {}", a.name, describe(s1), describe(s2))
                }
                _ => write!(f, "{}: its dependencies changed", a.name),
            },
        }
    }
}

/// The first 7 hex digits of a commit hash.
pub fn short(commit: &str) -> &str {
    &commit[..commit.len().min(7)]
}

fn describe(s: &LockedSource) -> String {
    match s {
        LockedSource::Path(p) => format!("path {p}"),
        LockedSource::Git { url, rev, commit } => format!(
            "{url}{} at {}",
            rev.as_ref().map(|r| format!(" {r}")).unwrap_or_default(),
            short(commit)
        ),
    }
}

/// A full commit hash: 40 (SHA-1) or 64 (SHA-256) lowercase hex digits.
pub fn is_commit_hash(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64)
        && s.chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// Reads a lock file: `version = N`, then `[[package]]` tables of
/// `key = "string"` and `dependencies = ["a", "b"]`; `#` comments.
pub fn parse_lock(text: &str) -> Result<Lock, String> {
    #[derive(Default)]
    struct Raw {
        line: usize,
        name: Option<String>,
        path: Option<String>,
        git: Option<String>,
        rev: Option<String>,
        commit: Option<String>,
        dependencies: Vec<String>,
    }
    let mut version = None;
    let mut raws: Vec<Raw> = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        let at = |m: String| format!("line {}: {m}", n + 1);
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if line != "[[package]]" {
                return Err(at(format!("expected `[[package]]`, found `{line}`")));
            }
            raws.push(Raw {
                line: n + 1,
                ..Default::default()
            });
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| at("expected `key = value`".into()))?;
        let (key, value) = (key.trim(), value.trim());
        let Some(p) = raws.last_mut() else {
            if key != "version" {
                return Err(at(format!("unknown key `{key}` before any `[[package]]`")));
            }
            let v: u32 = value
                .parse()
                .map_err(|_| at(format!("expected a version number, found `{value}`")))?;
            if v != LOCK_VERSION {
                return Err(at(format!(
                    "lock file version {v} is not supported (this xeroc reads version {LOCK_VERSION})"
                )));
            }
            version = Some(v);
            continue;
        };
        let slot = match key {
            "name" => &mut p.name,
            "path" => &mut p.path,
            "git" => &mut p.git,
            "rev" => &mut p.rev,
            "commit" => &mut p.commit,
            "dependencies" => {
                let inner = value
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
                    .ok_or_else(|| at(format!("expected `[\"a\", \"b\"]`, found `{value}`")))?;
                for item in inner.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    p.dependencies.push(quoted(item).map_err(at)?);
                }
                continue;
            }
            k => return Err(at(format!("unknown key `{k}` in `[[package]]`"))),
        };
        *slot = Some(quoted(value).map_err(at)?);
    }
    if version.is_none() {
        return Err("missing `version = 1`".into());
    }
    let mut packages = Vec::new();
    for r in raws {
        let at = |m: &str| format!("the `[[package]]` at line {}: {m}", r.line);
        let name = r.name.ok_or_else(|| at("needs a `name`"))?;
        if !crate::project::valid_name(&name) {
            return Err(at(&format!("`{name}` is not a valid package name")));
        }
        let source = match (r.path, r.git) {
            (Some(p), None) => LockedSource::Path(p),
            (None, Some(url)) => {
                let commit = r
                    .commit
                    .ok_or_else(|| at("a git package needs a `commit`"))?;
                if !is_commit_hash(&commit) {
                    return Err(at(&format!("`{commit}` is not a full commit hash")));
                }
                crate::project::check_git_source(&name, &url, r.rev.as_deref())
                    .map_err(|e| at(&e))?;
                LockedSource::Git {
                    url,
                    rev: r.rev,
                    commit,
                }
            }
            _ => return Err(at("needs `path = \"...\"` or `git = \"...\"`")),
        };
        let mut dependencies = r.dependencies;
        dependencies.sort();
        dependencies.dedup();
        packages.push(LockedPackage {
            name,
            source,
            dependencies,
        });
    }
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(w) = packages.windows(2).find(|w| w[0].name == w[1].name) {
        return Err(format!("package `{}` is listed twice", w[0].name));
    }
    Ok(Lock { packages })
}

fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_str = !in_str,
            '#' if !in_str => return &line[..i],
            _ => {}
        }
    }
    line
}

fn quoted(v: &str) -> Result<String, String> {
    v.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(String::from)
        .ok_or_else(|| format!("expected a quoted string, found `{v}`"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let lock = Lock {
            packages: vec![
                LockedPackage {
                    name: "a".into(),
                    source: LockedSource::Path("../a".into()),
                    dependencies: vec![],
                },
                LockedPackage {
                    name: "b".into(),
                    source: LockedSource::Git {
                        url: "file:///tmp/b".into(),
                        rev: Some("v1".into()),
                        commit: "0123456789abcdef0123456789abcdef01234567".into(),
                    },
                    dependencies: vec!["a".into(), "c".into()],
                },
                LockedPackage {
                    name: "c".into(),
                    source: LockedSource::Git {
                        url: "https://example.com/c".into(),
                        rev: None,
                        commit: "89abcdef0123456789abcdef0123456789abcdef".into(),
                    },
                    dependencies: vec![],
                },
            ],
        };
        let text = lock.render();
        assert_eq!(parse_lock(&text).unwrap(), lock);
        assert_eq!(parse_lock(&text).unwrap().render(), text);
    }

    #[test]
    fn rejects_bad_locks() {
        assert!(parse_lock("[[package]]\nname = \"a\"\npath = \"x\"\n").is_err());
        // the lock is read like the manifest: no odd names or option-like URLs
        let c = "0123456789012345678901234567890123456789";
        assert!(parse_lock(&format!(
            "version = 1\n[[package]]\nname = \"../a\"\ngit = \"u\"\ncommit = \"{c}\"\n"
        ))
        .is_err());
        assert!(parse_lock(&format!(
            "version = 1\n[[package]]\nname = \"a\"\ngit = \"--upload-pack=x\"\ncommit = \"{c}\"\n"
        ))
        .is_err());
        assert!(parse_lock("version = 2\n").is_err());
        assert!(parse_lock("version = 1\n[[package]]\nname = \"a\"\ngit = \"u\"\n").is_err());
        assert!(parse_lock(
            "version = 1\n[[package]]\nname = \"a\"\ngit = \"u\"\ncommit = \"abc\"\n"
        )
        .is_err());
        assert_eq!(parse_lock("version = 1\n").unwrap(), Lock::default());
    }
}
