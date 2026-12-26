//! Checks the code in the "Learn Xero" guide (docs/guide/*.md).
//!
//! The guide's code blocks follow these conventions (see docs/guide/README.md):
//!
//! * A ```` ```xero ```` block whose first line is `// name.xr` is a complete
//!   program. It is written to that file, in a directory of its own for each
//!   chapter, and the block right after it says what it does:
//!   - ```` ```text ````: `xeroc run name.xr` must succeed and print exactly
//!     this on standard output;
//!   - ```` ```console ````: the commands are run (see below).
//!   A program with neither is an error.
//! * A ```` ```xero ```` block whose first line is `// dir/name.xr`, or a
//!   ```` ```toml ```` block whose first line is `# path`, is a file of a
//!   project: it is written there and checked by the commands that follow.
//! * Any other ```` ```xero ```` block must be marked ```` ```xero fragment ````:
//!   it is part of a program and is not checked.
//! * Every ```` ```console ```` block is run: each `$ command` line runs in a
//!   shell (with `xeroc` on the `PATH`; `cd` carries over to the following
//!   commands and files), and its standard output and error together must be exactly
//!   the lines that follow it, up to the next `$` line.
//!
//! Set `XERO_GUIDE=05` to check only the chapters whose file name contains
//! `05`.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Block {
    info: String,
    body: String,
    line: usize,
}

/// The fenced code blocks of a markdown file, and whether only blank lines
/// separate each block from the one before it.
fn blocks(md: &str) -> Vec<(Block, bool)> {
    let mut out = Vec::new();
    let mut lines = md.lines().enumerate();
    let mut adjacent = false;
    while let Some((n, l)) = lines.next() {
        if let Some(info) = l.strip_prefix("```") {
            let mut body = String::new();
            for (_, l) in lines.by_ref() {
                if l.starts_with("```") {
                    break;
                }
                body.push_str(l);
                body.push('\n');
            }
            out.push((
                Block {
                    info: info.trim().to_string(),
                    body,
                    line: n + 1,
                },
                adjacent,
            ));
            adjacent = true;
        } else if !l.trim().is_empty() {
            adjacent = false;
        }
    }
    out
}

fn shell(dir: &Path, cmd: &str, bin: &Path) -> (String, PathBuf) {
    let cwd_file = dir.join(".guide-cwd");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let script = format!("{{ {cmd} ; }} 2>&1; pwd > '{}'", cwd_file.display());
    let out = Command::new("sh")
        .arg("-c")
        .arg(script)
        .current_dir(dir)
        .env("PATH", path)
        .output()
        .unwrap();
    let cwd = std::fs::read_to_string(&cwd_file)
        .map(|s| PathBuf::from(s.trim()))
        .unwrap_or_else(|_| dir.to_path_buf());
    let _ = std::fs::remove_file(&cwd_file);
    (String::from_utf8_lossy(&out.stdout).into_owned(), cwd)
}

fn run_console(cwd: &mut PathBuf, body: &str, bin: &Path, at: &str, failures: &mut Vec<String>) {
    let mut cmds: Vec<(String, String)> = Vec::new();
    for l in body.lines() {
        if let Some(c) = l.strip_prefix("$ ") {
            cmds.push((c.to_string(), String::new()));
        } else if let Some((_, want)) = cmds.last_mut() {
            want.push_str(l);
            want.push('\n');
        }
    }
    for (cmd, want) in cmds {
        let (got, new_cwd) = shell(cwd, &cmd, bin);
        *cwd = new_cwd;
        if got.trim_end() != want.trim_end() {
            failures.push(format!(
                "{at}: `$ {cmd}`\n--- want\n{want}--- got\n{got}"
            ));
        }
    }
}

fn check_chapter(md_path: &Path, work: &Path, bin: &Path) -> Vec<String> {
    let md = std::fs::read_to_string(md_path).unwrap();
    let name = md_path.file_name().unwrap().to_string_lossy().into_owned();
    let dir = work.join(md_path.file_stem().unwrap());
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // like a reader following along: `cd` in a command carries over to the
    // following blocks, and files are written relative to it
    let mut dir = dir.canonicalize().unwrap();
    let top = dir.clone();
    let mut failures = Vec::new();
    let bs = blocks(&md);
    let mut i = 0;
    while i < bs.len() {
        let (b, _) = &bs[i];
        let at = format!("{name}:{}", b.line);
        let lang = b.info.split_whitespace().next().unwrap_or("");
        let first = b.body.lines().next().unwrap_or("");
        let file = match lang {
            "xero" => first
                .strip_prefix("// ")
                .filter(|p| p.ends_with(".xr") && !p.contains(' ')),
            "toml" => first
                .strip_prefix("# ")
                .filter(|p| p.ends_with(".toml") && !p.contains(' ')),
            _ => None,
        };
        match (lang, file) {
            ("xero", None) if !b.info.contains("fragment") => failures.push(format!(
                "{at}: a xero block must start with `// name.xr` or be marked `xero fragment`"
            )),
            ("xero" | "toml", Some(f)) => {
                let path = dir.join(f);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, &b.body).unwrap();
                let program = lang == "xero" && !f.contains('/');
                let next = bs.get(i + 1).filter(|(_, adjacent)| *adjacent);
                match next.map(|(n, _)| n.info.as_str()) {
                    Some("text") if program => {
                        let want = &next.unwrap().0.body;
                        let out = Command::new(bin.join("xeroc"))
                            .arg("run")
                            .arg(f)
                            .current_dir(&dir)
                            .output()
                            .unwrap();
                        let got = String::from_utf8_lossy(&out.stdout);
                        if !out.status.success() || got != *want {
                            failures.push(format!(
                                "{at}: {f} (exit {:?})\n--- want\n{want}--- got\n{got}{}",
                                out.status.code(),
                                String::from_utf8_lossy(&out.stderr)
                            ));
                        }
                        i += 1;
                    }
                    Some("console") => {}
                    _ if program => failures.push(format!(
                        "{at}: program {f} has no ```text or ```console block after it"
                    )),
                    _ => {}
                }
            }
            ("console", _) => run_console(&mut dir, &b.body, bin, &at, &mut failures),
            _ => {}
        }
        i += 1;
    }
    let _ = std::fs::remove_dir_all(&top);
    failures
}

#[test]
#[cfg(target_os = "linux")]
fn guide_programs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_xeroc"))
        .parent()
        .unwrap()
        .to_path_buf();
    let work = std::env::temp_dir().join(format!("xero-guide-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let filter = std::env::var("XERO_GUIDE").unwrap_or_default();
    let mut chapters: Vec<PathBuf> = std::fs::read_dir(root.join("docs/guide"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .filter(|p| p.to_string_lossy().contains(&filter))
        .collect();
    chapters.sort();
    let handles: Vec<_> = chapters
        .into_iter()
        .map(|c| {
            let (work, bin) = (work.clone(), bin.clone());
            std::thread::spawn(move || check_chapter(&c, &work, &bin))
        })
        .collect();
    let failures: Vec<String> = handles
        .into_iter()
        .flat_map(|h| h.join().unwrap())
        .collect();
    let _ = std::fs::remove_dir_all(&work);
    if !failures.is_empty() {
        panic!(
            "{} guide example(s) failed:\n\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}
