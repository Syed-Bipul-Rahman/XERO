//! Projects: a directory with a `xero.toml` manifest.
//!
//! ```toml
//! [package]
//! name = "hello"
//! version = "0.1.0"
//!
//! [dependencies]
//! geometry = { path = "../geometry" }
//! textutil = { git = "https://github.com/someone/textutil", rev = "v1.2.0" }
//! ```
//!
//! A package's modules live in `src/`: a program's root is `src/main.xr`,
//! a library's is `src/lib.xr`. A dependency `geometry` is imported as
//! `import geometry` (its `src/lib.xr`) or `import geometry.shapes` (its
//! `src/shapes.xr`). Tests are the `fn test_...()` functions in
//! `tests/*.xr`; each runs in its own process.
//!
//! `xero.lock` (see [`crate::lock`]) pins every git dependency to a commit;
//! [`Project::resolve`] reads and writes it.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::lock::{
    is_commit_hash, parse_lock, short, Change, Lock, LockedPackage, LockedSource, LOCKFILE,
};

pub const MANIFEST: &str = "xero.toml";

#[derive(Debug, Clone)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub deps: Vec<Dependency>,
}

#[derive(Debug, Clone)]
pub struct Dependency {
    pub name: String,
    pub source: Source,
}

#[derive(Debug, Clone)]
pub enum Source {
    Path(PathBuf),
    Git { url: String, rev: Option<String> },
}

/// A loaded project: its directory and manifest.
#[derive(Debug, Clone)]
pub struct Project {
    pub dir: PathBuf,
    pub manifest: Manifest,
}

impl Project {
    /// The project containing `start` (it or a parent has `xero.toml`).
    pub fn find(start: &Path) -> Result<Project, String> {
        let mut dir = start.to_path_buf();
        loop {
            let m = dir.join(MANIFEST);
            if m.is_file() {
                let text = std::fs::read_to_string(&m)
                    .map_err(|e| format!("cannot read `{}`: {e}", m.display()))?;
                let manifest =
                    parse_manifest(&text).map_err(|e| format!("{}: {e}", m.display()))?;
                return Ok(Project { dir, manifest });
            }
            if !dir.pop() {
                return Err(format!(
                    "no `{MANIFEST}` found in `{}` or any parent directory (create a project with `xeroc new <name>`, or name a file: `xeroc build main.xr`)",
                    start.display()
                ));
            }
        }
    }

    pub fn src(&self) -> PathBuf {
        self.dir.join("src")
    }

    /// `src/main.xr` for a program, else `src/lib.xr` (and whether it is a library).
    pub fn root(&self) -> Result<(PathBuf, bool), String> {
        let main = self.src().join("main.xr");
        if main.is_file() {
            return Ok((main, false));
        }
        let lib = self.src().join("lib.xr");
        if lib.is_file() {
            return Ok((lib, true));
        }
        Err(format!(
            "`{}` has neither `src/main.xr` nor `src/lib.xr`",
            self.dir.display()
        ))
    }

    pub fn build_dir(&self) -> PathBuf {
        self.dir.join("build")
    }

    /// Every dependency, transitively, as (name, its `src` directory),
    /// using and updating `xero.lock` (see [`Project::resolve`]).
    pub fn packages(&self) -> Result<Vec<(String, PathBuf)>, String> {
        Ok(self.resolve(&ResolveOptions::default())?.packages)
    }

    pub fn lock_path(&self) -> PathBuf {
        self.dir.join(LOCKFILE)
    }

    /// Resolves the dependency graph against `xero.lock`.
    ///
    /// A git dependency whose `git` and `rev` are as locked is fetched at the
    /// locked commit; one that is new or changed in `xero.toml` (or that
    /// `opts.update` names) is resolved to the newest commit of its rev.
    /// Each commit is checked out into `build/deps/<name>-<commit>`. The lock
    /// is rewritten when the graph differs from it (with `opts.locked`, that
    /// is an error instead). No lock is created for a project without
    /// dependencies.
    pub fn resolve(&self, opts: &ResolveOptions) -> Result<Resolved, String> {
        let lock_path = self.lock_path();
        let old = if lock_path.is_file() {
            let text = std::fs::read_to_string(&lock_path)
                .map_err(|e| format!("cannot read `{}`: {e}", lock_path.display()))?;
            Some(parse_lock(&text).map_err(|e| format!("{}: {e}", lock_path.display()))?)
        } else {
            None
        };
        if opts.locked && opts.update.is_some() {
            return Err("`--locked` cannot be combined with `xeroc update`".into());
        }
        let mut out: Vec<(String, PathBuf)> = Vec::new();
        let mut entries: Vec<LockedPackage> = Vec::new();
        let mut problems: Vec<String> = Vec::new();
        // each dependency with the checkout of the git package that names
        // it, if any: a fetched package's path dependencies must stay inside
        // its own checkout, so it cannot pull in code from this machine
        let mut work: Vec<(Project, Dependency, Option<PathBuf>)> = self
            .manifest
            .deps
            .iter()
            .map(|d| (self.clone(), d.clone(), None))
            .collect();
        while let Some((owner, dep, within)) = work.pop() {
            let mut sub_within = within.clone();
            let dir = match &dep.source {
                Source::Path(p) => {
                    let dir = owner.dir.join(p);
                    if let Some(root) = &within {
                        let inside = match (dir.canonicalize(), root.canonicalize()) {
                            (Ok(d), Ok(r)) => d.starts_with(r),
                            _ => false,
                        };
                        if !inside {
                            return Err(format!(
                                "dependency `{}` of `{}` is the path `{}`, outside the package; a git dependency's path dependencies must be inside its own repository",
                                dep.name,
                                owner.manifest.name,
                                p.display()
                            ));
                        }
                    }
                    dir
                }
                Source::Git { url, rev } => {
                    if let Some(seen) = entries.iter().find(|e| e.name == dep.name) {
                        match &seen.source {
                            LockedSource::Git { url: u, rev: r, .. } if u == url && r == rev => {
                                continue
                            }
                            _ => {
                                return Err(format!(
                                    "two different packages are both named `{}`",
                                    dep.name
                                ))
                            }
                        }
                    }
                    let fresh = match &opts.update {
                        Some(Update::All) => true,
                        Some(Update::Only(n)) => *n == dep.name,
                        None => false,
                    };
                    let locked = old
                        .as_ref()
                        .and_then(|l| l.get(&dep.name))
                        .and_then(|p| match &p.source {
                            LockedSource::Git {
                                url: u,
                                rev: r,
                                commit,
                            } if !fresh && u == url && r == rev => Some(commit.clone()),
                            _ => None,
                        });
                    let (dir, commit): (PathBuf, String) = match locked {
                        _ if opts.offline => match self.cached_checkout(
                            &dep.name,
                            locked.as_deref(),
                            rev.as_deref(),
                        ) {
                            Ok(r) => r,
                            Err(e) => {
                                problems.push(e);
                                continue;
                            }
                        },
                        Some(c) => (self.fetch_commit(&dep.name, url, &c)?, c),
                        None if opts.locked => {
                            return Err(format!(
                                "dependency `{}` ({url}{}) {} `{LOCKFILE}`, and `--locked` does not allow changing it; build without `--locked` to update `{LOCKFILE}`, and commit it",
                                dep.name,
                                rev.as_ref().map(|r| format!(" {r}")).unwrap_or_default(),
                                if old.is_none() {
                                    "cannot be locked: there is no"
                                } else if old.as_ref().and_then(|l| l.get(&dep.name)).is_some() {
                                    "has a different source than in"
                                } else {
                                    "is not in"
                                }
                            ))
                        }
                        None => match rev {
                            Some(r) if is_commit_hash(r) => {
                                (self.fetch_commit(&dep.name, url, r)?, r.clone())
                            }
                            _ => self.fetch_rev(&dep.name, url, rev.as_deref())?,
                        },
                    };
                    entries.push(LockedPackage {
                        name: dep.name.clone(),
                        source: LockedSource::Git {
                            url: url.clone(),
                            rev: rev.clone(),
                            commit,
                        },
                        dependencies: Vec::new(),
                    });
                    dir
                }
            };
            let dir = match dir.canonicalize() {
                Ok(d) => d,
                Err(_) => {
                    let e = format!(
                        "dependency `{}` of `{}`: `{}` does not exist",
                        dep.name,
                        owner.manifest.name,
                        dir.display()
                    );
                    if opts.offline {
                        problems.push(e);
                        continue;
                    }
                    return Err(e);
                }
            };
            if let Some((_, seen)) = out.iter().find(|(n, _)| *n == dep.name) {
                if *seen != dir.join("src") {
                    return Err(format!(
                        "two different packages are both named `{}`",
                        dep.name
                    ));
                }
                continue;
            }
            let sub = Project::find(&dir).map_err(|e| format!("dependency `{}`: {e}", dep.name))?;
            if sub.dir != dir {
                return Err(format!(
                    "dependency `{}`: `{}` has no `{MANIFEST}`",
                    dep.name,
                    dir.display()
                ));
            }
            if sub.manifest.name != dep.name {
                return Err(format!(
                    "dependency `{}` is the package `{}`; name it `{}` in `[dependencies]`",
                    dep.name, sub.manifest.name, sub.manifest.name
                ));
            }
            let mut sub_deps: Vec<String> =
                sub.manifest.deps.iter().map(|d| d.name.clone()).collect();
            sub_deps.sort();
            sub_deps.dedup();
            match entries.iter_mut().find(|e| e.name == dep.name) {
                Some(e) => e.dependencies = sub_deps,
                None => {
                    let Source::Path(p) = &dep.source else {
                        unreachable!("git packages are entered above")
                    };
                    entries.push(LockedPackage {
                        name: dep.name.clone(),
                        source: LockedSource::Path(p.to_string_lossy().replace('\\', "/")),
                        dependencies: sub_deps,
                    });
                }
            }
            out.push((dep.name.clone(), dir.join("src")));
            if matches!(dep.source, Source::Git { .. }) {
                sub_within = Some(dir.clone());
            }
            for d in &sub.manifest.deps {
                work.push((sub.clone(), d.clone(), sub_within.clone()));
            }
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let new = Lock { packages: entries };
        if let Some(Update::Only(n)) = &opts.update {
            match new.get(n).map(|p| &p.source) {
                Some(LockedSource::Git { .. }) => {}
                Some(LockedSource::Path(_)) => {
                    return Err(format!(
                        "`{n}` is a path dependency: it is always used as it is on disk, there is nothing to update"
                    ))
                }
                None => return Err(format!("this project has no dependency named `{n}`")),
            }
        }
        let changes = old.clone().unwrap_or_default().diff(&new);
        let write = !opts.offline
            && match &old {
                Some(o) => *o != new,
                None => !new.packages.is_empty(),
            };
        if write {
            if opts.locked {
                let list: Vec<String> = changes.iter().map(|c| format!("    {c}")).collect();
                return Err(format!(
                    "`{LOCKFILE}` {} and `--locked` does not allow changing it{}{}\nbuild without `--locked` to update `{LOCKFILE}`, and commit it",
                    if old.is_some() { "does not match `xero.toml`," } else { "is missing," },
                    if list.is_empty() { "" } else { ":\n" },
                    list.join("\n")
                ));
            }
            std::fs::write(&lock_path, new.render())
                .map_err(|e| format!("cannot write `{}`: {e}", lock_path.display()))?;
        }
        Ok(Resolved {
            packages: out,
            lock: new,
            changes,
            wrote_lock: write,
            problems,
        })
    }

    /// Offline: the checkout of git dependency `name` already in
    /// `build/deps`: at `locked` (or a full commit hash `rev`), else the
    /// newest one. Reads files only.
    fn cached_checkout(
        &self,
        name: &str,
        locked: Option<&str>,
        rev: Option<&str>,
    ) -> Result<(PathBuf, String), String> {
        let not_fetched =
            || format!("dependency `{name}` is not fetched yet; run `xeroc build` to fetch it");
        let deps = self.build_dir().join("deps");
        let want = locked.or(rev.filter(|r| is_commit_hash(r)));
        if let Some(c) = want {
            let dir = deps.join(format!("{name}-{c}"));
            return if dir.join(MANIFEST).is_file() {
                Ok((dir, c.to_string()))
            } else {
                Err(not_fetched())
            };
        }
        let prefix = format!("{name}-");
        let mut best: Option<(std::time::SystemTime, PathBuf, String)> = None;
        for e in std::fs::read_dir(&deps).into_iter().flatten().flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            let Some(c) = fname.strip_prefix(&prefix) else {
                continue;
            };
            if !is_commit_hash(c) || !e.path().join(MANIFEST).is_file() {
                continue;
            }
            let t = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            if best.as_ref().map_or(true, |b| t > b.0) {
                best = Some((t, e.path(), c.to_string()));
            }
        }
        best.map(|(_, d, c)| (d, c)).ok_or_else(not_fetched)
    }

    fn deps_dir(&self) -> Result<PathBuf, String> {
        let d = self.build_dir().join("deps");
        std::fs::create_dir_all(&d).map_err(|e| format!("cannot create `{}`: {e}", d.display()))?;
        Ok(d)
    }

    /// `build/deps/<name>-<commit>`, holding exactly `commit` of `url`:
    /// fetched shallowly by hash, or (if the server refuses that) cloned in
    /// full and checked out.
    fn fetch_commit(&self, name: &str, url: &str, commit: &str) -> Result<PathBuf, String> {
        let dir = self.deps_dir()?.join(format!("{name}-{commit}"));
        if dir.join(MANIFEST).is_file() {
            check_head(name, &dir, commit, true)?;
            return Ok(dir);
        }
        let tmp = self
            .deps_dir()?
            .join(format!(".{name}-{commit}.tmp{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        eprintln!("   fetching {name} {} from {url}", short(commit));
        if let Err(e) = git(None, &["--version"], None) {
            return Err(format!("cannot fetch `{name}`: {e}"));
        }
        let fetched = git(None, &["init", "--quiet"], Some(&tmp)).is_ok()
            && git(
                Some(&tmp),
                &["fetch", "--quiet", "--depth", "1", "--", url, commit],
                None,
            )
            .is_ok()
            && git(
                Some(&tmp),
                &["checkout", "--quiet", "--detach", "FETCH_HEAD"],
                None,
            )
            .is_ok();
        if !fetched {
            eprintln!(
                "   (fetching commit {} by hash failed; cloning the whole repository of {name})",
                short(commit)
            );
            let _ = std::fs::remove_dir_all(&tmp);
            if let Err(e) = git(
                None,
                &["clone", "--quiet", "--no-checkout", "--", url],
                Some(&tmp),
            ) {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(format!("fetching `{name}` from `{url}` failed: {e}"));
            }
            if git(
                Some(&tmp),
                &["checkout", "--quiet", "--detach", commit],
                None,
            )
            .is_err()
            {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(format!(
                    "commit {commit} of `{name}`, locked in `{LOCKFILE}`, is not in `{url}` (was the history rewritten?); run `xeroc update {name}` to lock its newest commit"
                ));
            }
        }
        if let Err(e) = check_head(name, &tmp, commit, false) {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
        place(&tmp, &dir)?;
        Ok(dir)
    }

    /// Clones the newest commit of `rev` (a tag or branch; the default
    /// branch if none) into `build/deps/<name>-<commit>`.
    fn fetch_rev(
        &self,
        name: &str,
        url: &str,
        rev: Option<&str>,
    ) -> Result<(PathBuf, String), String> {
        let deps = self.deps_dir()?;
        let tmp = deps.join(format!(".{name}.tmp{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        eprintln!(
            "   fetching {name} from {url}{}",
            rev.map(|r| format!(" ({r})")).unwrap_or_default()
        );
        if let Err(e) = git(None, &["--version"], None) {
            return Err(format!("cannot fetch `{name}`: {e}"));
        }
        let mut args = vec!["clone", "--quiet", "--depth", "1"];
        if let Some(r) = rev {
            args.extend(["--branch", r]);
        }
        args.extend(["--", url]);
        if let Err(e) = git(None, &args, Some(&tmp)) {
            let _ = std::fs::remove_dir_all(&tmp);
            // a short commit hash cannot be fetched by name
            let hint = match rev {
                Some(r)
                    if r.len() < 40 && r.len() >= 4 && r.chars().all(|c| c.is_ascii_hexdigit()) =>
                {
                    " (to pin a commit, `rev` must be its full 40-character hash)"
                }
                _ => "",
            };
            return Err(format!("fetching `{name}` from `{url}` failed: {e}{hint}"));
        }
        let commit = match head(&tmp) {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(format!("`{name}`: {e}"));
            }
        };
        let dir = deps.join(format!("{name}-{commit}"));
        if dir.join(MANIFEST).is_file() && check_head(name, &dir, &commit, true).is_ok() {
            let _ = std::fs::remove_dir_all(&tmp);
        } else {
            place(&tmp, &dir)?;
        }
        Ok((dir, commit))
    }
}

/// How [`Project::resolve`] treats `xero.lock`.
#[derive(Debug, Clone, Default)]
pub struct ResolveOptions {
    /// `--locked`: fail instead of changing `xero.lock`.
    pub locked: bool,
    /// `xeroc update`: re-resolve these git dependencies to the newest
    /// commit of their rev.
    pub update: Option<Update>,
    /// Read only (for the language server): never fetch, never write
    /// `xero.lock`, and run no git. A git dependency is taken from its
    /// checkout in `build/deps` (at the locked commit if `xero.lock` has
    /// it); one that is not there, or a path dependency that does not exist,
    /// is left out and reported in `Resolved::problems`.
    pub offline: bool,
}

#[derive(Debug, Clone)]
pub enum Update {
    All,
    Only(String),
}

#[derive(Debug, Clone)]
pub struct Resolved {
    /// Every dependency, transitively, as (name, its `src` directory).
    pub packages: Vec<(String, PathBuf)>,
    /// The graph as resolved (what `xero.lock` now holds, if written).
    pub lock: Lock,
    /// How it differs from the previous `xero.lock`.
    pub changes: Vec<Change>,
    pub wrote_lock: bool,
    /// Offline: the dependencies left out, and why.
    pub problems: Vec<String>,
}

const GIT_MISSING: &str = "git is not installed (it is needed to fetch git dependencies)";

/// Runs git (in `dir`, if given; `target` is appended as the last argument)
/// and returns its trimmed stdout, or its stderr as the error.
fn git(dir: Option<&Path>, args: &[&str], target: Option<&Path>) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.args(["-c", "advice.detachedHead=false"]);
    // only the ordinary transports: no `fd::`, `ext::` or other remote
    // helpers named by a manifest
    cmd.args(["-c", "protocol.allow=never"]);
    for p in ["https", "http", "ssh", "git", "file"] {
        cmd.arg("-c").arg(format!("protocol.{p}.allow=always"));
    }
    if let Some(d) = dir {
        // `--git-dir` too, so a directory that is not a repository never
        // falls back to the repository around the project
        cmd.arg("-C").arg(d).arg("--git-dir").arg(d.join(".git"));
    }
    cmd.args(args);
    if let Some(t) = target {
        cmd.arg(t);
    }
    let o = cmd.output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            GIT_MISSING.to_string()
        } else {
            format!("cannot run git: {e}")
        }
    })?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
    }
}

fn head(dir: &Path) -> Result<String, String> {
    // a checkout at a locked commit is detached, so `.git/HEAD` holds the
    // hash itself: a cached build then needs no git at all
    if let Ok(h) = std::fs::read_to_string(dir.join(".git").join("HEAD")) {
        let h = h.trim();
        if crate::lock::is_commit_hash(h) {
            return Ok(h.to_string());
        }
    }
    git(Some(dir), &["rev-parse", "HEAD"], None)
        .map_err(|e| format!("cannot read the commit of `{}`: {e}", dir.display()))
}

/// Checks that the checkout in `dir` is at `commit`.
fn check_head(name: &str, dir: &Path, commit: &str, cached: bool) -> Result<(), String> {
    let found = head(dir)?;
    if found == commit {
        return Ok(());
    }
    Err(if cached {
        format!(
            "`{}` should hold commit {commit} of `{name}` (as locked in `{LOCKFILE}`), but is at {found}; delete it and build again",
            dir.display()
        )
    } else {
        format!("fetched `{name}` at commit {found}, but `{LOCKFILE}` locks it at {commit}")
    })
}

/// Moves a finished checkout from `tmp` to `dir`.
fn place(tmp: &Path, dir: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::rename(tmp, dir).map_err(|e| {
        let _ = std::fs::remove_dir_all(tmp);
        format!("cannot move a dependency into `{}`: {e}", dir.display())
    })
}

/// The subset of TOML a manifest uses: `[sections]`, `key = "string"`, and
/// inline tables `key = { a = "x", b = "y" }`; `#` comments.
pub fn parse_manifest(text: &str) -> Result<Manifest, String> {
    let mut section = String::new();
    let mut name = None;
    let mut version = String::from("0.0.0");
    let mut deps = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        let at = |m: String| format!("line {}: {m}", n + 1);
        if line.is_empty() {
            continue;
        }
        if let Some(s) = line.strip_prefix('[') {
            section = s
                .strip_suffix(']')
                .ok_or_else(|| at("expected `]`".into()))?
                .trim()
                .to_string();
            if section != "package" && section != "dependencies" {
                return Err(at(format!("unknown section `[{section}]`")));
            }
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| at("expected `key = value`".into()))?;
        let key = key.trim().trim_matches('"').to_string();
        let value = value.trim();
        match section.as_str() {
            "package" => {
                let v = string(value).map_err(at)?;
                match key.as_str() {
                    "name" => name = Some(v),
                    "version" => version = v,
                    "description" | "license" | "authors" => {}
                    k => return Err(at(format!("unknown key `{k}` in `[package]`"))),
                }
            }
            "dependencies" => {
                let table = inline_table(value).map_err(at)?;
                let get = |k: &str| table.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
                let source = match (get("path"), get("git")) {
                    (Some(p), None) => Source::Path(PathBuf::from(p)),
                    (None, Some(url)) => Source::Git {
                        url,
                        rev: get("rev"),
                    },
                    _ => {
                        return Err(at(format!(
                            "dependency `{key}` needs `path = \"...\"` or `git = \"...\"`"
                        )))
                    }
                };
                check_dependency(&key, &source).map_err(at)?;
                deps.push(Dependency { name: key, source });
            }
            _ => return Err(at("a key outside any section".into())),
        }
    }
    let name = name.ok_or("`[package]` needs a `name`")?;
    if !valid_name(&name) {
        return Err(format!(
            "`{name}` is not a valid package name (letters, digits and `_`, starting with a letter)"
        ));
    }
    Ok(Manifest {
        name,
        version,
        deps,
    })
}

/// What a manifest may say about a dependency. The name becomes part of a
/// directory name and the URL and rev are passed to git, so neither may
/// look like an option or hold anything but plain text.
pub fn check_dependency(name: &str, source: &Source) -> Result<(), String> {
    if !valid_name(name) {
        return Err(format!(
            "`{name}` is not a valid dependency name (letters, digits and `_`, starting with a letter)"
        ));
    }
    if let Source::Git { url, rev } = source {
        check_git_source(name, url, rev.as_deref())?;
    }
    Ok(())
}

pub fn check_git_source(name: &str, url: &str, rev: Option<&str>) -> Result<(), String> {
    let plain = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && !s.chars().any(|c| c.is_control() || c == '"' || c == '\\')
    };
    if !plain(url) || url.contains("::") || url.contains(char::is_whitespace) {
        return Err(format!(
            "dependency `{name}` has an invalid git URL `{url}`"
        ));
    }
    if let Some(r) = rev {
        if !plain(r) || r.contains(char::is_whitespace) {
            return Err(format!("dependency `{name}` has an invalid `rev` `{r}`"));
        }
    }
    Ok(())
}

pub fn valid_name(n: &str) -> bool {
    let mut cs = n.chars();
    cs.next().is_some_and(|c| c.is_ascii_alphabetic())
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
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

fn string(v: &str) -> Result<String, String> {
    v.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(String::from)
        .ok_or_else(|| format!("expected a quoted string, found `{v}`"))
}

fn inline_table(v: &str) -> Result<Vec<(String, String)>, String> {
    let inner = v
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or_else(|| format!("expected `{{ path = \"...\" }}`, found `{v}`"))?;
    let mut out = Vec::new();
    for part in inner.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (k, v) = part
            .split_once('=')
            .ok_or_else(|| format!("expected `key = \"value\"` in `{part}`"))?;
        out.push((k.trim().to_string(), string(v.trim())?));
    }
    Ok(out)
}

/// `xeroc new`: a project directory with a manifest, `src/main.xr` (or
/// `src/lib.xr`), a test and a `.gitignore`.
pub fn new_project(dir: &Path, lib: bool) -> Result<String, String> {
    let name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("expected a directory name")?
        .to_string();
    if !valid_name(&name) {
        return Err(format!(
            "`{name}` is not a valid package name (letters, digits and `_`, starting with a letter)"
        ));
    }
    if dir.exists() {
        return Err(format!("`{}` already exists", dir.display()));
    }
    let w = |p: PathBuf, text: String| -> Result<(), String> {
        std::fs::create_dir_all(p.parent().unwrap())
            .and_then(|_| std::fs::write(&p, text))
            .map_err(|e| format!("cannot write `{}`: {e}", p.display()))
    };
    w(
        dir.join(MANIFEST),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n[dependencies]\n"),
    )?;
    if lib {
        w(
            dir.join("src/lib.xr"),
            format!("// The `{name}` library: `import {name}`.\n\nmodule {name}\n\npub fn add(a: i32, b: i32) -> i32 {{\n    a + b\n}}\n"),
        )?;
        w(
            dir.join("tests/basics.xr"),
            format!("import {name}\n\nfn test_add() {{\n    assert_eq({name}.add(2, 2), 4)\n}}\n"),
        )?;
    } else {
        w(
            dir.join("src/main.xr"),
            "import greeting\n\nfn main() {\n    println(greeting.hello(\"world\"))\n}\n".into(),
        )?;
        w(
            dir.join("src/greeting.xr"),
            "module greeting\n\npub fn hello(name: &str) -> String {\n    format(\"Hello, {}!\", name)\n}\n".into(),
        )?;
        w(
            dir.join("tests/greeting.xr"),
            "import greeting\n\nfn test_hello() {\n    assert_eq(greeting.hello(\"Xero\").as_str(), \"Hello, Xero!\")\n}\n".into(),
        )?;
    }
    w(dir.join(".gitignore"), "/build\n".into())?;
    Ok(name)
}

/// The test functions in a test file: `fn test_...()` at the start of a line.
pub fn test_names(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in src.lines() {
        let l = line.strip_prefix("pub ").unwrap_or(line);
        if let Some(rest) = l.strip_prefix("fn ") {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if name.starts_with("test_") && rest[name.len()..].trim_start().starts_with("()") {
                out.push(name);
            }
        }
    }
    out
}

/// The `main` added to a test file: runs the test named by argument 1.
pub fn test_main(names: &[String]) -> String {
    let mut s = String::from(
        "fn main() {\n    if os_argc() < 2 {\n        return\n    }\n    let which = unsafe {\n        let p = *(os_argv() + 1)\n        let mut n: usize = 0\n        while *(p + n) != 0 {\n            n += 1\n        }\n        str_from_raw(p, n)\n    }\n",
    );
    for n in names {
        s.push_str(&format!(
            "    if which == \"{n}\" {{\n        {n}()\n        return\n    }}\n"
        ));
    }
    s.push_str("}\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dep(line: &str) -> Result<Manifest, String> {
        parse_manifest(&format!(
            "[package]\nname = \"app\"\n[dependencies]\n{line}\n"
        ))
    }

    #[test]
    fn rejects_dependencies_that_could_escape_or_inject() {
        // names become directory names
        assert!(dep(r#""../x" = { git = "file:///r" }"#).is_err());
        assert!(dep(r#""a/b" = { path = "../b" }"#).is_err());
        // URLs and revs are passed to git: nothing that looks like an option
        assert!(dep(r#"x = { git = "--upload-pack=touch pwned" }"#).is_err());
        assert!(dep(r#"x = { git = "-u" }"#).is_err());
        assert!(dep(r#"x = { git = "ext::sh -c touch% pwned" }"#).is_err());
        assert!(dep(r#"x = { git = "file:///r", rev = "--upload-pack=x" }"#).is_err());
        assert!(dep(r#"x = { git = "file:///r", rev = "a b" }"#).is_err());
        assert!(dep(r#"x = { git = "fd::0" }"#).is_err());
        assert!(dep(r#"x = { git = " --upload-pack=x" }"#).is_err());
        // ordinary ones are fine
        assert!(dep(r#"x = { git = "https://example.com/x.git", rev = "v1.2" }"#).is_ok());
        assert!(dep(r#"x_2 = { path = "../x" }"#).is_ok());
    }
}
