//! Runs every program in `tests/run` and compares stdout (and the exit
//! code) against the `// output:` block at the end of the file, and checks
//! that every program in `tests/fail` is rejected with the diagnostics listed
//! in its `// error:` lines (and the notes and help in its `// note:` and
//! `// help:` lines).

use std::path::{Path, PathBuf};
use std::process::Command;

fn xeroc() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_xeroc"))
}

fn files(dir: &str) -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    let mut v: Vec<PathBuf> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "xr"))
        .collect();
    v.sort();
    v
}

fn expected_output(src: &str) -> (String, i32) {
    let mut out = String::new();
    let mut code = 0;
    let mut in_block = false;
    for line in src.lines() {
        if line.trim() == "// output:" {
            in_block = true;
            continue;
        }
        if let Some(c) = line.trim().strip_prefix("// exit:") {
            code = c.trim().parse().unwrap();
            continue;
        }
        if in_block {
            let l = line
                .strip_prefix("// ")
                .or_else(|| line.strip_prefix("//"))
                .unwrap_or(line);
            out.push_str(l);
            out.push('\n');
        }
    }
    (out, code)
}

/// Extra `xeroc build` flags from `XERO_TEST_FLAGS` (e.g. `--libc`, or
/// `--target aarch64-linux` together with `XERO_TEST_RUNNER=qemu-aarch64`).
fn extra_flags() -> Vec<String> {
    std::env::var("XERO_TEST_FLAGS")
        .unwrap_or_default()
        .split_whitespace()
        .map(String::from)
        .collect()
}

#[test]
fn run_programs() {
    let tmp = std::env::temp_dir().join(format!("xero-tests-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut failures = Vec::new();
    for f in files("tests/run") {
        let src = std::fs::read_to_string(&f).unwrap();
        let (want, want_code) = expected_output(&src);
        // programs that call C functions need the target's C library to link
        if src.contains("// test: native-only") && extra_flags().iter().any(|f| f == "--target") {
            continue;
        }
        let exe = tmp
            .join(f.file_stem().unwrap())
            .with_extension(std::env::consts::EXE_EXTENSION);
        // `// flags: --overflow-checks` in a test adds build flags
        let own_flags: Vec<String> = src
            .lines()
            .filter_map(|l| l.trim().strip_prefix("// flags:"))
            .flat_map(|f| f.split_whitespace().map(String::from).collect::<Vec<_>>())
            .collect();
        let build = Command::new(xeroc())
            .arg("build")
            .args(extra_flags())
            .args(&own_flags)
            .arg(&f)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        if !build.status.success() {
            failures.push(format!(
                "{}: compile failed:\n{}",
                f.display(),
                String::from_utf8_lossy(&build.stderr)
            ));
            continue;
        }
        let mut cmd = match std::env::var("XERO_TEST_RUNNER") {
            Ok(r) if !r.is_empty() => {
                let mut c = Command::new(r);
                c.arg(&exe);
                c
            }
            _ => Command::new(&exe),
        };
        let Some(run) = run_with_timeout(&mut cmd, 120) else {
            failures.push(format!("{}: timed out after 120 s", f.display()));
            continue;
        };
        // the Windows C runtime writes text-mode stdout with CRLF line endings
        let got = String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n");
        let code = run.status.code().unwrap_or(-1);
        if got != want || code != want_code {
            failures.push(format!("{}: output mismatch (exit {code}, want {want_code})\n--- want\n{want}--- got\n{got}", f.display()));
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    annotate(&failures);
    if !failures.is_empty() {
        panic!(
            "{} program(s) failed:\n\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}

/// Run `cmd`, killing it after `secs` seconds (then `None`).
fn run_with_timeout(cmd: &mut Command, secs: u64) -> Option<std::process::Output> {
    use std::process::Stdio;
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let o = std::thread::spawn(move || {
        let mut v = Vec::new();
        std::io::Read::read_to_end(&mut out, &mut v).ok();
        v
    });
    let e = std::thread::spawn(move || {
        let mut v = Vec::new();
        std::io::Read::read_to_end(&mut err, &mut v).ok();
        v
    });
    let start = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(std::process::Output {
                status,
                stdout: o.join().unwrap(),
                stderr: e.join().unwrap(),
            });
        }
        if start.elapsed().as_secs() >= secs {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// On GitHub Actions, report each failure as an error annotation too.
fn annotate(failures: &[String]) {
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        return;
    }
    for f in failures {
        let msg: String = f.chars().take(4000).collect();
        println!(
            "::error title=xero test::{}",
            msg.replace('%', "%25")
                .replace('\r', "")
                .replace('\n', "%0A")
        );
    }
}

#[test]
fn rejected_programs() {
    let mut failures = Vec::new();
    for f in files("tests/fail") {
        let src = std::fs::read_to_string(&f).unwrap();
        let wanted: Vec<&str> = src
            .lines()
            .filter_map(|l| l.trim().strip_prefix("// error:"))
            .map(|s| s.trim())
            .collect();
        assert!(
            !wanted.is_empty(),
            "{} has no `// error:` lines",
            f.display()
        );
        // `// note:` and `// help:` lines must match the start of a rendered
        // `note:` / `help:` line
        let extra: Vec<String> = src
            .lines()
            .filter_map(|l| {
                let l = l.trim();
                ["// note:", "// help:"].iter().find_map(|p| {
                    l.strip_prefix(p)
                        .map(|rest| format!("{}: {}", &p[3..p.len() - 1], rest.trim()))
                })
            })
            .collect();
        let out = Command::new(xeroc()).arg("check").arg(&f).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success() {
            failures.push(format!(
                "{}: compiled successfully but should have been rejected",
                f.display()
            ));
            continue;
        }
        // paths in messages use `\` on Windows and the tests write `/`:
        // compare both with `/`
        let stderr = stderr.replace('\\', "/");
        for w in wanted {
            if !stderr.contains(&w.replace('\\', "/")) {
                failures.push(format!(
                    "{}: expected error containing `{w}`, got:\n{stderr}",
                    f.display()
                ));
            }
        }
        for w in &extra {
            if !stderr.lines().any(|l| l.starts_with(&w.replace('\\', "/"))) {
                failures.push(format!(
                    "{}: expected a line starting with `{w}`, got:\n{stderr}",
                    f.display()
                ));
            }
        }
    }
    annotate(&failures);
    if !failures.is_empty() {
        panic!(
            "{} program(s) failed:\n\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}

/// `-g` puts DWARF into the executable; where gdb is installed, it can stop
/// in a function and show its arguments and locals, the right one of
/// several variables of the same name, and enums by variant.
#[test]
#[cfg(target_os = "linux")]
fn debug_info() {
    let tmp = std::env::temp_dir().join(format!("xero-dbg-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let src = tmp.join("dbg.xr");
    std::fs::write(
        &src,
        "struct Point {\n    x: i32\n    y: i32\n}\n\nfn area(p: &Point, scale: i64) -> i64 {\n    let w = p.x as i64\n    let h = p.y as i64\n    w * h * scale\n}\n\nfn main() {\n    let p = Point { x: 3, y: 4 }\n    println(area(&p, 2))\n}\n",
    )
    .unwrap();
    let exe = tmp.join("dbg");
    let b = Command::new(xeroc())
        .args(["build", "-g", "-O0"])
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", String::from_utf8_lossy(&b.stderr));
    let bytes = std::fs::read(&exe).unwrap();
    let has = |n: &[u8]| bytes.windows(n.len()).any(|w| w == n);
    assert!(
        has(b".debug_info") && has(b".debug_line"),
        "no DWARF sections"
    );
    if Command::new("gdb").arg("--version").output().is_ok() {
        let g = Command::new("gdb")
            .args([
                "-q",
                "-batch",
                "-ex",
                "break area",
                "-ex",
                "run",
                "-ex",
                "next",
                "-ex",
                "print *p",
                "-ex",
                "info locals",
            ])
            .arg(&exe)
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&g.stdout);
        assert!(out.contains("area (p="), "{out}");
        assert!(out.contains("scale=2"), "{out}");
        assert!(out.contains("{x = 3, y = 4}"), "{out}");
        assert!(out.contains("w = 3"), "{out}");
        assert!(out.contains("8\t    let h = p.y as i64"), "{out}");
    }
    // a shadowed variable in a block (and after `let x` again) is told
    // apart; an enum with data shows its variant and the variant's fields
    std::fs::write(
        &src,
        "enum Shape {\n    Circle(f64)\n    Rect(i32, i32)\n}\n\nfn show(n: i32) {\n    println(n)\n}\n\nfn main() {\n    let s = Shape.Rect(3, 4)\n    let o: Option<i64> = Some(5)\n    let none: Option<&Shape> = None\n    let x = 1\n    show(x)\n    {\n        let x = 2\n        show(x)\n    }\n    show(x)\n    let x = 3\n    show(x)\n}\n",
    )
    .unwrap();
    let b = Command::new(xeroc())
        .args(["build", "-g", "-O0"])
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", String::from_utf8_lossy(&b.stderr));
    if Command::new("gdb").arg("--version").output().is_ok() {
        let mut args = vec!["-q", "-batch", "-ex", "break show", "-ex", "run"];
        for i in 0..4 {
            args.extend(["-ex", "up", "-ex", "print x"]);
            if i < 3 {
                args.extend(["-ex", "continue"]);
            }
        }
        args.extend(["-ex", "print s", "-ex", "print o", "-ex", "print none"]);
        let g = Command::new("gdb").args(&args).arg(&exe).output().unwrap();
        let out = String::from_utf8_lossy(&g.stdout);
        let values: Vec<&str> = out
            .lines()
            .filter_map(|l| l.strip_prefix('$'))
            .filter_map(|l| l.split_once(" = ").map(|(_, v)| v))
            .collect();
        assert_eq!(
            values,
            [
                "1",
                "2",
                "1",
                "3",
                "{tag = Rect, Rect = {__0 = 3, __1 = 4}}",
                "{tag = Some, Some = {__0 = 5}}",
                "{pointer = 0x0, None = {<No data fields>}}"
            ],
            "{out}"
        );
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

/// `xeroc fmt` turns tests/fmt/*.in into *.out, and leaves formatted files
/// (and every file of the standard library) unchanged.
#[test]
fn formatter() {
    let tmp = std::env::temp_dir().join(format!("xero-fmt-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for e in std::fs::read_dir(root.join("tests/fmt")).unwrap() {
        let input = e.unwrap().path();
        if input.extension().is_none_or(|x| x != "in") {
            continue;
        }
        let want = std::fs::read_to_string(input.with_extension("out")).unwrap();
        let f = tmp.join("case.xr");
        std::fs::copy(&input, &f).unwrap();
        let o = Command::new(xeroc()).arg("fmt").arg(&f).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let got = std::fs::read_to_string(&f).unwrap();
        assert_eq!(got, want, "{}", input.display());
        // formatting again changes nothing
        let again = Command::new(xeroc())
            .args(["fmt", "--check"])
            .arg(&f)
            .output()
            .unwrap();
        assert!(
            again.status.success(),
            "{}: not idempotent",
            input.display()
        );
    }
    let mut std_files: Vec<PathBuf> = std::fs::read_dir(root.join("std"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "xr"))
        .collect();
    std_files.sort();
    let o = Command::new(xeroc())
        .args(["fmt", "--check"])
        .args(&std_files)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "std is not formatted:\n{}",
        String::from_utf8_lossy(&o.stdout)
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

/// `xeroc new`, then `build`, `run` and `test` in the project, with a
/// library it depends on by path.
#[test]
fn project_workflow() {
    let tmp = std::env::temp_dir().join(format!("xero-proj-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let x = |dir: &Path, args: &[&str]| {
        Command::new(xeroc())
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
    };
    let ok = |o: &std::process::Output, what: &str| {
        assert!(
            o.status.success(),
            "{what} failed:\n{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n")
    };
    ok(&x(&tmp, &["new", "app"]), "new app");
    ok(&x(&tmp, &["new", "--lib", "mathlib"]), "new --lib");
    // the library's own module `words`: found next to it also when the
    // library is a dependency (the app has a `words` module of its own too)
    std::fs::write(
        tmp.join("mathlib/src/lib.xr"),
        "module mathlib\n\nimport words\n\npub fn triple(x: i32) -> i32 {\n    x * words.three()\n}\n",
    )
    .unwrap();
    std::fs::write(
        tmp.join("mathlib/src/words.xr"),
        "module words\n\npub fn three() -> i32 {\n    3\n}\n",
    )
    .unwrap();
    std::fs::write(
        tmp.join("mathlib/tests/basics.xr"),
        "import mathlib\n\nfn test_triple() {\n    assert_eq(mathlib.triple(2), 6)\n}\n\nfn test_broken() {\n    assert_eq(mathlib.triple(2), 7)\n}\n",
    )
    .unwrap();
    let app = tmp.join("app");
    let mut manifest = std::fs::read_to_string(app.join("xero.toml")).unwrap();
    manifest.push_str("mathlib = { path = \"../mathlib\" }\n");
    std::fs::write(app.join("xero.toml"), manifest).unwrap();
    std::fs::write(
        app.join("src/main.xr"),
        "import greeting\nimport mathlib\nimport words\n\nfn main() {\n    println(greeting.hello(\"Xero\"))\n    println(mathlib.triple(14))\n    println(words.app())\n}\n",
    )
    .unwrap();
    std::fs::write(
        app.join("src/words.xr"),
        "module words\n\npub fn app() -> i32 {\n    7\n}\n",
    )
    .unwrap();
    let out = ok(&x(&app, &["run"]), "run");
    assert_eq!(out, "Hello, Xero!\n42\n7\n");
    // a module declaration names the module as inside its package, in a
    // dependency as in the project itself
    let words = tmp.join("mathlib/src/words.xr");
    let good = std::fs::read_to_string(&words).unwrap();
    std::fs::write(&words, good.replace("module words", "module mathlib.words")).unwrap();
    let o = x(&app, &["run"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("this file is imported as `words`, but it declares `module mathlib.words`"),
        "{err}"
    );
    std::fs::write(&words, good).unwrap();
    let mine = app.join("src/words.xr");
    let good = std::fs::read_to_string(&mine).unwrap();
    std::fs::write(&mine, good.replace("module words", "module app.words")).unwrap();
    let o = x(&app, &["run"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("this file is imported as `words`, but it declares `module app.words`"),
        "{err}"
    );
    std::fs::write(&mine, good).unwrap();
    ok(&x(&app, &["build"]), "build");
    let exe = app
        .join("build/app")
        .with_extension(std::env::consts::EXE_EXTENSION);
    let built = Command::new(&exe).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&built.stdout).replace("\r\n", "\n"),
        "Hello, Xero!\n42\n7\n"
    );
    // a new project is formatted; a messy file gets formatted
    ok(&x(&app, &["fmt", "--check"]), "fmt --check");
    std::fs::write(
        app.join("src/extra.xr"),
        "module extra\npub fn one()->i32{1}\n",
    )
    .unwrap();
    assert!(!x(&app, &["fmt", "--check"]).status.success());
    ok(&x(&app, &["fmt"]), "fmt");
    assert_eq!(
        std::fs::read_to_string(app.join("src/extra.xr")).unwrap(),
        "module extra\npub fn one() -> i32 { 1 }\n"
    );
    let t = ok(&x(&app, &["test"]), "test");
    assert!(t.contains("test greeting.test_hello ... ok"), "{t}");
    // one test passes, one fails: exit code 1 and the assertion shown
    let lib = x(&tmp.join("mathlib"), &["test"]);
    assert!(!lib.status.success());
    let lt = String::from_utf8_lossy(&lib.stdout);
    assert!(lt.contains("test basics.test_triple ... ok"), "{lt}");
    assert!(lt.contains("test basics.test_broken ... FAILED"), "{lt}");
    assert!(lt.contains("left: 6"), "{lt}");
    assert!(lt.contains("1 passed, 1 failed"), "{lt}");
    let only = ok(&x(&tmp.join("mathlib"), &["test", "triple"]), "test filter");
    assert!(only.contains("1 passed, 0 failed"), "{only}");
    // the full name, as printed, works as a filter too
    let full = ok(
        &x(&tmp.join("mathlib"), &["test", "basics.test_triple"]),
        "test filter by full name",
    );
    assert!(full.contains("1 passed, 0 failed"), "{full}");
    // `check` of a library, and of a file in a project (a test file, which
    // imports the project's modules and has no `main`), also from `src/`
    ok(&x(&tmp.join("mathlib"), &["check"]), "check a library");
    ok(
        &x(&tmp.join("mathlib"), &["check", "tests/basics.xr"]),
        "check a test file",
    );
    ok(
        &x(&app.join("src"), &["check", "main.xr"]),
        "check from src/",
    );
    // diagnostics show paths relative to the project, in every mode
    std::fs::write(
        app.join("src/extra.xr"),
        "module extra\n\npub fn one() -> i32 {\n    true\n}\n",
    )
    .unwrap();
    std::fs::write(
        app.join("src/main.xr"),
        "import extra\n\nfn main() {\n    println(extra.one())\n}\n",
    )
    .unwrap();
    for (dir, args) in [
        (&app, &["check"][..]),
        (&app, &["build"][..]),
        (&app, &["check", "src/main.xr"][..]),
        (&app.join("src"), &["run", "main.xr"][..]),
    ] {
        let o = x(dir, args);
        let err = String::from_utf8_lossy(&o.stderr).replace('\\', "/");
        assert!(!o.status.success(), "{args:?} should fail");
        assert!(err.contains("--> src/extra.xr:3:"), "{args:?}: {err}");
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

/// `xero.lock`: git dependencies (by tag and by branch, from local
/// `file://` repositories) are locked to a commit, a build keeps that commit
/// when upstream moves, `xeroc update` moves it, `--locked` refuses to
/// change the lock, and path dependencies are recorded too.
#[test]
fn lock_file() {
    let tmp = std::env::temp_dir().join(format!("xero-lock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let run = |dir: &Path, args: &[&str], env: &[(&str, &str)]| {
        let o = Command::new(xeroc())
            .args(args)
            .envs(env.iter().copied())
            .current_dir(dir)
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n");
        let err = String::from_utf8_lossy(&o.stderr).replace("\r\n", "\n");
        (o.status.success(), out, err)
    };
    let ok = |dir: &Path, args: &[&str]| {
        let (good, out, err) = run(dir, args, &[]);
        assert!(good, "xeroc {args:?} failed:\n{out}{err}");
        (out, err)
    };
    let git = |dir: &Path, args: &[&str]| {
        let o = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    // a library whose `version()` returns `v`, committed to a fresh repository
    let lib = |name: &str, v: i32| {
        let dir = tmp.join(name);
        std::fs::write(
            dir.join("src/lib.xr"),
            format!("module {name}\n\npub fn version() -> i32 {{\n    {v}\n}}\n"),
        )
        .unwrap();
        dir
    };
    let commit = |dir: &Path, msg: &str| {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "--quiet", "-m", msg]);
        git(dir, &["rev-parse", "HEAD"])
    };
    let mut first = Vec::new();
    for name in ["textutil", "strutil"] {
        ok(&tmp, &["new", "--lib", name]);
        let dir = lib(name, 1);
        git(&dir, &["init", "--quiet"]);
        git(&dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git(&dir, &["config", "user.name", "Xero Test"]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "commit.gpgsign", "false"]);
        first.push(commit(&dir, "one"));
    }
    git(&tmp.join("textutil"), &["tag", "v1"]);
    ok(&tmp, &["new", "--lib", "helper"]);
    ok(&tmp, &["new", "app"]);
    let app = tmp.join("app");
    let url = |name: &str| {
        let p = tmp.join(name).display().to_string().replace('\\', "/");
        format!("file://{}{p}", if p.starts_with('/') { "" } else { "/" })
    };
    let base_manifest = std::fs::read_to_string(app.join("xero.toml")).unwrap();
    let manifest = format!(
        "{base_manifest}textutil = {{ git = \"{}\", rev = \"v1\" }}\nstrutil = {{ git = \"{}\", rev = \"main\" }}\nhelper = {{ path = \"../helper\" }}\n",
        url("textutil"),
        url("strutil")
    );
    std::fs::write(app.join("xero.toml"), &manifest).unwrap();
    std::fs::write(
        app.join("src/main.xr"),
        "import textutil\nimport strutil\nimport helper\n\nfn main() {\n    println(textutil.version())\n    println(strutil.version())\n    println(helper.add(1, 1))\n}\n",
    )
    .unwrap();
    assert!(!app.join("xero.lock").exists());

    // no lock: resolve and write one
    let (out, err) = ok(&app, &["run"]);
    assert_eq!(out, "1\n1\n2\n");
    assert!(err.contains("updated xero.lock"), "{err}");
    let lock = std::fs::read_to_string(app.join("xero.lock")).unwrap();
    let expected = format!(
        "# xero.lock: the exact dependencies of this project, written by xeroc.\n\
         # Commit it; do not edit it by hand (`xeroc update` moves git dependencies).\n\
         version = 1\n\
         \n[[package]]\nname = \"helper\"\npath = \"../helper\"\n\
         \n[[package]]\nname = \"strutil\"\ngit = \"{}\"\nrev = \"main\"\ncommit = \"{}\"\n\
         \n[[package]]\nname = \"textutil\"\ngit = \"{}\"\nrev = \"v1\"\ncommit = \"{}\"\n",
        url("strutil"),
        first[1],
        url("textutil"),
        first[0]
    );
    assert_eq!(lock, expected);
    assert!(app
        .join(format!("build/deps/textutil-{}/xero.toml", first[0]))
        .is_file());

    // upstream moves: a normal build keeps the locked commits
    let textutil2 = commit(&lib("textutil", 2), "two");
    let strutil2 = commit(&lib("strutil", 2), "two");
    let (out, err) = ok(&app, &["run"]);
    assert_eq!(out, "1\n1\n2\n");
    assert!(!err.contains("xero.lock"), "{err}");
    assert_eq!(
        std::fs::read_to_string(app.join("xero.lock")).unwrap(),
        lock
    );

    // a fresh checkout fetches the locked commit; when the server will not
    // serve a commit that is no longer a branch tip by hash (protocol v0),
    // it falls back to a full clone
    std::fs::remove_dir_all(app.join("build")).unwrap();
    let (good, out, err) = run(
        &app,
        &["run", "--locked"],
        &[
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "protocol.version"),
            ("GIT_CONFIG_VALUE_0", "0"),
        ],
    );
    assert!(good, "{out}{err}");
    assert_eq!(out, "1\n1\n2\n");
    assert!(err.contains("cloning the whole repository"), "{err}");
    assert_eq!(
        std::fs::read_to_string(app.join("xero.lock")).unwrap(),
        lock
    );

    // a checkout that is not at the locked commit is an error
    let cached = app.join(format!("build/deps/strutil-{}", first[1]));
    git(&cached, &["checkout", "--quiet", "--detach", &strutil2]);
    let (good, _, err) = run(&app, &["build"], &[]);
    assert!(!good);
    assert!(
        err.contains(&format!("should hold commit {}", first[1])),
        "{err}"
    );
    std::fs::remove_dir_all(&cached).unwrap();

    // `xeroc update strutil` moves only strutil; `xeroc update` the rest
    let (out, _) = ok(&app, &["update", "strutil"]);
    assert_eq!(
        out,
        format!("strutil: {} -> {}\n", &first[1][..7], &strutil2[..7])
    );
    let (out, _) = ok(&app, &["run", "--locked"]);
    assert_eq!(out, "1\n2\n2\n");
    let (out, _) = ok(&app, &["update"]);
    assert_eq!(out, "xero.lock is up to date\n");
    let lock = std::fs::read_to_string(app.join("xero.lock")).unwrap();
    assert!(lock.contains(&format!("commit = \"{strutil2}\"")), "{lock}");
    assert!(
        lock.contains(&format!("commit = \"{}\"", first[0])),
        "{lock}"
    );
    assert!(!lock.contains(&textutil2), "{lock}");
    let (good, _, err) = run(&app, &["update", "helper"], &[]);
    assert!(!good && err.contains("path dependency"), "{err}");
    let (good, _, err) = run(&app, &["update", "nothere"], &[]);
    assert!(
        !good && err.contains("no dependency named `nothere`"),
        "{err}"
    );

    // the manifest changes: `--locked` fails and leaves the lock alone ...
    let moved = manifest.replace("rev = \"v1\"", "rev = \"main\"");
    std::fs::write(app.join("xero.toml"), &moved).unwrap();
    for cmd in ["build", "check", "test", "run"] {
        let (good, _, err) = run(&app, &[cmd, "--locked"], &[]);
        assert!(!good, "{cmd} --locked should fail");
        assert!(
            err.contains("dependency `textutil`") && err.contains("--locked"),
            "{err}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(app.join("xero.lock")).unwrap(),
        lock
    );
    // ... and a normal build re-resolves only what changed
    let (out, err) = ok(&app, &["run"]);
    assert_eq!(out, "2\n2\n2\n");
    assert!(
        err.contains(&format!(
            "textutil: v1 at {} -> main at {}",
            &first[0][..7],
            &textutil2[..7]
        )),
        "{err}"
    );
    let lock = std::fs::read_to_string(app.join("xero.lock")).unwrap();
    assert!(lock.contains(&format!("rev = \"main\"\ncommit = \"{textutil2}\"")));
    assert!(lock.contains(&format!("commit = \"{strutil2}\"")));

    // removing a path dependency is a change `--locked` refuses too
    let fewer = moved.replace("helper = { path = \"../helper\" }\n", "");
    std::fs::write(app.join("xero.toml"), fewer).unwrap();
    std::fs::write(
        app.join("src/main.xr"),
        "import textutil\n\nfn main() {\n    println(textutil.version())\n}\n",
    )
    .unwrap();
    let (good, _, err) = run(&app, &["build", "--locked"], &[]);
    assert!(!good && err.contains("helper: removed"), "{err}");
    ok(&app, &["build"]);
    let lock = std::fs::read_to_string(app.join("xero.lock")).unwrap();
    assert!(!lock.contains("helper"), "{lock}");
    ok(&app, &["build", "--locked"]);

    // a project without dependencies gets no lock
    ok(&tmp.join("helper"), &["build"]);
    assert!(!tmp.join("helper/xero.lock").exists());
    let _ = std::fs::remove_dir_all(&tmp);
}

/// With overflow checks, `+` that overflows panics with a message; without
/// them it wraps.
#[test]
fn overflow_checks() {
    let tmp = std::env::temp_dir().join(format!("xero-ovf-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let src = tmp.join("ovf.xr");
    std::fs::write(
        &src,
        "fn big() -> i32 { 2147483600 }\nfn main() {\n    println(big() + 48)\n}\n",
    )
    .unwrap();
    for (flag, wraps) in [
        ("--overflow-checks", false),
        ("--no-overflow-checks", true),
        ("-O0", false),
    ] {
        let exe = tmp
            .join("ovf")
            .with_extension(std::env::consts::EXE_EXTENSION);
        let build = Command::new(xeroc())
            .args(["build", flag])
            .arg(&src)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        let run = Command::new(&exe).output().unwrap();
        let out = String::from_utf8_lossy(&run.stdout);
        let err = String::from_utf8_lossy(&run.stderr);
        if wraps {
            assert!(
                run.status.success() && out.trim() == "-2147483648",
                "{flag}: {out} {err}"
            );
        } else {
            assert!(!run.status.success(), "{flag}: should have panicked");
            assert!(
                err.contains("panic: attempt to add with overflow"),
                "{flag}: {err}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Large values are handled through memory, never as huge LLVM aggregates
/// (which LLVM's instruction selection takes minutes or crashes on): an
/// async fn holding an 8 KB buffer across awaits, whose future is moved
/// through `Executor.start` and `block_on`, and a 64 KB local array, build
/// at -O2 within seconds.
#[test]
fn large_values_compile_fast() {
    let tmp = std::env::temp_dir().join(format!("xero-big-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let src = tmp.join("big.xr");
    std::fs::write(&src, "import std.net.{AsyncTcpListener, AsyncTcpStream, SocketAddr}\nimport std.io.{Error}\nimport std.task\nimport std.task.{Executor}\n\nasync fn handler(l: &AsyncTcpListener) -> Result<(), Error> {\n    let (mut conn, _) = try l.accept().await\n    let mut buf = [0u8; 8192]\n    loop {\n        let n = try conn.read(&mut buf).await\n        if n == 0 {\n            return Ok(())\n        }\n        try conn.write_all(&buf[..n]).await\n    }\n}\n\nasync fn client(addr: SocketAddr) {\n    let mut s = AsyncTcpStream.connect(addr).await.unwrap()\n    s.write_all(\"ping\".as_bytes()).await.unwrap()\n    s.shutdown_write().unwrap()\n    println(s.read_to_string().await.unwrap())\n}\n\nasync fn hold(k: u8) -> u32 {\n    let mut b = [k; 8192]\n    task.yield_now().await\n    b[8191] = 1\n    b[0] as u32 + b[8191] as u32\n}\n\nfn local(k: usize) -> i32 {\n    let mut b = [0u8; 65536]\n    b[k] = 1\n    b[3] as i32\n}\n\nfn main() {\n    let l = AsyncTcpListener.bind(\"127.0.0.1:0\").unwrap()\n    let addr = l.local_addr().unwrap()\n    let mut ex = Executor.new()\n    ex.start(handler(&l))\n    ex.start(client(addr))\n    ex.run()\n    println(task.block_on(hold(4)))\n    println(local(3))\n}\n").unwrap();
    let exe = tmp
        .join("big")
        .with_extension(std::env::consts::EXE_EXTENSION);
    let start = std::time::Instant::now();
    let build = Command::new(xeroc())
        .arg("build")
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    let took = start.elapsed();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    assert!(took.as_secs() < 20, "building took {took:?}");
    let run = Command::new(&exe).output().unwrap();
    // Windows ends lines with \r\n
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"),
        "ping\n5\n1\n"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

/// `fn add(a: i32, b: i32) -> i32 { a + b }` must compile to straight-line
/// code with no calls, allocation or runtime support.
#[test]
fn add_is_zero_cost() {
    let tmp = std::env::temp_dir().join(format!("xero-asm-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let src = tmp.join("add.xr");
    std::fs::write(
        &src,
        "export fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    )
    .unwrap();
    let asm = tmp.join("add.s");
    let out = Command::new(xeroc())
        .args([
            "build",
            "--lib",
            "--emit",
            "asm",
            "--target",
            "x86_64-linux",
            "-o",
        ])
        .arg(&asm)
        .arg(&src)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::fs::read_to_string(&asm).unwrap();
    let body: Vec<&str> = text
        .lines()
        .skip_while(|l| !l.starts_with("add:"))
        .skip(1)
        .take_while(|l| !l.starts_with(".Lfunc_end"))
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('.'))
        .collect();
    assert_eq!(
        body,
        vec!["lea\teax, [rdi + rsi]", "ret"],
        "unexpected code for add:\n{text}"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

/// On Linux, programs that declare no C functions run on Xero's own runtime:
/// a small static executable with no dynamic loader and no libc.
#[test]
#[cfg(target_os = "linux")]
fn linux_programs_need_no_libc() {
    let tmp = std::env::temp_dir().join(format!("xero-static-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let exe = tmp.join("hello");
    let hello = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/hello.xr");
    let out = Command::new(xeroc())
        .arg("build")
        .arg(&hello)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bytes = std::fs::read(&exe).unwrap();
    // ELF program headers: no PT_INTERP (3) and no PT_DYNAMIC (2)
    let phoff = u64::from_le_bytes(bytes[32..40].try_into().unwrap()) as usize;
    let phentsize = u16::from_le_bytes(bytes[54..56].try_into().unwrap()) as usize;
    let phnum = u16::from_le_bytes(bytes[56..58].try_into().unwrap()) as usize;
    for i in 0..phnum {
        let at = phoff + i * phentsize;
        let kind = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        assert!(kind != 2 && kind != 3, "hello is dynamically linked");
    }
    assert!(bytes.len() < 32 * 1024, "hello is {} bytes", bytes.len());
    let run = Command::new(&exe).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "Hello, Xero!\n");
    let _ = std::fs::remove_dir_all(&tmp);
}
