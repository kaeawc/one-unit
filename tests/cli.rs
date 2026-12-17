//! Runs the built binary on `tests/fixture`, and in git repositories made under `CARGO_TARGET_TMPDIR`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn fixture(args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_one-unit"));
    cmd.args(args)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixture"))
        .env("CARGO_TARGET_DIR", concat!(env!("CARGO_TARGET_TMPDIR"), "/fixture"));
    cmd
}

/// The exit code, and the last line the tool wrote.
fn one_unit(args: &[&str]) -> (Option<i32>, String) {
    let out = fixture(args).output().expect("run one-unit");
    let stderr = String::from_utf8_lossy(&out.stderr);
    (out.status.code(), stderr.lines().last().unwrap_or_default().to_owned())
}

#[test]
fn test_tells_passed_failed_and_never_ran_apart() {
    for (unit, name, code, says) in [
        ("fixture", "tests::passes", 0, "passed"),
        ("fixture::other", "counts_for_itself", 0, "passed"),
        ("fixture::other", "fails", 1, "FAILED"),
        ("fixture::other", "aborts", 1, "FAILED"),
        ("fixture::other", "ignored", 125, "the test is ignored"),
        ("fixture::other", "no_such_test", 125, "no test has that exact name"),
        ("fixture::no_such_target", "fails", 125, "target doesn't exist"),
        ("no-such-crate", "fails", 125, "target doesn't exist"),
    ] {
        let (got, line) = one_unit(&["test", unit, name]);
        assert_eq!(got, Some(code), "{unit} {name}: {line}");
        assert!(line.contains(says), "{unit} {name}: {line}");
    }
}

#[test]
fn one_test_alone_streams_and_gets_one_line() {
    for (args, code, says) in [
        (&["test", "fixture", "tests::passes"][..], 0, "one-unit: passed: fixture tests::passes ("),
        (&["test", "fixture::other", "fails"], 1, "one-unit: FAILED: fixture::other fails ("),
        // Without `--exact` this would run `tests::passes`.
        (
            &["test", "fixture", "tests::pass", "--", "--", "--nocapture"],
            125,
            "one-unit: can't tell, no test has that exact name: fixture tests::pass (",
        ),
        (&["test", "fixture", "tests::passes", "--", "--", "--nocapture"], 0, "one-unit: passed: fixture tests::passes ("),
        (&["test", "fixture", "tests::passes", "--", "--", "--exact"], 0, "one-unit: passed: fixture tests::passes ("),
    ] {
        let out = fixture(args).output().expect("run one-unit");
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.code(), Some(code), "{args:?}: {stderr}");
        assert!(last(&stderr).starts_with(says), "{args:?}: {stderr}");
        assert_eq!(stderr.matches("one-unit: ").count(), 1, "{args:?}: {stderr}");
        assert_eq!(stdout.matches("\nrunning ").count(), 1, "{args:?}: {stdout}");
    }
}

#[test]
fn checks_fail_on_the_crate_and_not_on_its_absence() {
    assert_eq!(one_unit(&["clippy", "fixture"]).0, Some(0));
    assert_eq!(one_unit(&["doc", "fixture"]).0, Some(0));
    assert_eq!(one_unit(&["feature", "fixture", "broken"]).0, Some(1));
    assert_eq!(one_unit(&["clippy", "fixture", "--", "--features", "broken"]).0, Some(1));
    assert_eq!(one_unit(&["clippy", "no-such-crate"]).0, Some(125));
}

#[test]
fn bad_usage_is_not_a_verdict() {
    assert_eq!(one_unit(&["test", "rb::what/ever", "x"]).0, Some(2));
}

/// A git workspace of `base`, `app` (uses `base`) and `lone`, under `CARGO_TARGET_TMPDIR`, with one
/// commit on `main`. Its own git config, target dir and cargo home, so tests neither see the user's config nor wait for
/// each other's lock on the package cache. Nothing in them is downloaded.
struct Ws {
    root: PathBuf,
    /// The git top level.
    dir: PathBuf,
    /// Where the workspace is, below `dir`.
    sub: &'static str,
    target: PathBuf,
    /// Whether `affected` has to leave every file as it was.
    untouched: bool,
}

impl Ws {
    fn new(name: &str) -> Self {
        Self::below(name, "")
    }

    /// The same workspace, `sub` below the git top level.
    fn below(name: &str, sub: &'static str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("affected").join(name);
        drop(fs::remove_dir_all(&root));
        let ws = Self { dir: root.join("ws"), target: root.join("target"), sub, root, untouched: false };
        let manifest = |name: &str, deps: &str| {
            format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\nlicense = \"MIT\"\n\n[dependencies]\n{deps}")
        };
        ws.write("Cargo.toml", "[workspace]\nmembers = [\"base\", \"app\", \"lone\"]\nresolver = \"3\"\n");
        ws.write("base/Cargo.toml", &manifest("base", ""));
        ws.write("base/src/lib.rs", "pub fn answer() -> u32 {\n    42\n}\n\n#[test]\nfn adds() {\n    assert_eq!(2 + 2, 4);\n}\n");
        ws.write("app/Cargo.toml", &manifest("app", "base = { path = \"../base\" }\n"));
        ws.write("app/src/lib.rs", "pub fn run() -> u32 {\n    base::answer()\n}\n");
        ws.write("app/README.md", "app\n");
        ws.write("lone/Cargo.toml", &manifest("lone", ""));
        ws.write("lone/src/lib.rs", "");
        ws.write(".gitignore", "*.log\n");
        ws.git(&["init", "--quiet", "--initial-branch=main"]);
        ws.lock();
        ws.commit("first");
        ws
    }

    /// `path` is in the workspace; a path starting with `/` is from the git top level.
    fn write(&self, path: &str, text: &str) {
        let path = match path.strip_prefix('/') {
            Some(top) => self.dir.join(top),
            None => self.dir.join(self.sub).join(path),
        };
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Git as the tests want it: nothing from the user's or the environment's configuration.
    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(&self.dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// Writes `Cargo.lock` now, so that running `affected` doesn't change it.
    fn lock(&self) {
        let status = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .arg("generate-lockfile")
            .current_dir(self.dir.join(self.sub))
            .env("CARGO_HOME", self.root.join("cargo-home"))
            .env("CARGO_NET_OFFLINE", "true")
            .status()
            .expect("run cargo");
        assert!(status.success(), "cargo generate-lockfile");
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--message", message]);
    }

    /// Back to the commit: no staged, unstaged or untracked change.
    fn reset(&self) {
        self.git(&["reset", "--quiet", "--hard"]);
        self.git(&["clean", "--quiet", "-fd"]);
    }

    /// The exit code and all of stderr.
    fn affected(&self, args: &[&str]) -> (Option<i32>, String) {
        self.affected_in(".", args)
    }

    fn affected_in(&self, cwd: &str, args: &[&str]) -> (Option<i32>, String) {
        self.affected_with(cwd, args, &[])
    }

    fn affected_with(&self, cwd: &str, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String) {
        let args = [&["affected"], args].concat();
        if !self.untouched {
            return self.one_unit(cwd, &args, env);
        }
        // Cargo brings the checkout's own lockfile up to date first, as any command of it does.
        let mut cargo = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        cargo.args(["metadata", "--format-version", "1"]).current_dir(self.dir.join(cwd)).env("CARGO_HOME", self.root.join("cargo-home"));
        cargo.output().expect("run cargo");
        let before = self.files();
        let answer = self.one_unit(cwd, &args, env);
        let after = self.files();
        let changed: Vec<_> = before.iter().filter(|(path, text)| after.get(*path) != Some(text)).map(|(path, _)| path).collect();
        let new: Vec<_> = after.keys().filter(|path| !before.contains_key(*path)).collect();
        assert!(changed.is_empty() && new.is_empty(), "changed or gone: {changed:?}, new: {new:?}\n{}", answer.1);
        answer
    }

    /// Every file of the checkout and around it, with its content, and what git says about them. Not what a build writes, nor
    /// what the tests do.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::from([("git status".into(), self.git(&["status", "--porcelain"]).into_bytes())]);
        let mut dirs = vec![self.root.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let (path, name) = entry.map(|e| (e.path(), e.file_name())).unwrap();
                if [".git", "cargo-home", "target", "target-all", "temp", "calls", "ran"].iter().any(|not| name == *not) {
                    continue;
                }
                let content = if path.is_symlink() {
                    fs::read_link(&path).unwrap().into_os_string().into_encoded_bytes()
                } else if path.is_dir() {
                    dirs.push(path.clone());
                    Vec::new()
                } else {
                    fs::read(&path).unwrap()
                };
                files.insert(path, content);
            }
        }
        files
    }

    fn one_unit(&self, cwd: &str, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String) {
        let out = self.command(cwd, args, env).output().expect("run one-unit");
        (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    fn command(&self, cwd: &str, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_one-unit"));
        cmd.args(args)
            .current_dir(self.dir.join(cwd))
            .env("CARGO_TARGET_DIR", &self.target)
            .env("CARGO_HOME", self.root.join("cargo-home"))
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(env.iter().copied());
        // Run under nextest, this process has its NEXTEST_PROFILE, run id and so on; the nextest `affected` starts in the
        // workspace under test is its own run, with that workspace's profiles.
        for (name, _) in std::env::vars_os().filter(|(name, _)| name.to_string_lossy().starts_with("NEXTEST")) {
            cmd.env_remove(name);
        }
        cmd
    }
}

fn last(stderr: &str) -> &str {
    stderr.lines().last().unwrap_or_default()
}

#[test]
fn affected_runs_the_changed_crates_and_their_dependents() {
    let ws = Ws::new("passes");
    let main = ["main"];

    // Unstaged, from a subdirectory.
    ws.write("base/src/lib.rs", "pub fn answer() -> u32 {\n    43\n}\n\n#[test]\nfn adds() {\n    assert_eq!(2 + 2, 4);\n}\n");
    let (code, err) = ws.affected_in("base/src", &main);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test base; clippy app ("), "{err}");

    // Staged, and a crate nobody uses: nothing to check after its tests.
    ws.reset();
    ws.write("app/src/lib.rs", "pub fn run() -> u32 {\n    base::answer() + 1\n}\n");
    ws.git(&["add", "app"]);
    let (code, err) = ws.affected(&main);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test app ("), "{err}");

    // Untracked counts; ignored doesn't.
    ws.reset();
    ws.write("lone/NOTES.md", "new\n");
    ws.write("base/debug.log", "ignored\n");
    let (code, err) = ws.affected(&main);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test lone ("), "{err}");

    // A rename counts as both paths.
    ws.reset();
    ws.git(&["mv", "app/README.md", "lone/README.md"]);
    let (code, err) = ws.affected(&main);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test app, lone ("), "{err}");

    // Committed changes count from the merge base: what `main` gained since is not ours.
    ws.reset();
    ws.git(&["checkout", "--quiet", "-b", "feature"]);
    ws.write("lone/src/lib.rs", "// x\n");
    ws.commit("on feature");
    ws.git(&["checkout", "--quiet", "main"]);
    ws.write("app/src/lib.rs", "pub fn run() -> u32 {\n    base::answer() + 2\n}\n");
    ws.commit("on main");
    ws.git(&["checkout", "--quiet", "feature"]);
    let (code, err) = ws.affected(&main);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test lone ("), "{err}");
}

#[test]
fn affected_fails_on_the_step_that_failed() {
    let ws = Ws::new("fails");
    let lib = |body: &str| format!("{body}\n\n#[test]\nfn adds() {{\n    assert_eq!(2 + 2, 4);\n}}\n");

    ws.write("base/src/lib.rs", &lib("pub fn answer() -> u32 {\n    42\n}\n\n#[test]\nfn breaks() {\n    panic!()\n}"));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert_eq!(last(&err).split(" (").next(), Some("one-unit: FAILED: affected main: test base"), "{err}");

    ws.write("base/src/lib.rs", "pub fn answer( {");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "a changed crate that doesn't build: {err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy base, app ("), "{err}");

    // Both fail: clippy is named, as it runs first.
    ws.write("base/src/lib.rs", &lib("pub fn answered() -> u32 {\n    42\n}\n\n#[test]\nfn breaks() {\n    panic!()\n}"));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy base, app ("), "{err}");

    // Its own tests pass; what uses it doesn't build.
    ws.write("base/src/lib.rs", &lib("pub fn answered() -> u32 {\n    42\n}"));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy base, app ("), "{err}");
}

#[test]
fn affected_cant_tell_without_a_base_or_a_change() {
    let ws = Ws::new("unknown");

    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "nothing changed: {err}");
    assert!(last(&err).contains("nothing changed"), "{err}");

    ws.write("README.md", "outside every crate\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(err.contains("not in any crate: README.md"), "{err}");
    assert!(last(&err).contains("no changed file belongs to a crate"), "{err}");

    ws.write("lone/src/lib.rs", "// x\n");
    for base in ["no-such-base", "--output=x"] {
        let (code, err) = ws.affected(&["--", base]);
        assert_eq!(code, Some(125), "{base}: {err}");
    }

    ws.git(&["checkout", "--quiet", "--orphan", "unrelated"]);
    ws.commit("unrelated");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "no merge base: {err}");

    ws.write("Cargo.toml", "[workspace\n");
    let (code, err) = ws.affected(&["unrelated"]);
    assert_eq!(code, Some(125), "the workspace doesn't load: {err}");
}

#[test]
fn affected_cant_tell_outside_a_git_repository() {
    let ws = Ws::new("no-repo");
    // The tests' directory sits inside this repository's: git must not look above the workspace.
    fs::remove_dir_all(ws.dir.join(".git")).unwrap();
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(err.contains("not a git repository"), "{err}");
}

#[test]
fn affected_wont_vouch_for_what_a_workspace_wide_file_could_break() {
    let ws = Ws::new("wide");
    ws.write("Cargo.toml", "[workspace]\nmembers = [\"base\", \"app\", \"lone\"]\nresolver = \"3\"\n\n[profile.dev]\ndebug = 1\n");
    ws.write("clippy.toml", "");
    ws.write("lone/src/lib.rs", "// x\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("Cargo.toml") && last(&err).contains("clippy.toml"), "{err}");

    // A step that fails is still a failure.
    ws.write("lone/src/lib.rs", "pub fn f( {");
    assert_eq!(ws.affected(&["main"]).0, Some(1));

    // Every member changed: nothing is left unchecked.
    ws.write("lone/src/lib.rs", "// x\n");
    ws.write("base/src/lib.rs", "// x\n");
    ws.write("app/src/lib.rs", "// x\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
}

const LIB_TESTED: &str = "pub fn answer() -> u32 {\n    42\n}\n\n#[test]\nfn adds() {\n    assert_eq!(2 + 2, 4);\n}\n";

impl Ws {
    /// `app` now uses `vendor/mid`, a path crate outside the workspace, which uses `base`.
    fn with_vendor(&self) {
        let manifest = |name: &str, deps: &str| {
            format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\nlicense = \"MIT\"\n\n[dependencies]\n{deps}")
        };
        self.write("Cargo.toml", "[workspace]\nmembers = [\"base\", \"app\", \"lone\"]\nexclude = [\"vendor/mid\"]\nresolver = \"3\"\n");
        self.write("vendor/mid/Cargo.toml", &manifest("mid", "base = { path = \"../../base\" }\n"));
        self.write("vendor/mid/src/lib.rs", "pub fn mid() -> u32 {\n    base::answer()\n}\n");
        self.write("app/Cargo.toml", &manifest("app", "mid = { path = \"../vendor/mid\" }\n"));
        self.write("app/src/lib.rs", "pub fn run() -> u32 {\n    mid::mid()\n}\n");
        self.lock();
        self.commit("vendor");
    }
}

#[test]
fn affected_follows_the_resolved_graph() {
    let ws = Ws::new("graph");
    ws.with_vendor();

    // `base` -> `mid` (not a member) -> `app`.
    ws.write("base/src/lib.rs", &LIB_TESTED.replace("answer", "answered"));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy base, app ("), "{err}");

    // A change to `mid` itself is checked through `app`, and is not vouched for: no step runs its tests.
    ws.reset();
    ws.write("vendor/mid/src/lib.rs", "pub fn mid() -> u32 {\n    base::answer() + 1\n}\n");
    ws.write("lone/src/lib.rs", "// x\n");
    for ignore in [&["--ignore", "vendor/mid"][..], &[]] {
        let (code, err) = ws.affected(&[&["main"], ignore].concat());
        assert_eq!(code, Some(125), "{err}");
        assert!(last(&err).contains("vendor/mid/src/lib.rs") && last(&err).contains("clippy and test lone; clippy app"), "{err}");
    }
    ws.write("vendor/mid/src/lib.rs", "pub fn mid() -> u32 {\n    base::answered()\n}\n");
    assert_eq!(ws.affected(&["main"]).0, Some(1), "app doesn't build");

    // Through `[patch]`: `app` names a registry version of `base`, and gets the member.
    let ws = Ws::new("patch");
    ws.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"base\", \"app\", \"lone\"]\nresolver = \"3\"\n\n[patch.crates-io]\nbase = { path = \"base\" }\n",
    );
    ws.write("app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\nbase = \"0.0.0\"\n");
    ws.lock();
    ws.commit("patch");
    ws.write("base/src/lib.rs", &LIB_TESTED.replace("answer", "answered"));
    let (code, err) = ws.affected_with(".", &["main"], &[("CARGO_NET_OFFLINE", "true")]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy base, app ("), "{err}");
}

#[test]
fn affected_wont_pass_a_changed_file_no_step_covers() {
    // The workspace is `rust/`, below the git top level, where files print from.
    let ws = Ws::below("outside", "rust");
    ws.write("lone/src/lib.rs", "// x\n");
    ws.write("/docs/guide.md", "new\n");
    ws.write("/scripts/run.sh", "new\n");
    let (code, err) = ws.affected_in("rust", &["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("docs/guide.md, scripts/run.sh"), "{err}");
    assert!(last(&err).contains("clippy and test lone"), "{err}");

    // `--ignore` is by whole path components, repeatable, and for files in no crate only.
    for (ignore, code) in [
        (&["--ignore", "docs", "--ignore", "scripts/run.sh"][..], 0),
        (&["--ignore", "docs", "--ignore", "scripts/run"], 125),
        (&["--ignore", "doc", "--ignore", "scripts"], 125),
        (&["--ignore", "rust/lone/src/lib.rs", "--ignore", "docs", "--ignore", "scripts"], 0),
    ] {
        let (got, err) = ws.affected_in("rust", &[&["main"], ignore].concat());
        assert_eq!(got, Some(code), "{ignore:?}: {err}");
    }
    assert_eq!(ws.affected_in("rust", &["main", "--ignore", ""]).0, Some(2));

    // Not to a workspace-wide file.
    ws.write("Cargo.toml", "[workspace]\nmembers = [\"base\", \"app\", \"lone\"]\nresolver = \"3\"\n\n[profile.dev]\ndebug = 1\n");
    let (code, err) = ws.affected_in("rust", &["main", "--ignore", "docs", "--ignore", "scripts", "--ignore", "rust"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("rust/Cargo.toml"), "{err}");
}

/// The table with this list, for the root manifest (`workspace`) or a crate's (`package`).
fn lists(of: &str, list: &str) -> String {
    format!("\n[{of}.metadata.one-unit]\n{list}\n")
}

impl Ws {
    /// The workspace is `rust/`. `base` reads `contract/now`, which is a link to `v1`, and the root manifest ignores all of
    /// `contract`, `docs` and `rust/notes`, and `CLAUDE.md`, a link to `AGENTS.md`. `lone` uses a crate from elsewhere, whose list
    /// is wrong here.
    #[cfg(unix)]
    fn with_lists(name: &str) -> Self {
        let ws = Self::below(name, "rust");
        ws.add("Cargo.toml", &lists("workspace", "ignore = [\"../contract\", \"../docs\", \"notes\", \"../CLAUDE.md\"]"));
        ws.add("base/Cargo.toml", &lists("package", "reads = [\"../../contract/now\"]"));
        ws.dep("1.0.0");
        ws.write("/../dep/Cargo.toml", &package("dep", &lists("package", "reads = [\"gone\"]")));
        ws.add("lone/Cargo.toml", "dep = { path = \"../../../dep\" }\n");
        ws.lock();
        for file in ["/contract/v1/a.json", "/contract/v2/a.json", "/docs/a.md", "notes/a.md", "/AGENTS.md"] {
            ws.write(file, "1\n");
        }
        std::os::unix::fs::symlink("v1", ws.dir.join("contract/now")).unwrap();
        std::os::unix::fs::symlink("AGENTS.md", ws.dir.join("CLAUDE.md")).unwrap();
        ws.commit("lists");
        ws
    }

    /// Adds `text` at the end of a file in the workspace.
    fn add(&self, path: &str, text: &str) {
        let old = fs::read_to_string(self.dir.join(self.sub).join(path)).unwrap();
        self.write(path, &format!("{old}{text}"));
    }
}

#[cfg(unix)]
#[test]
fn affected_goes_by_the_lists_in_the_manifests() {
    let ws = Ws::with_lists("lists");

    // Each is relative to its manifest, `reads` goes before `ignore`, and `--ignore` adds to the list.
    for file in ["/contract/v1/new.json", "/contract/v2/a.json", "/docs/a.md", "notes/a.md", "/scripts/run.sh"] {
        ws.write(file, "2\n");
    }
    let (code, err) = ws.affected_in("rust", &["main", "--ignore", "scripts"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test base; clippy app ("), "{err}");

    // Where the link leads is read too. What the change itself removes can still be in `ignore`.
    ws.reset();
    fs::remove_file(ws.dir.join("contract/now")).unwrap();
    std::os::unix::fs::symlink("v2", ws.dir.join("contract/now")).unwrap();
    fs::remove_dir_all(ws.dir.join("docs")).unwrap();
    let (code, err) = ws.affected_in("rust", &["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test base; clippy app ("), "{err}");

    // Nothing ran. `ignore` names a link, and not what it leads to.
    ws.reset();
    ws.write("/docs/a.md", "2\n");
    ws.write("/AGENTS.md", "2\n");
    let (code, err) = ws.affected_in("rust", &["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert_eq!(last(&err), "one-unit: can't tell, no changed file belongs to a crate (ignored: docs/a.md)");
    assert!(err.contains("not in any crate: AGENTS.md"), "{err}");
}

#[cfg(unix)]
#[test]
fn affected_wont_let_a_list_excuse_the_change_that_edits_it() {
    let ws = Ws::with_lists("edited-lists");

    // `lone` runs, and reads the file. Whether another crate does, the list that is new can't say.
    ws.write("/data/a.json", "1\n");
    ws.add("lone/Cargo.toml", &lists("package", "reads = [\"../../data\"]"));
    let (code, err) = ws.affected_in("rust", &["main"]);
    assert_eq!(code, Some(125), "{err}");
    let says = "one-unit: can't tell, data/a.json changed and no step covers it (affected main: clippy and test lone)";
    assert_eq!(last(&err), says);
    assert!(err.contains("this change edits the list in rust/lone/Cargo.toml"), "{err}");

    // Every crate is checked, so the root manifest is. The file that its list newly names isn't.
    ws.reset();
    ws.write("/data/a.json", "1\n");
    let root = fs::read_to_string(ws.dir.join("rust/Cargo.toml")).unwrap();
    ws.write("Cargo.toml", &root.replace("\"notes\"", "\"notes\", \"../data\""));
    for file in ["base/a.md", "app/a.md", "lone/a.md"] {
        ws.write(file, "");
    }
    let (code, err) = ws.affected_in("rust", &["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).starts_with("one-unit: can't tell, data/a.json changed and no step covers it (affected main:"), "{err}");

    // An edit to another part of the manifest is no edit of the list.
    ws.write("Cargo.toml", &format!("{root}\n[profile.release]\ndebug = 1\n"));
    fs::remove_dir_all(ws.dir.join("data")).unwrap();
    ws.write("/docs/a.md", "2\n");
    let (code, err) = ws.affected_in("rust", &["main"]);
    assert_eq!(code, Some(0), "{err}");
}

#[cfg(unix)]
#[test]
fn affected_cant_tell_with_a_list_that_is_wrong() {
    let ws = Ws::with_lists("wrong-lists");
    let root = fs::read_to_string(ws.dir.join("rust/Cargo.toml")).unwrap();
    for (of, list, says) in [
        ("workspace", "ignores = []", "`ignores` below `one-unit` in rust/Cargo.toml means nothing"),
        ("package", "ignore = [\"src\"]", "`ignore` below `one-unit` in rust/lone/Cargo.toml means nothing"),
        ("workspace", "ignore = \"../docs\"", "`ignore` below `one-unit` in rust/Cargo.toml isn't a list of paths"),
        ("package", "reads = [\"../../docs\", \"\"]", "`reads` below `one-unit` in rust/lone/Cargo.toml isn't a list of paths"),
        ("workspace", "ignore = [\"docs\"]", "`ignore` in rust/Cargo.toml names docs, which doesn't exist"),
        // Where upper and lower case are the same, it would lead there, and no changed file would be below it.
        ("package", "reads = [\"../../Docs\"]", "`reads` in rust/lone/Cargo.toml names ../../Docs, which doesn't exist"),
        ("workspace", "ignore = [\"../..\"]", "`ignore` in rust/Cargo.toml names ../.., which is outside the repository"),
        ("package", "reads = [\"/\"]", "`reads` in rust/lone/Cargo.toml names /, which is outside the repository"),
    ] {
        ws.reset();
        if of == "workspace" {
            ws.write("Cargo.toml", &root.replace(&root[root.find("ignore").unwrap()..], list));
        } else {
            ws.add("lone/Cargo.toml", &lists(of, list));
        }
        let (code, err) = ws.affected_in("rust", &["main"]);
        assert_eq!(code, Some(125), "{list}: {err}");
        assert!(last(&err).contains(says), "{list}: {err}");
    }
    ws.reset();
    ws.write("Cargo.toml", &root.replace(&root[root.find("[workspace.metadata").unwrap()..], "[workspace.metadata]\none-unit = []\n"));
    let (code, err) = ws.affected_in("rust", &["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("`one-unit` in rust/Cargo.toml isn't a table"), "{err}");

    // In a crate that the change doesn't touch, and whose file it removes: the list would be wrong for every change after it.
    ws.reset();
    fs::remove_dir_all(ws.dir.join("contract")).unwrap();
    ws.write("lone/src/lib.rs", "// x\n");
    let (code, err) = ws.affected_in("rust", &["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("`reads` in rust/base/Cargo.toml names ../../contract/now, which doesn't exist"), "{err}");
}

#[test]
fn affected_reads_configuration_wherever_cargo_does() {
    let ws = Ws::below("config", "rust");
    for (file, code) in [
        ("/.cargo/config.toml", 125),
        ("/rust-toolchain.toml", 125),
        ("/clippy.toml", 125),
        // In no member's directory, or in one that holds more than one.
        ("/rust/scripts/.cargo/config.toml", 125),
        ("/rust/clippy.toml", 125),
        // Inside exactly one member: its crate, as always.
        ("/rust/base/clippy.toml", 0),
        ("/rust/base/.cargo/config.toml", 0),
        ("/rust/app/rust-toolchain.toml", 0),
    ] {
        ws.reset();
        ws.write("lone/src/lib.rs", "// x\n");
        ws.write(file, "");
        let (got, err) = ws.affected_in("rust", &["main"]);
        assert_eq!(got, Some(code), "{file}: {err}");
        if code == 125 {
            assert!(last(&err).contains(file.trim_start_matches('/')), "{file}: {err}");
        }
    }
}

impl Ws {
    /// Writes the library `dep`, a path crate that isn't in the repository: only `Cargo.lock` shows its version.
    fn dep(&self, version: &str) {
        let dir = self.root.join("dep");
        fs::create_dir_all(dir.join("src")).unwrap();
        let manifest = format!("[package]\nname = \"dep\"\nversion = \"{version}\"\nedition = \"2024\"\n\n[features]\nmore = []\n");
        fs::write(dir.join("Cargo.toml"), manifest).unwrap();
        fs::write(
            dir.join("src/lib.rs"),
            "pub const VERSION: &str = env!(\"CARGO_PKG_VERSION\");\npub fn more() -> bool {\n    cfg!(feature = \"more\")\n}\n",
        )
        .unwrap();
    }
}

#[test]
fn affected_narrows_the_lock_file_to_the_crates_that_use_what_changed() {
    let ws = Ws::new("lock");
    let manifest = |name: &str, deps: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n{deps}");
    let lone = manifest("lone", "[dependencies]\ndep = { path = \"../../dep\" }\n");
    ws.dep("1.0.0");
    ws.write("lone/Cargo.toml", &lone);
    ws.write("lone/src/lib.rs", "#[test]\nfn old_enough() {\n    assert!(dep::VERSION < \"2\");\n}\n");
    ws.lock();
    ws.commit("dep");

    // `Cargo.lock` is the only change, and cargo writes it while `affected` runs.
    ws.dep("1.0.1");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test lone ("), "{err}");

    // Its tests ran. Committed on a branch, it is the same change.
    ws.dep("2.0.0");
    ws.git(&["switch", "--quiet", "--create", "bump"]);
    ws.lock();
    ws.commit("dep 2");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: test lone ("), "{err}");
    ws.git(&["switch", "--quiet", "main"]);

    // A new edge in a member is a change to that member.
    ws.dep("1.0.0");
    ws.reset();
    ws.write("lone/Cargo.toml", &format!("{lone}base = {{ path = \"../base\" }}\n"));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test lone ("), "{err}");

    // A package that isn't in this platform's graph: what used it can't be told, or checked.
    ws.reset();
    ws.write("lone/Cargo.toml", &manifest("lone", "[target.'cfg(any())'.dependencies]\ndep = { path = \"../../dep\" }\n"));
    ws.write("lone/src/lib.rs", "");
    ws.lock();
    ws.commit("another platform's");
    ws.dep("1.0.1");
    ws.write("lone/src/lib.rs", "// x\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("can't tell, Cargo.lock changed and no step covers it"), "{err}");

    // No old one to compare with.
    ws.reset();
    ws.git(&["rm", "--quiet", "--cached", "Cargo.lock"]);
    ws.git(&["commit", "--quiet", "--message", "no lock file"]);
    ws.write("lone/src/lib.rs", "// x\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("can't tell, Cargo.lock changed and no step covers it"), "{err}");
}

#[test]
fn affected_compiles_code_behind_a_feature_only_when_told_to() {
    let ws = Ws::new("features");
    ws.dep("1.0.0");
    ws.write(
        "lone/Cargo.toml",
        "[package]\nname = \"lone\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\n\
         dep = { path = \"../../dep\", optional = true }\n",
    );
    let gated = "#[cfg(feature = \"dep\")]\n#[test]\nfn old_enough() {\n    assert!(dep::VERSION < \"2\");\n}\n";
    ws.write("lone/src/lib.rs", gated);
    ws.lock();
    ws.commit("optional");

    ws.write("lone/src/lib.rs", "#[cfg(feature = \"dep\")]\ncompile_error!(\"broken\");\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
    let (code, err) = ws.affected(&["main", "--all-features"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main --all-features: clippy lone ("), "{err}");

    // What only that code uses is in the graph then, and its tests run.
    ws.reset();
    ws.dep("1.0.1");
    ws.lock();
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    let (code, err) = ws.affected(&["main", "--all-features"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main --all-features: clippy and test lone ("), "{err}");
    ws.dep("2.0.0");
    let (code, err) = ws.affected(&["main", "--all-features"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main --all-features: test lone ("), "{err}");
}

#[test]
fn affected_narrows_the_root_manifest_to_the_crates_that_use_a_changed_dependency() {
    let ws = Ws::new("workspace-deps");
    let root = |deps: &str, rest: &str| {
        format!("[workspace]\nmembers = [\"base\", \"app\", \"lone\"]\nresolver = \"3\"\n\n[workspace.dependencies]\n{deps}\n{rest}")
    };
    ws.dep("1.0.0");
    ws.write("Cargo.toml", &root("# One for all.\nlib = { package = \"dep\", path = \"../dep\" }\n", ""));
    ws.write(
        "lone/Cargo.toml",
        "[package]\nname = \"lone\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dev-dependencies]\nlib.workspace = true\n",
    );
    ws.write("lone/src/lib.rs", "#[test]\nfn plain() {\n    assert!(!lib::more());\n}\n");
    ws.lock();
    ws.commit("dep");

    // The root manifest is the only change; `Cargo.lock` doesn't show features.
    ws.write("Cargo.toml", &root("lib = { package = \"dep\", path = \"../dep\", default-features = false }\n", ""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test lone ("), "{err}");

    ws.write("Cargo.toml", &root("lib = { package = \"dep\", path = \"../dep\", features = [\"more\"] }\n", ""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: test lone ("), "{err}");

    // Another section as well.
    ws.write("Cargo.toml", &root("lib = { package = \"dep\", path = \"../dep\" }\n", "[profile.dev]\ndebug = 1\n"));
    ws.write("lone/src/lib.rs", "// x\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("can't tell, Cargo.toml changed and no step covers it"), "{err}");

    // Without a lockfile to compare, what else the change moved doesn't show.
    ws.reset();
    let more = root("lib = { package = \"dep\", path = \"../dep\", default-features = false }\n", "");
    ws.git(&["switch", "--quiet", "--create", "ignored"]);
    ws.git(&["rm", "--quiet", "--cached", "Cargo.lock"]);
    ws.write(".gitignore", "Cargo.lock\n");
    ws.commit("no lock file");
    ws.write("Cargo.toml", &more);
    let (code, err) = ws.affected(&["HEAD"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("can't tell, no changed file belongs to a crate (workspace-wide: Cargo.toml)"), "{err}");
    ws.reset();
    ws.git(&["switch", "--quiet", "main"]);

    // A comment affects nothing, and is nothing to vouch for.
    ws.reset();
    ws.write("Cargo.toml", &root("# One for us all.\nlib = { package = \"dep\", path = \"../dep\" }\n", ""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("no changed file belongs to a crate"), "{err}");
}

impl Ws {
    /// `base` and `lone` use `dep`, a path crate that is no member, and only `base` asks for its feature `more`. `third` uses
    /// none of them. What `affected` changes in its files fails the test.
    fn with_shared(name: &str) -> Self {
        let ws = Self { untouched: true, ..Self::new(name) };
        ws.write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"base\", \"app\", \"lone\", \"third\"]\nexclude = [\"vendor\"]\nresolver = \"3\"\n",
        );
        for name in ["dep", "extra"] {
            ws.write(&format!("vendor/{name}/Cargo.toml"), &package(name, "[features]\nmore = []\nloud = []\n"));
            ws.write(
                &format!("vendor/{name}/src/lib.rs"),
                "#[cfg(feature = \"more\")]\npub fn more() {}\npub fn loud() -> bool {\n    cfg!(feature = \"loud\")\n}\n",
            );
        }
        ws.write("base/Cargo.toml", &uses("base", "dep", "\"more\""));
        ws.write("lone/Cargo.toml", &uses("lone", "dep", ""));
        ws.write("lone/src/lib.rs", "#[test]\nfn quiet() {\n    assert!(!dep::loud());\n}\n");
        ws.write("third/Cargo.toml", &package("third", ""));
        ws.write("third/src/lib.rs", "");
        ws.lock();
        ws.commit("shared");
        ws
    }

    /// Whether `cargo check` passes on the whole workspace: what `affected` answers for.
    fn check_all(&self) -> bool {
        let mut cmd = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        cmd.args(["check", "--workspace", "--quiet"]).current_dir(&self.dir).env("CARGO_HOME", self.root.join("cargo-home"));
        cmd.env("CARGO_TARGET_DIR", self.root.join("target-all")).output().expect("run cargo").status.success()
    }
}

fn package(name: &str, rest: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n{rest}")
}

/// A member that uses a crate in `vendor` with these features.
fn uses(name: &str, dep: &str, features: &str) -> String {
    package(name, &format!("[dependencies]\n{dep} = {{ path = \"../vendor/{dep}\", features = [{features}] }}\n"))
}

#[test]
fn affected_checks_who_shares_a_dependency_that_loses_a_feature() {
    let ws = Ws::with_shared("shared");
    // `lone` is what the change doesn't touch, and it uses what only `base` asks for.
    ws.write("lone/src/lib.rs", "pub fn run() {\n    dep::more()\n}\n");
    ws.commit("relies on it");
    assert!(ws.check_all());

    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    assert!(!ws.check_all());
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("one-unit: features changed of dep, used by app, lone\n"), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy lone ("), "{err}");

    // A build script that still asks for it doesn't give it to `lone`, and neither does another platform's crate.
    ws.reset();
    let path = "dep = { path = \"../vendor/dep\", features = [\"more\"] }\n";
    ws.write("third/Cargo.toml", &package("third", &format!("[build-dependencies]\n{path}[target.'cfg(any())'.dependencies]\n{path}")));
    ws.write("third/build.rs", "fn main() {}\n");
    ws.lock();
    ws.commit("a build script");
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    assert!(!ws.check_all());
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");

    // It goes with the crate that asked.
    ws.reset();
    ws.write("Cargo.toml", "[workspace]\nmembers = [\"app\", \"lone\", \"third\"]\nexclude = [\"vendor\"]\nresolver = \"3\"\n");
    ws.write("app/Cargo.toml", &package("app", ""));
    ws.write("app/src/lib.rs", "");
    fs::remove_dir_all(ws.dir.join("base")).unwrap();
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy lone, third ("), "{err}");
}

#[test]
fn affected_checks_who_shares_a_dependency_that_gains_a_feature() {
    // One more feature changes what `lone` does, and only its tests show it.
    let ws = Ws::with_shared("shared-gain");
    ws.write("base/Cargo.toml", &uses("base", "dep", "\"more\", \"loud\""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: test app, lone ("), "{err}");
    // Alone `lone` would pass: nothing it uses asks for the feature.
    ws.write("app/Cargo.toml", &package("app", ""));
    ws.write("app/src/lib.rs", "");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: test base, lone ("), "{err}");
    ws.reset();

    // Nothing in `lone` goes by this one.
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        last(&err).starts_with(
            "one-unit: passed: affected main: clippy and test base; clippy app; for changed features clippy and test app, lone ("
        ),
        "{err}"
    );

    // A manifest that changes no feature adds no crate. Nor does a feature that another crate still asks for.
    ws.write("base/Cargo.toml", &format!("{}\n[package.metadata.x]\ny = 1\n", uses("base", "dep", "\"more\"")));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test base; clippy app ("), "{err}");
    ws.reset();
    ws.write("third/Cargo.toml", &uses("third", "dep", "\"more\""));
    ws.lock();
    ws.commit("third asks too");
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test base; clippy app ("), "{err}");
}

#[test]
fn affected_follows_a_feature_of_a_member_and_one_through_the_root_manifest() {
    let ws = Ws::with_shared("shared-member");
    // `lone` uses `base` without saying that it needs `extra`.
    ws.write("base/Cargo.toml", &package("base", "[features]\nextra = []\n"));
    ws.write("base/src/lib.rs", "#[cfg(feature = \"extra\")]\npub fn extra() {}\npub fn answer() -> u32 {\n    42\n}\n");
    ws.write("app/Cargo.toml", &package("app", "[dependencies]\nbase = { path = \"../base\", features = [\"extra\"] }\n"));
    ws.write("lone/Cargo.toml", &package("lone", "[dependencies]\nbase = { path = \"../base\" }\n"));
    ws.write("lone/src/lib.rs", "pub fn run() {\n    base::extra()\n}\n");
    ws.lock();
    ws.commit("a member's feature");
    ws.write("app/Cargo.toml", &package("app", "[dependencies]\nbase = { path = \"../base\" }\n"));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy base, lone ("), "{err}");

    // The workspace's entry is for `extra`, and that is what turns the feature of `dep` on.
    let ws = Ws::with_shared("shared-entry");
    let root = |features: &str| {
        format!(
            "[workspace]\nmembers = [\"base\", \"app\", \"lone\", \"third\"]\nexclude = [\"vendor\"]\nresolver = \"3\"\n\n\
             [workspace.dependencies]\nextra = {{ path = \"vendor/extra\", features = [{features}] }}\n"
        )
    };
    let deep = "[features]\ndeep = [\"dep/more\"]\n\n[dependencies]\ndep = { path = \"../dep\" }\n";
    ws.write("Cargo.toml", &root("\"deep\""));
    ws.write("vendor/extra/Cargo.toml", &package("extra", deep));
    ws.write("base/Cargo.toml", &package("base", "[dependencies]\nextra.workspace = true\n"));
    ws.write("lone/src/lib.rs", "pub fn run() {\n    dep::more()\n}\n");
    ws.lock();
    ws.commit("an entry");
    ws.write("Cargo.toml", &root(""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy lone ("), "{err}");
}

fn git_in(dir: &Path, args: &[&str]) {
    let mut git = Command::new("git");
    git.args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args).current_dir(dir);
    git.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        git.env_remove(var);
    }
    assert!(git.status().unwrap().success(), "git {args:?}");
}

/// A git repository for a crate, to which `publish` adds versions.
fn repository(dir: &Path, lib: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), lib).unwrap();
    git_in(dir, &["init", "--quiet", "--initial-branch=main"]);
}

fn publish(dir: &Path, manifest: &str) {
    fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    git_in(dir, &["add", "--all"]);
    git_in(dir, &["commit", "--quiet", "--message", "version"]);
}

#[test]
fn affected_follows_a_feature_that_a_new_version_stops_asking_for() {
    let ws = Ws::with_shared("shared-lock");
    // Two repositories, as only a package that isn't by path has versions of its own: `mid` asks for a feature of `dep`.
    let (dep, mid) = (ws.root.join("dep"), ws.root.join("mid"));
    for (dir, lib) in [(&dep, "#[cfg(feature = \"more\")]\npub fn more() {}\n"), (&mid, "")] {
        repository(dir, lib);
    }
    let on = |name: &str, features: &str| {
        format!("[dependencies]\n{name} = {{ git = \"file://{}/{name}\", features = [{features}] }}\n", ws.root.display())
    };
    publish(&dep, &package("dep", "[features]\nmore = []\n"));
    publish(&mid, &package("mid", &on("dep", "\"more\"")));
    ws.write("base/Cargo.toml", &package("base", &on("mid", "")));
    ws.write("lone/Cargo.toml", &package("lone", &on("dep", "")));
    ws.write("lone/src/lib.rs", "pub fn run() {\n    dep::more()\n}\n");
    let cargo = |args: &[&str]| {
        let mut cmd = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        cmd.args(args).current_dir(&ws.dir).env("CARGO_HOME", ws.root.join("cargo-home"));
        assert!(cmd.status().unwrap().success(), "cargo {args:?}");
    };
    cargo(&["generate-lockfile"]);
    cargo(&["fetch"]);
    ws.commit("by git");

    publish(&mid, &package("mid", &on("dep", "")));
    cargo(&["update", "mid"]);
    assert_eq!(ws.git(&["status", "--porcelain"]), " M Cargo.lock\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy lone ("), "{err}");

    // The lockfile is a link, and what it leads to changed.
    ws.reset();
    fs::create_dir(ws.dir.join("locks")).unwrap();
    fs::rename(ws.dir.join("Cargo.lock"), ws.dir.join("locks/Cargo.lock")).unwrap();
    std::os::unix::fs::symlink("locks/Cargo.lock", ws.dir.join("Cargo.lock")).unwrap();
    ws.commit("a link");
    cargo(&["update", "mid"]);
    assert_eq!(ws.git(&["status", "--porcelain"]), " M locks/Cargo.lock\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy app, base, lone ("), "{err}");

    // With a lockfile that git doesn't have, the old features are those of the versions in it, and not of the newest.
    ws.reset();
    ws.write("base/Cargo.toml", &package("base", &on("dep", "\"more\"")));
    cargo(&["generate-lockfile"]);
    let locked = fs::read_to_string(ws.dir.join("Cargo.lock")).unwrap();
    publish(&dep, &package("dep", "[features]\nmore = []\nother = []\n"));
    cargo(&["update", "dep"]);
    ws.write("Cargo.lock", &locked);
    ws.git(&["rm", "--quiet", "--cached", "Cargo.lock"]);
    ws.write(".gitignore", "Cargo.lock\n");
    ws.commit("no lock file");
    ws.write("base/Cargo.toml", &package("base", &on("dep", "")));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy lone ("), "{err}");
}

#[test]
fn affected_does_not_blame_the_change_for_a_feature_that_another_crate_gives() {
    let ws = Ws::with_shared("shared-unasked");
    // `lone` also uses a feature of `extra` that only `third` asks for, and `third` has nothing to do with `dep`.
    let both = "[dependencies]\ndep = { path = \"../vendor/dep\" }\nextra = { path = \"../vendor/extra\" }\n";
    ws.write("lone/Cargo.toml", &package("lone", both));
    ws.write("lone/src/lib.rs", "pub fn run() {\n    extra::more()\n}\n\n#[test]\nfn quiet() {\n    assert!(!dep::loud());\n}\n");
    ws.write("third/Cargo.toml", &uses("third", "extra", "\"more\""));
    ws.lock();
    ws.commit("unasked");
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    assert!(ws.check_all());
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(err.contains("one-unit: clippy again with third, for the features of the whole workspace\n"), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test base; clippy app; for changed features clippy and test app, lone (built with third) ("), "{err}");

    // With `third` there it still fails, in the tests and then in clippy.
    ws.write("base/Cargo.toml", &uses("base", "dep", "\"loud\""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: test app, lone, third ("), "{err}");
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    ws.write("lone/src/lib.rs", "pub fn run() {\n    extra::more();\n    dep::more()\n}\n");
    ws.commit("and what `base` gives");
    ws.write("base/Cargo.toml", &uses("base", "dep", "\"more\""));
    ws.commit("gives");
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy lone, third ("), "{err}");
}

#[test]
fn affected_cant_tell_when_the_features_before_the_change_cant_be_read() {
    let ws = Ws::with_shared("shared-unread");
    ws.write("third/Cargo.toml", &uses("third", "gone", ""));
    ws.commit("doesn't load");
    ws.git(&["switch", "--quiet", "--create", "repair"]);
    ws.write("third/Cargo.toml", &package("third", ""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("can't tell, the features before the change can't be read"), "{err}");
    assert!(last(&err).contains("vendor/gone") && last(&err).contains("clippy and test third)"), "{err}");

    // What is broken anyway still fails, and without a manifest there is nothing to read.
    ws.write("third/src/lib.rs", "pub fn f( {");
    assert_eq!(ws.affected(&["main"]).0, Some(1));
    ws.reset();
    ws.write("third/Cargo.toml", &package("third", ""));
    ws.commit("repaired");
    ws.write("third/src/lib.rs", "// x\n");
    assert_eq!(ws.affected(&["repair"]).0, Some(0));

    // A new crate where the workspace has `more/*`: before the change there was no such directory.
    ws.reset();
    let members = "[workspace]\nmembers = [\"base\", \"app\", \"lone\", \"third\", \"more/*\"]\nexclude = [\"vendor\"]\nresolver = \"3\"\n";
    ws.write("Cargo.toml", members);
    ws.write("more/one/Cargo.toml", &package("one", ""));
    ws.write("more/one/src/lib.rs", "");
    ws.lock();
    ws.commit("a glob");
    ws.write("more/two/Cargo.toml", &uses("two", "dep", "").replace("../vendor", "../../vendor"));
    ws.write("more/two/src/lib.rs", "");
    let (code, err) = ws.affected(&["HEAD"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).contains("clippy and test two ("), "{err}");

    // A lockfile that git doesn't have doesn't matter for this.
    ws.reset();
    ws.git(&["rm", "--quiet", "--cached", "Cargo.lock"]);
    ws.write(".gitignore", "Cargo.lock\n");
    ws.commit("no lock file");
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    let (code, err) = ws.affected(&["HEAD"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).contains("for changed features clippy and test app, lone ("), "{err}");
}

#[test]
fn affected_reads_the_old_features_only_for_a_manifest_and_leaves_nothing() {
    let ws = Ws::with_shared("shared-calls");
    let (fake, calls, temp) = (ws.root.join("cargo"), ws.root.join("calls"), ws.root.join("temp"));
    fs::write(&fake, "#!/bin/sh\necho \"$1\" >> \"$CALLS\"\nexec \"$REAL_CARGO\" \"$@\"\n").unwrap();
    fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    fs::create_dir_all(&temp).unwrap();
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let run = || {
        fs::write(&calls, "").unwrap();
        let env = [
            ("CARGO", fake.to_str().unwrap()),
            ("REAL_CARGO", &real),
            ("CALLS", calls.to_str().unwrap()),
            ("TMPDIR", temp.to_str().unwrap()),
        ];
        let (code, err) = ws.affected_with(".", &["main"], &env);
        assert_eq!(code, Some(0), "{err}");
        assert_eq!(fs::read_dir(&temp).unwrap().count(), 0, "{err}");
        fs::read_to_string(&calls).unwrap()
    };
    ws.write("third/src/lib.rs", "// x\n");
    assert_eq!(run(), "metadata\nclippy\ntest\n");
    // With a manifest that changes no feature there is nobody to check after that.
    ws.write("third/Cargo.toml", &package("third", "[package.metadata.x]\ny = 1\n"));
    assert_eq!(run(), "metadata\nclippy\ntest\ntree\ntree\n");
    ws.reset();

    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    fs::remove_file(ws.dir.join("app/README.md")).unwrap();
    assert_eq!(run(), "metadata\nclippy\ntest\ntree\ntree\ntree\nclippy\ntree\ntest\n");

    // Where `A` and `a` are the same file, the copy has a link to the one when the other is put back.
    ws.reset();
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    fs::remove_file(ws.dir.join("app/README.md")).unwrap();
    ws.write("app/Readme.md", "mine\n");
    ws.affected(&["main"]);

    // Cargo brings the old lockfile up to date, and that isn't the checkout's.
    ws.reset();
    let third = fs::read_to_string(ws.dir.join("third/Cargo.toml")).unwrap();
    ws.write("third/Cargo.toml", &uses("third", "extra", ""));
    ws.commit("out of date");
    ws.write("third/Cargo.toml", &third);
    assert!(run().contains("tree"));

    // Every member changed: nobody is left to find.
    for name in ["base", "app", "lone"] {
        ws.write(&format!("{name}/NOTES.md"), "x\n");
    }
    assert!(!run().contains("tree"));
}

#[test]
fn affected_still_fails_what_fails_without_the_crates_that_share_a_dependency() {
    let root = "[workspace]\nmembers = [\"base\", \"app\", \"lone\", \"third\"]\nexclude = [\"vendor\"]\nresolver = \"3\"\n";
    let on = |dep: &str, features: &str| format!("{dep} = {{ path = \"../vendor/{dep}\", features = [{features}] }}\n");
    let ws = Ws::with_shared("shared-own");
    ws.write("Cargo.toml", root);
    ws.write("base/Cargo.toml", &package("base", &format!("[dependencies]\n{}{}", on("dep", "\"loud\""), on("extra", ""))));
    ws.write("lone/src/lib.rs", "");
    ws.write("third/Cargo.toml", &uses("third", "extra", "\"more\""));
    ws.lock();
    ws.commit("loud");
    let fails = |ws: &Ws, step: &str| {
        let (code, err) = ws.affected(&["main"]);
        assert_eq!(code, Some(1), "{err}");
        assert!(last(&err).starts_with(&format!("one-unit: FAILED: affected main: {step} (")), "{err}");
        assert!(!err.contains("features changed") && !err.contains("again with"), "{err}");
    };

    // `base` uses a feature without asking for it, and `third`, which the change has nothing to do with, asks for it.
    ws.write("base/Cargo.toml", &package("base", &format!("[dependencies]\n{}{}", on("dep", ""), on("extra", ""))));
    ws.write("base/src/lib.rs", "pub fn answer() -> u32 {\n    extra::more();\n    42\n}\n");
    assert!(ws.check_all());
    fails(&ws, "clippy base, app");

    // The same, and `lone` asks, which the change does reach.
    ws.reset();
    ws.write("base/Cargo.toml", &uses("base", "dep", "\"loud\", \"more\""));
    ws.write("base/src/lib.rs", "pub fn answer() -> u32 {\n    dep::more();\n    42\n}\n");
    ws.write("lone/Cargo.toml", &uses("lone", "dep", "\"more\""));
    ws.lock();
    ws.commit("lone asks");
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    assert!(ws.check_all());
    fails(&ws, "clippy base, app");

    // A test that fails only the first time.
    let ran = ws.root.join("ran");
    let racy = format!("#[test]\nfn racy() {{\n    assert!(std::fs::create_dir({:?}).is_err());\n}}\n", ran.to_str().unwrap());
    ws.write("base/src/lib.rs", &format!("pub fn answer() -> u32 {{\n    42\n}}\n\n{racy}"));
    fails(&ws, "test base");
    assert!(ran.is_dir());
}

#[test]
fn affected_downloads_what_the_change_replaced() {
    let ws = Ws::with_shared("shared-download");
    let on = |name: &str| format!("[dependencies]\nmid = {{ git = \"file://{}/{name}\" }}\n", ws.root.display());
    for name in ["old", "new"] {
        repository(&ws.root.join(name), "");
        publish(&ws.root.join(name), &package("mid", ""));
    }
    let lock = || {
        let mut cargo = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        cargo.arg("generate-lockfile").current_dir(&ws.dir).env("CARGO_HOME", ws.root.join("cargo-home"));
        assert!(cargo.status().unwrap().success());
    };
    ws.write("base/Cargo.toml", &package("base", &on("old")));
    lock();
    ws.commit("old");
    ws.write("base/Cargo.toml", &package("base", &on("new")));
    lock();

    let run = || {
        // As on a machine that never had the old one.
        fs::remove_dir_all(ws.root.join("cargo-home")).unwrap();
        let (code, err) = ws.affected_with(".", &["main"], &[("CARGO_NET_RETRY", "0")]);
        assert!(err.contains("offline, trying again with the network\n"), "{err}");
        (code, err)
    };
    let (code, err) = run();
    assert_eq!(code, Some(0), "{err}");
    // It has it now.
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(!err.contains("trying again"), "{err}");

    // The lockfile isn't in git, so the one there is lacks what the change dropped.
    ws.git(&["rm", "--quiet", "--cached", "Cargo.lock"]);
    ws.write(".gitignore", "Cargo.lock\n");
    ws.commit("no lock file");
    ws.write("base/Cargo.toml", &package("base", ""));
    let (code, err) = run();
    assert_eq!(code, Some(0), "{err}");

    ws.git(&["reset", "--quiet", "--hard", "HEAD~"]);
    ws.write("base/Cargo.toml", &package("base", &on("new")));
    fs::rename(ws.root.join("old"), ws.root.join("away")).unwrap();
    let (code, err) = run();
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("can't tell, the features before the change can't be read"), "{err}");
}

#[test]
fn affected_reads_the_old_features_with_all_that_is_above_the_repository() {
    // `lone` uses a crate outside the repository that takes its version from a workspace of its own.
    let ws = Ws::with_shared("shared-above");
    let other = |path: &str, text: &str| {
        let path = ws.root.join("other").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    other("Cargo.toml", "[workspace]\nmembers = [\"lib\"]\n\n[workspace.package]\nversion = \"0.0.0\"\n");
    other("lib/Cargo.toml", "[package]\nname = \"lib\"\nversion.workspace = true\nedition = \"2024\"\n");
    other("lib/src/lib.rs", "");
    let both = "[dependencies]\ndep = { path = \"../vendor/dep\" }\nlib = { path = \"../../other/lib\" }\n";
    ws.write("lone/Cargo.toml", &package("lone", both));
    ws.lock();
    ws.commit("outside");
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(err.contains("one-unit: features changed of dep, used by app, lone\n"), "{err}");

    // The repository is a part of a workspace around it.
    ws.reset();
    fs::remove_file(ws.dir.join("Cargo.lock")).unwrap();
    let root = fs::read_to_string(ws.dir.join("Cargo.toml")).unwrap();
    fs::remove_file(ws.dir.join("Cargo.toml")).unwrap();
    let root = ["base", "app", "lone", "third", "vendor"].iter().fold(root, |root, name| root.replace(name, &format!("ws/{name}")));
    fs::write(ws.root.join("Cargo.toml"), root.replace("exclude = [", "exclude = [\"other\", ")).unwrap();
    let mut cargo = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo.arg("generate-lockfile").current_dir(ws.dir.join("base")).env("CARGO_HOME", ws.root.join("cargo-home"));
    assert!(cargo.status().unwrap().success());
    ws.commit("a part");
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    let (code, err) = ws.affected_in("base", &["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(err.contains("one-unit: features changed of dep, used by app, lone\n"), "{err}");
}

#[test]
fn affected_reads_the_old_features_through_a_link_that_the_change_repoints() {
    use std::os::unix::fs::symlink;
    let ws = Ws::with_shared("shared-link");
    // What `linked` led to asked for the feature that `lone` relies on.
    for (dir, features) in [("one", "\"more\""), ("two", "")] {
        ws.write(&format!("vendor/{dir}/Cargo.toml"), &uses("linked", "dep", features).replace("../vendor", "../../vendor"));
        ws.write(&format!("vendor/{dir}/src/lib.rs"), "");
    }
    ws.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"base\", \"app\", \"lone\", \"third\", \"link/*\"]\nexclude = [\"vendor\"]\nresolver = \"3\"\n",
    );
    fs::create_dir(ws.dir.join("link")).unwrap();
    symlink("../vendor/one", ws.dir.join("link/linked")).unwrap();
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    ws.write("lone/src/lib.rs", "pub fn run() {\n    dep::more()\n}\n");
    ws.lock();
    ws.commit("a link");
    assert!(ws.check_all());

    fs::remove_file(ws.dir.join("link/linked")).unwrap();
    symlink("../vendor/two", ws.dir.join("link/linked")).unwrap();
    ws.write("third/Cargo.toml", &package("third", "[package.metadata.x]\ny = 1\n"));
    assert!(!ws.check_all());
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy app, base, linked, lone ("), "{err}");
}

#[test]
fn affected_lints_a_dependent_again_when_the_whole_workspace_gives_it_other_features() {
    let ws = Ws::with_shared("shared-again");
    let dep = fs::read_to_string(ws.dir.join("vendor/dep/src/lib.rs")).unwrap();
    ws.write("vendor/dep/src/lib.rs", &format!("{dep}#[cfg(any(feature = \"loud\", not(feature = \"more\")))]\npub fn either() {{}}\n"));
    ws.write("base/Cargo.toml", &uses("base", "dep", "\"loud\""));
    ws.write("lone/Cargo.toml", &uses("lone", "dep", "\"more\""));
    ws.write("lone/src/lib.rs", "");
    let both = "[dependencies]\nbase = { path = \"../base\" }\ndep = { path = \"../vendor/dep\" }\n";
    ws.write("app/Cargo.toml", &package("app", both));
    // `cargo test` doesn't build it.
    ws.write("app/benches/either.rs", "#[test]\nfn either() {\n    dep::either();\n}\n");
    ws.lock();
    ws.commit("either");
    // With `base`, `dep` has no feature. With `lone` it has `more`, and without `loud` that is one too many.
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy app, lone ("), "{err}");
}

#[test]
fn affected_keeps_the_features_for_build_scripts_apart() {
    let ws = Ws::with_shared("shared-host");
    let build = |features: &str| format!("[build-dependencies]\ndep = {{ path = \"../vendor/dep\", features = [{features}] }}\n");
    for name in ["base", "third"] {
        ws.write(&format!("{name}/build.rs"), "fn main() {}\n");
    }
    ws.write("third/Cargo.toml", &package("third", &build("")));
    ws.write("lone/src/lib.rs", "pub fn run() {\n    dep::more()\n}\n");
    ws.lock();
    ws.commit("a build script");
    assert!(ws.check_all());

    // `more` is now what the host's build has, and not the target's.
    ws.write("base/Cargo.toml", &package("base", &build("\"more\"")));
    assert!(!ws.check_all());
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy app, base, lone, third ("), "{err}");
}

#[test]
fn affected_never_writes_the_lockfile_that_the_workspace_had_before() {
    let ws = Ws::with_shared("shared-root");
    // This one doesn't know the variable that says where the lockfile is, as cargo before that setting.
    let old = ws.root.join("old-cargo");
    fs::write(&old, "#!/bin/sh\nunset CARGO_RESOLVER_LOCKFILE_PATH\nexec \"$REAL_CARGO\" \"$@\"\n").unwrap();
    fs::set_permissions(&old, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    // The old features can be read, unless it says why not.
    let cant_tell = |why: Option<&str>| {
        let env = [("CARGO", old.to_str().unwrap()), ("REAL_CARGO", &real)];
        let (code, err) = ws.affected_with("third", &["main"], &env);
        assert_eq!(code, Some(125), "{err}");
        assert!(last(&err).contains("third/Cargo.toml changed and no step covers it"), "{err}");
        assert!(last(&err).contains(why.unwrap_or_default()), "{err}");
        assert_eq!(last(&err).contains("the features before the change can't be read"), why.is_some(), "{err}");
    };
    // Below, the lockfile isn't up to date at the merge base, and the change gives `third` a workspace of its own.
    let own = package("third", "[workspace]\nmembers = [\"in\"]\n");
    let in_ws = "[workspace]\nmembers = [\"third\", \"third/in\"]\n";
    ws.write("third/in/Cargo.toml", &package("in", ""));
    ws.write("third/in/src/lib.rs", "");

    // It was a member of the workspace above it. A lockfile further up that leads nowhere doesn't matter.
    std::os::unix::fs::symlink("nowhere", ws.root.join("Cargo.lock")).unwrap();
    ws.write("Cargo.toml", in_ws);
    ws.commit("above");
    ws.write("third/Cargo.toml", &own);
    cant_tell(None);
    fs::remove_file(ws.root.join("Cargo.lock")).unwrap();

    // That one is above the repository.
    ws.reset();
    fs::rename(ws.dir.join("Cargo.lock"), ws.root.join("Cargo.lock")).unwrap();
    fs::remove_file(ws.dir.join("Cargo.toml")).unwrap();
    fs::write(ws.root.join("Cargo.toml"), in_ws.replace("third", "ws/third")).unwrap();
    ws.commit("above the repository");
    ws.write("third/Cargo.toml", &own);
    cant_tell(None);
    fs::remove_file(ws.root.join("Cargo.toml")).unwrap();

    // It named a directory that isn't above it.
    ws.reset();
    ws.write("beside/Cargo.toml", "[workspace]\nmembers = [\"../third\", \"../third/in\"]\n");
    fs::rename(ws.root.join("Cargo.lock"), ws.dir.join("beside/Cargo.lock")).unwrap();
    ws.write("third/Cargo.toml", &package("third", "").replace("edition", "workspace = \"../beside\"\nedition"));
    ws.commit("beside");
    ws.write("third/Cargo.toml", &own);
    cant_tell(Some("the workspace had its root somewhere else"));
}

#[test]
fn affected_writes_no_lockfile_where_the_root_was_a_link() {
    let ws = Ws::with_shared("shared-link");
    let root = "[workspace]\nmembers = [\"in\", \"../out\"]\nresolver = \"3\"\n";
    ws.write(".gitignore", "Cargo.lock\n");
    ws.write("out/Cargo.toml", &package("out", "").replace("edition", "workspace = \"../linked\"\nedition"));
    ws.write("out/src/lib.rs", "");
    for dir in ["real", "linked"] {
        ws.write(&format!("{dir}/Cargo.toml"), root);
        ws.write(&format!("{dir}/in/Cargo.toml"), &package("in", ""));
        ws.write(&format!("{dir}/in/src/lib.rs"), "");
    }
    fs::rename(ws.dir.join("linked"), ws.root.join("linked")).unwrap();
    std::os::unix::fs::symlink("real", ws.dir.join("linked")).unwrap();
    ws.commit("a link");
    fs::remove_file(ws.dir.join("linked")).unwrap();
    fs::rename(ws.root.join("linked"), ws.dir.join("linked")).unwrap();
    let (code, err) = ws.affected_in("linked", &["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("linked was no directory"), "{err}");
}

#[test]
fn affected_never_writes_the_lockfile_that_the_configuration_names() {
    let ws = Ws::with_shared("shared-config");
    ws.write(".cargo/config.toml", "[resolver]\nlockfile-path = \"locks/Cargo.lock\"\n");
    fs::create_dir(ws.dir.join("locks")).unwrap();
    fs::copy(ws.dir.join("Cargo.lock"), ws.dir.join("locks/Cargo.lock")).unwrap();
    ws.write("third/Cargo.toml", &uses("third", "extra", ""));
    ws.commit("two lockfiles");
    // With `extra` at the merge base, both are out of date there.
    ws.write("third/Cargo.toml", &package("third", ""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");

    ws.reset();
    fs::remove_file(ws.dir.join("Cargo.lock")).unwrap();
    ws.affected(&["main"]);
    ws.commit("only that one");
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("cargo keeps the lockfile somewhere else than "), "{err}");
}

#[test]
fn affected_removes_the_copy_of_an_interrupted_run_and_no_other() {
    let ws = Ws::with_shared("shared-left");
    let temp = ws.root.join("temp");
    let [left, going, pipe] = ["left", "going", "pipe"].map(|name| temp.join(format!("one-unit-before-{name}")));
    for dir in [&left, &going] {
        fs::create_dir_all(dir.join("disk")).unwrap();
        fs::write(dir.join("lock"), "").unwrap();
        std::os::unix::fs::symlink(ws.dir.join("lone"), dir.join("disk/lone")).unwrap();
    }
    // Opening this waits forever.
    fs::create_dir(&pipe).unwrap();
    assert!(Command::new("mkfifo").arg(pipe.join("lock")).status().unwrap().success());
    let lock = fs::File::open(going.join("lock")).unwrap();
    lock.lock().unwrap();
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    let (code, err) = ws.affected_with(".", &["main"], &[("TMPDIR", temp.to_str().unwrap())]);
    assert_eq!(code, Some(0), "{err}");
    let mut kept: Vec<_> = fs::read_dir(&temp).unwrap().map(|e| e.unwrap().path()).collect();
    kept.sort();
    assert_eq!(kept, [going, pipe]);
    assert!(ws.dir.join("lone/Cargo.toml").is_file());
}

#[test]
fn affected_marks_every_member_in_a_reported_directory() {
    let ws = Ws::new("embedded");
    // Git prints an untracked repository as one path, `inner/`.
    ws.write("Cargo.toml", "[workspace]\nmembers = [\"base\", \"app\", \"lone\", \"inner/[a-z]*\"]\nresolver = \"3\"\n");
    ws.commit("members");
    ws.git(&["init", "--quiet", "inner"]);
    ws.write("inner/deep/Cargo.toml", "[package]\nname = \"deep\"\nversion = \"0.0.0\"\nedition = \"2024\"\n");
    ws.write("inner/deep/src/lib.rs", "");
    ws.lock();
    ws.git(&["add", "Cargo.lock"]);
    ws.git(&["commit", "--quiet", "--message", "lock"]);
    ws.write("lone/src/lib.rs", "// x\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test deep, lone ("), "{err}");

    ws.write("inner/deep/src/lib.rs", "pub fn f( {");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy deep, lone ("), "{err}");
}

#[test]
fn affected_lints_a_crate_that_was_built_before_without_being_named() {
    let ws = Ws::new("cached-lint");
    // Only its tests use `spare`, so only the plain library warns.
    ws.write(
        "base/src/lib.rs",
        "pub fn answer() -> u32 {\n    42\n}\n\nfn spare() -> u32 {\n    1\n}\n\n#[test]\nfn uses() {\n    assert_eq!(spare(), 1);\n}\n",
    );
    ws.git(&["checkout", "--quiet", "-b", "feature"]);
    ws.commit("a warning");
    ws.write("app/src/lib.rs", "pub fn run() -> u32 {\n    base::answer() + 1\n}\n");
    ws.affected(&["HEAD"]);
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy app, base ("), "{err}");
}

#[test]
fn affected_wont_pass_a_crate_cargo_did_not_load() {
    let ws = Ws::new("unloaded");
    ws.write("lone/fuzz/Cargo.toml", "[package]\nname = \"fuzz\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n");
    ws.write("lone/fuzz/src/lib.rs", "");
    ws.commit("fuzz");
    ws.write("lone/fuzz/src/lib.rs", "pub fn f( {");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("lone/fuzz/src/lib.rs") && last(&err).contains("clippy and test lone"), "{err}");
    assert_eq!(ws.affected(&["main", "--ignore", "lone/fuzz"]).0, Some(0));

    // A deleted one was a crate too.
    fs::remove_dir_all(ws.dir.join("lone/fuzz")).unwrap();
    assert_eq!(ws.affected(&["main"]).0, Some(125));
}

#[test]
fn affected_cant_tell_when_cargo_did_not_get_to_answer() {
    let ws = Ws::new("no-answer");
    let fake = ws.root.join("cargo");
    fs::write(
        &fake,
        "#!/bin/sh\ncase \"$FAKE:$1\" in\n  missing:clippy) echo \"error: 'cargo-clippy' is not installed\" >&2; exit 1;;\n  killed:test) kill -9 $$;;\n  inner-killed:clippy) exit 255;;\nesac\nexec \"$REAL_CARGO\" \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let fake = fake.to_str().unwrap();
    ws.write("lone/src/lib.rs", "// x\n");

    for (mode, says) in [("missing", "clippy isn't installed"), ("killed", "killed (test)"), ("inner-killed", "killed (clippy)")] {
        let (code, err) = ws.affected_with(".", &["main"], &[("CARGO", fake), ("REAL_CARGO", &real), ("FAKE", mode)]);
        assert_eq!(code, Some(125), "{mode}: {err}");
        assert!(last(&err).contains(says), "{mode}: {err}");
    }
    // The same fake cargo, doing nothing wrong.
    let (code, err) = ws.affected_with(".", &["main"], &[("CARGO", fake), ("REAL_CARGO", &real), ("FAKE", "")]);
    assert_eq!(code, Some(0), "{err}");

    // A graph that doesn't resolve is not a failing crate.
    ws.write(
        "lone/Cargo.toml",
        "[package]\nname = \"lone\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\nno-such-crate-anywhere = \"1\"\n",
    );
    let (code, err) = ws.affected_with(".", &["main"], &[("CARGO_NET_OFFLINE", "true")]);
    assert_eq!(code, Some(125), "{err}");
}

#[test]
fn affected_runs_the_tests_a_filterset_matches_under_nextest() {
    let ws = Ws::new("filterset");
    let lib = "pub fn answer() -> u32 {\n    43\n}\n\n#[test]\nfn adds() {\n    assert_eq!(2 + 2, 4);\n}\n\n#[test]\nfn breaks() {\n    panic!()\n}\n";
    ws.write("base/src/lib.rs", lib);
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");

    let (code, err) = ws.affected(&["main", "--filterset", "not test(breaks)"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        last(&err).starts_with("one-unit: passed: affected main --filterset 'not test(breaks)': clippy and test base; clippy app ("),
        "{err}"
    );
    let (code, err) = ws.affected(&["main", "--filterset", "test(breaks)"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main --filterset 'test(breaks)': test base"), "{err}");
    let (code, err) = ws.affected(&["main", "--filterset", "test(no_such_test)"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).ends_with("can't tell, the filterset matches no test"), "{err}");
    // Neither an empty one, nor one that isn't a filterset, is a pass.
    assert_eq!(ws.affected(&["main", "--filterset", ""]).0, Some(2));
    // One that nextest rejects (exit 94) says nothing of this commit: a syntax error, or a binary that it doesn't have yet.
    for expr in ["test(", "binary(nonesuch) | test(adds)"] {
        let (code, err) = ws.affected(&["main", "--filterset", expr]);
        assert_eq!(code, Some(125), "{expr}: {err}");
        assert!(last(&err).ends_with("can't tell, nextest rejects the filterset"), "{expr}: {err}");
    }
}

#[test]
fn affected_cant_tell_when_the_changed_crate_alone_has_no_test_the_filterset_matches() {
    let ws = Ws::new("filterset-no-tests");
    ws.write("lone/src/lib.rs", "// x\n");
    let (code, err) = ws.affected(&["main", "--filterset", "test(adds)"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).ends_with("can't tell, the filterset matches no test"), "{err}");
    // Not so beside a crate that has one: the flag counts the whole run.
    ws.write("base/src/lib.rs", "pub fn answer() -> u32 {\n    43\n}\n\n#[test]\nfn adds() {}\n");
    let (code, err) = ws.affected(&["main", "--filterset", "test(adds)"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).contains("clippy and test base, lone"), "{err}");
}

/// A cargo that records every `test` and `nextest` call, one line each, in `calls`.
fn recording_cargo(ws: &Ws) -> (String, PathBuf, String) {
    let (fake, calls) = (ws.root.join("cargo"), ws.root.join("calls"));
    fs::write(&fake, "#!/bin/sh\ncase \"$1\" in test|nextest) echo \"$*\" >> \"$CALLS\";; esac\nexec \"$REAL_CARGO\" \"$@\"\n").unwrap();
    fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    (fake.to_str().unwrap().to_owned(), calls, real)
}

#[test]
fn affected_quotes_the_filterset_in_the_answer_for_a_shell() {
    let ws = Ws::new("filterset-quote");
    ws.write("base/src/lib.rs", "pub fn answer() -> u32 {\n    43\n}\n\n#[test]\nfn adds() {}\n");
    let (code, err) = ws.affected(&["main", "--filterset", "test(/it's|adds/)"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with(r"one-unit: passed: affected main --filterset 'test(/it'\''s|adds/)': clippy and test base"), "{err}");
}

#[test]
fn affected_runs_the_filterset_again_for_changed_features_and_after_the_no_run_build() {
    // The tests of `app` and `lone` go by features that `base` loses.
    let mut ws = Ws::with_shared("filterset-features");
    ws.untouched = false;
    let (fake, calls, real) = recording_cargo(&ws);
    let run = |ws: &Ws, args: &[&str]| {
        fs::write(&calls, "").unwrap();
        let env = [("CARGO", fake.as_str()), ("REAL_CARGO", &real), ("CALLS", calls.to_str().unwrap())];
        let (code, err) = ws.affected_with(".", args, &env);
        (code, err, fs::read_to_string(&calls).unwrap())
    };
    ws.write("base/Cargo.toml", &uses("base", "dep", ""));
    let (code, err, calls) = run(&ws, &["main", "--filterset", "test(adds) | test(quiet)"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).contains("for changed features clippy and test app, lone ("), "{err}");
    let nextest: Vec<_> = calls.lines().filter(|l| l.starts_with("nextest run ")).collect();
    assert_eq!(nextest.len(), 2, "{calls}");
    assert!(nextest[0].contains("-p path+file") && nextest[0].contains("base"), "{calls}");
    assert!(nextest.iter().all(|l| l.ends_with("--no-tests=fail -E test(adds) | test(quiet)")), "{calls}");
    assert!(nextest[1].contains("app") && nextest[1].contains("lone"), "{calls}");
    assert!(!calls.lines().any(|l| l.starts_with("test ")), "{calls}");

    // A dependent that turns on a feature of the changed crate: clippy sees it, and the tests are built the way nextest does,
    // with `cargo test --no-run`, before nextest runs them.
    ws.reset();
    ws.write("base/Cargo.toml", &package("base", "[features]\nextra = []\n"));
    ws.write("app/Cargo.toml", &package("app", "[dependencies]\nbase = { path = \"../base\", features = [\"extra\"] }\n"));
    ws.lock();
    ws.commit("feature");
    ws.write("base/src/lib.rs", "pub fn answer() -> u32 {\n    43\n}\n\n#[test]\nfn adds() {}\n");
    let (code, err, calls) = run(&ws, &["main", "--filterset", "test(adds)"]);
    assert_eq!(code, Some(0), "{err}");
    let lines: Vec<_> = calls.lines().collect();
    assert_eq!(lines.len(), 2, "{calls}");
    assert!(lines[0].starts_with("test --no-fail-fast -p ") && lines[0].contains(" --no-run "), "{calls}");
    assert!(!lines[0].contains("-E"), "{calls}");
    assert!(lines[1].starts_with("nextest run --no-fail-fast -p ") && lines[1].ends_with("--no-tests=fail -E test(adds)"), "{calls}");
}

#[test]
fn affected_passes_the_filterset_after_the_crates_and_nothing_without_it() {
    let ws = Ws::new("filterset-args");
    let (fake, calls) = (ws.root.join("cargo"), ws.root.join("calls"));
    fs::write(
        &fake,
        "#!/bin/sh
case \"$1\" in test|nextest) echo \"$*\" >> \"$CALLS\";; esac
[ \"$FAKE:$1\" = missing:nextest ] && { echo \"error: no such command: nextest\" >&2; exit 101; }
exec \"$REAL_CARGO\" \"$@\"
",
    )
    .unwrap();
    fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let run = |args: &[&str], mode: &str| {
        fs::write(&calls, "").unwrap();
        let env = [("CARGO", fake.to_str().unwrap()), ("REAL_CARGO", &real), ("CALLS", calls.to_str().unwrap()), ("FAKE", mode)];
        let (code, err) = ws.affected_with(".", args, &env);
        (code, err, fs::read_to_string(&calls).unwrap())
    };
    ws.write("lone/src/lib.rs", "#[test]\nfn works() {}\n");
    let id = |calls: &str| calls.split_whitespace().find(|word| word.contains("lone")).map(str::to_owned).unwrap();

    let (code, err, calls) = run(&["main"], "");
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(calls, format!("test --no-fail-fast -p {}\n", id(&calls)));

    let (code, err, calls) = run(&["main", "--all-features", "--filterset", "test(works)"], "");
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(calls, format!("nextest run --no-fail-fast --all-features -p {} --no-tests=fail -E test(works)\n", id(&calls)));

    let (code, err, _) = run(&["main", "--filterset", "test(works)"], "missing");
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).ends_with("can't tell, cargo-nextest isn't installed"), "{err}");
}

#[test]
fn affected_tells_a_crate_from_another_of_its_name() {
    let ws = Ws::new("same-name");
    let manifest = |version: &str| format!("[package]\nname = \"base\"\nversion = \"{version}\"\nedition = \"2024\"\n");
    ws.write("Cargo.toml", "[workspace]\nmembers = [\"base\", \"app\", \"lone\"]\nexclude = [\"old\"]\nresolver = \"3\"\n");
    ws.write("old/Cargo.toml", &manifest("0.0.1"));
    ws.write("old/src/lib.rs", "");
    ws.write("base/Cargo.toml", &format!("{}\n[dev-dependencies]\nold = {{ package = \"base\", path = \"../old\" }}\n", manifest("0.0.0")));
    ws.lock();
    ws.commit("old");
    ws.write("base/src/lib.rs", &LIB_TESTED.replace("2 + 2, 4", "3 + 3, 6"));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test base; clippy app ("), "{err}");
}

impl Ws {
    /// `lone` has a file that is never compiled, one behind a feature that is off, and one that no `mod` names.
    fn with_unread(name: &str) -> Self {
        let ws = Self::new(name);
        ws.write("lone/Cargo.toml", "[package]\nname = \"lone\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[features]\nextra = []\n");
        ws.write("lone/src/lib.rs", "#[cfg(any())]\nmod off;\n#[cfg(feature = \"extra\")]\nmod extra;\n");
        for file in ["off", "extra", "stray"] {
            ws.write(&format!("lone/src/{file}.rs"), "");
        }
        ws.lock();
        ws.commit("unread");
        ws
    }
}

#[test]
fn affected_wont_pass_a_changed_file_behind_a_cfg() {
    let ws = Ws::with_unread("unread-cfg");
    ws.write("lone/src/off.rs", "// x\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(
        last(&err).starts_with("one-unit: can't tell, lone/src/off.rs changed and nothing compiled it (try --all-features) ("),
        "{err}"
    );
    let (code, err) = ws.affected(&["main", "--all-features"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).starts_with("one-unit: can't tell, lone/src/off.rs changed and nothing compiled it (affected"), "{err}");

    ws.write("lone/src/lib.rs", "mod off;\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
}

#[test]
fn affected_wont_pass_a_changed_file_behind_a_feature_that_is_off() {
    let ws = Ws::with_unread("unread-feature");
    ws.write("lone/src/extra.rs", "// x\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("lone/src/extra.rs changed and nothing compiled it (try --all-features)"), "{err}");
    let (code, err) = ws.affected(&["main", "--all-features"]);
    assert_eq!(code, Some(0), "{err}");
}

#[test]
fn affected_wont_pass_a_changed_file_only_a_dependent_turns_on() {
    let ws = Ws::new("untested");
    ws.write(
        "base/Cargo.toml",
        "[package]\nname = \"base\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[features]\npg = []\n\n\
         [[bin]]\nname = \"tool\"\npath = \"src/tool.rs\"\ntest = false\n",
    );
    ws.write("base/src/lib.rs", "#[cfg(feature = \"pg\")]\nmod pg;\npub fn answer() -> u32 {\n    42\n}\n");
    ws.write("base/src/pg.rs", "");
    // It has no tests, so that it compiles the file too says nothing about the library's tests.
    ws.write("base/src/tool.rs", "#[cfg(feature = \"pg\")]\nmod pg;\nfn main() {}\n");
    ws.write("base/benches/speed.rs", "fn main() {}\n");
    ws.write("base/examples/my-ex.rs", "fn main() {}\n");
    ws.write(
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\n\
         base = { path = \"../base\", features = [\"pg\"] }\n",
    );
    ws.lock();
    ws.commit("pg");

    // Clippy compiles it for `app`; the tests of `base` run without it.
    ws.write("base/src/pg.rs", "#[test]\nfn breaks() {\n    panic!()\n}\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).starts_with("one-unit: can't tell, base/src/pg.rs changed and the tests ran without it"), "{err}");
    let (code, err) = ws.affected(&["main", "--all-features"]);
    assert_eq!(code, Some(1), "{err}");

    // What the tests do compile passes, and so do targets without tests.
    ws.reset();
    ws.write("base/src/lib.rs", "#[cfg(feature = \"pg\")]\nmod pg;\npub fn answer() -> u32 {\n    43\n}\n");
    ws.write("base/benches/speed.rs", "fn main() {}\n// x\n");
    ws.write("base/examples/my-ex.rs", "fn main() {}\n// x\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");

    // Tests that don't build are a failure of that step.
    ws.write(
        "base/src/lib.rs",
        "#[cfg(feature = \"pg\")]\nmod pg;\npub fn answer() -> u32 {\n    43\n}\n#[cfg(not(feature = \"pg\"))]\ncompile_error!(\"pg\");\n",
    );
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: test base ("), "{err}");
}

#[test]
fn affected_wont_pass_a_changed_file_no_mod_names() {
    let ws = Ws::with_unread("unread-stray");
    ws.write("lone/src/stray.rs", "// x\n");
    ws.write("lone/src/new.rs", "");
    ws.write("docs/guide.md", "new\n");
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    let says =
        "can't tell, docs/guide.md changed and no step covers it; lone/src/new.rs, lone/src/stray.rs changed and nothing compiled it";
    assert!(last(&err).contains(says), "{err}");

    // `--ignore` applies, and only to the files it names.
    let ignored = ["main", "--ignore", "docs", "--ignore", "lone/src/stray.rs"];
    let (code, err) = ws.affected(&ignored);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).starts_with("one-unit: can't tell, lone/src/new.rs changed and nothing compiled it"), "{err}");
    let (code, err) = ws.affected(&[&ignored[..], &["--ignore", "lone/src/new.rs"]].concat());
    assert_eq!(code, Some(0), "{err}");

    // A step that fails is still a failure, and a file that is gone has nothing left to compile.
    ws.write("lone/src/lib.rs", "#[test]\nfn breaks() {\n    panic!()\n}\n");
    assert_eq!(ws.affected(&["main"]).0, Some(1));
    ws.reset();
    fs::remove_file(ws.dir.join("lone/src/stray.rs")).unwrap();
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(0), "{err}");
}

#[test]
fn affected_finds_every_source_file_a_target_compiled() {
    // The workspace is `rust/`, and cargo runs rustc elsewhere for `peer`, a member outside it.
    let ws = Ws::below("read", "rust");
    ws.write("Cargo.toml", "[workspace]\nmembers = [\"base\", \"app\", \"lone\", \"../peer\"]\nresolver = \"3\"\n");
    ws.write("/peer/Cargo.toml", "[package]\nname = \"peer\"\nversion = \"0.0.0\"\nedition = \"2024\"\nworkspace = \"../rust\"\n");
    let files = [
        ("/peer/src/lib.rs", "mod deep;\n"),
        ("/peer/src/deep.rs", ""),
        ("lone/build.rs", "mod build_help;\n\nfn main() {}\n"),
        ("lone/build_help.rs", ""),
        ("lone/src/lib.rs", "#[path = \"../shared/with space.rs\"]\nmod shared;\nmod link;\n"),
        ("lone/shared/with space.rs", ""),
        ("lone/shared/linked.rs", ""),
        ("lone/src/main.rs", "fn main() {}\n"),
        ("lone/tests/it.rs", "mod common;\n"),
        ("lone/tests/common/mod.rs", ""),
        ("lone/examples/ex.rs", "fn main() {}\n"),
        ("lone/benches/speed.rs", "fn main() {}\n"),
    ];
    for (file, text) in files {
        ws.write(file, text);
    }
    std::os::unix::fs::symlink("../shared/linked.rs", ws.dir.join("rust/lone/src/link.rs")).unwrap();
    ws.lock();
    ws.commit("every kind of target");
    for (file, text) in files {
        ws.write(file, &format!("{text}// x\n"));
    }
    // The second time there is nothing to build.
    for _ in 0..2 {
        let (code, err) = ws.affected_in("rust", &["main"]);
        assert_eq!(code, Some(0), "{err}");
        assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test lone, peer ("), "{err}");
    }
}

/// A test that leaves the tree dirty: a tracked file that the next commit changes, and a new one.
const WORKS: &str = r#"
#[test]
fn works() {
    assert!(["GIT_DIR", "GIT_INDEX_FILE"].iter().all(|var| std::env::var_os(var).is_none()));
    assert!(!std::path::Path::new("made").exists());
    std::fs::write("made", "").unwrap();
    std::fs::write("src/lib.rs", "changed by the test").unwrap();
}
"#;
const BREAKS: &str = "#[test]\nfn works() {\n    panic!(\"it broke\");\n}\n";
const NO_TEST: &str = "";
const UNBUILT: &str = "pub fn f( {";

impl Ws {
    /// A branch `name` from the first commit, with one commit for each: its subject, and `base/src/lib.rs`.
    fn branch(&self, name: &str, commits: &[(&str, &str)]) {
        self.git(&["checkout", "--quiet", "-B", name, "first"]);
        for (subject, lib) in commits {
            self.write("base/src/lib.rs", &format!("// {subject}\n{lib}"));
            self.commit(subject);
        }
    }

    fn range(&self, range: &str) -> (Option<i32>, String) {
        self.range_with(".", &["base", "works", "--range", range], &[])
    }

    fn range_with(&self, cwd: &str, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String) {
        self.one_unit(cwd, &[&["test"], args].concat(), &[&[("TMPDIR", self.tmp().to_str().unwrap())], env].concat())
    }

    /// A `TMPDIR` of its own, behind a symlink as it is on macOS.
    fn tmp(&self) -> PathBuf {
        let (real, link) = (self.root.join("real-tmp"), self.root.join("tmp"));
        if !link.exists() {
            fs::create_dir_all(&real).unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
        }
        link
    }

    /// Where the runs so far had their worktree: each left its lock file beside it.
    fn worktrees(&self) -> Vec<PathBuf> {
        let files = fs::read_dir(self.tmp().canonicalize().unwrap()).unwrap().map(|entry| entry.unwrap().path());
        files.filter(|path| path.extension().is_some_and(|e| e == "lock")).map(|path| path.with_extension("")).collect()
    }

    fn short(&self, rev: &str) -> String {
        self.git(&["rev-parse", "--short", rev]).trim().to_owned()
    }

    /// What `--range` has to leave as it was.
    fn state(&self) -> String {
        [
            &["rev-parse", "HEAD"][..],
            &["symbolic-ref", "HEAD"],
            &["ls-files", "--stage"],
            &["status", "--porcelain"],
            &["diff"],
            &["worktree", "list", "--porcelain"],
        ]
        .map(|args| self.git(args))
        .concat()
    }
}

/// Each commit's line, as its subject and its verdict.
fn walked(stderr: &str) -> Vec<(&str, &str)> {
    let lines = stderr.lines().filter_map(|l| l.strip_prefix("one-unit: ")?.split_once(" s) "));
    lines.map(|(says, subject)| (subject, says.split_once(' ').unwrap().1.split(" (").next().unwrap())).collect()
}

#[test]
fn range_names_the_first_commit_that_fails() {
    let ws = Ws::new("range-fails");
    ws.git(&["tag", "first"]);
    let pass = "passed";

    ws.branch("broken", &[("one", WORKS), ("two", WORKS), ("three", BREAKS), ("four", WORKS)]);
    let (code, err) = ws.range("broken~3..broken");
    assert_eq!(code, Some(1), "{err}");
    assert_eq!(walked(&err), [("one", pass), ("two", pass), ("three", "FAILED")], "{err}");
    let (bad, good) = (ws.short("broken~1"), ws.short("broken~2"));
    assert!(last(&err).starts_with(&format!("one-unit: FAILED: base works: first at {bad}, passed at {good} (")), "{err}");
    assert_eq!(err.matches("Compiling").count(), 1, "only the output of the commit that fails: {err}");

    // Up to HEAD, which is past a commit that doesn't build.
    ws.branch("gap", &[("one", WORKS), ("two", UNBUILT), ("three", BREAKS)]);
    let (code, err) = ws.range("gap~2..");
    assert_eq!(code, Some(1), "{err}");
    let unbuilt = "can't tell, the test didn't build or its target doesn't exist";
    assert_eq!(walked(&err), [("one", pass), ("two", unbuilt), ("three", "FAILED")], "{err}");
    let says = format!("first at {}, last passed at {}; 1 between can't tell", ws.short("gap"), ws.short("gap~2"));
    assert!(last(&err).contains(&says), "{err}");

    ws.branch("new", &[("one", NO_TEST), ("two", BREAKS)]);
    let (code, err) = ws.range("new~1..new");
    assert_eq!(code, Some(1), "{err}");
    assert_eq!(walked(&err), [("one", "can't tell, no test has that exact name"), ("two", "FAILED")], "{err}");
    let says = format!("first at {}, and the test is new there: {} doesn't have it", ws.short("new"), ws.short("new~1"));
    assert!(last(&err).contains(&says), "{err}");
}

#[test]
fn range_without_a_failure_passes_only_with_an_answer_at_the_end() {
    let ws = Ws::new("range-passes");
    ws.git(&["tag", "first"]);

    ws.branch("fine", &[("one", WORKS), ("two", WORKS)]);
    let (code, err) = ws.range("fine~1..fine");
    assert_eq!(code, Some(0), "{err}");
    assert!(last(&err).starts_with("one-unit: passed: base works: at every commit up to "), "{err}");
    assert!(!err.contains("Compiling"), "{err}");

    ws.branch("gone", &[("one", WORKS), ("two", NO_TEST)]);
    let (code, err) = ws.range("gone~1..gone");
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("has no answer at"), "{err}");

    ws.branch("old", &[("one", BREAKS), ("two", WORKS)]);
    let (code, err) = ws.range("old~1..old");
    assert_eq!(code, Some(125), "{err}");
    assert_eq!(walked(&err), [("one", "FAILED")], "{err}");
    assert!(last(&err).contains(&format!("already fails at {}", ws.short("old~1"))), "{err}");

    // Nobody reads it, as after `2>&1 | head -1`.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let tmp = ws.tmp();
    let mut cmd = ws.command(".", &["test", "base", "works", "--range", "old~1..old"], &[("TMPDIR", tmp.to_str().unwrap())]);
    assert_eq!(cmd.stderr(writer).status().unwrap().code(), Some(125));
}

#[test]
fn range_walks_first_parents_from_where_it_was_started() {
    let ws = Ws::new("range-merge");
    ws.git(&["tag", "first"]);
    ws.branch("side", &[("on side", BREAKS)]);
    ws.branch("trunk", &[("one", WORKS)]);
    ws.write("lone/inner/new.txt", "");
    ws.commit("two");
    ws.git(&["merge", "--quiet", "--strategy=ours", "--message", "merge", "side"]);

    // Cargo looks for the workspace from there up.
    let (code, err) = ws.range_with("lone/inner", &["base", "works", "--range", "trunk~2..trunk"], &[]);
    assert_eq!(code, Some(0), "{err}");
    let missing = "can't tell, it doesn't have this directory";
    assert_eq!(walked(&err), [("one", missing), ("two", "passed"), ("merge", "passed")], "{err}");
    assert!(last(&err).contains("no commit before it fails; 1 can't tell"), "{err}");

    // An ancestor, but what comes after it in the list isn't what followed it.
    let (code, err) = ws.range("side..trunk");
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("side isn't a first-parent ancestor of trunk"), "{err}");
}

#[test]
fn range_cant_tell_without_a_range() {
    let ws = Ws::new("range-unknown");
    ws.git(&["tag", "first"]);
    ws.branch("other", &[("other", WORKS)]);
    ws.branch("fine", &[("one", WORKS), ("two", WORKS)]);
    for (range, code, says) in [
        ("no-such..fine", 125, "no such commit: no-such"),
        ("fine~1..no-such", 125, "no such commit: no-such"),
        ("other..fine", 125, "other isn't a first-parent ancestor of fine"),
        ("fine..fine~1", 125, "fine isn't a first-parent ancestor of fine~1"),
        ("fine..", 125, "fine and HEAD are the same commit"),
        ("fine~1...fine", 2, ""),
        ("..fine", 2, ""),
        ("fine", 2, ""),
        ("fine~1..--all", 2, ""),
    ] {
        let (got, err) = ws.range(range);
        assert_eq!(got, Some(code), "{range}: {err}");
        assert!(err.contains(says), "{range}: {err}");
        assert_eq!(walked(&err), [], "{range}: {err}");
    }

    // These would lead every commit to the same tree.
    for flag in [&["--manifest-path", "Cargo.toml"][..], &["--manifest-path=/x/Cargo.toml"], &["--target-dir", "x"], &["--target-dir=x"]] {
        let (code, err) = ws.range_with(".", &[&["base", "works", "--range", "fine~1..fine", "--"], flag].concat(), &[]);
        assert_eq!(code, Some(2), "{flag:?}: {err}");
        assert!(err.contains("start one-unit in the directory you want"), "{flag:?}: {err}");
    }
    let (code, err) = ws.range_with(".", &["no-such-crate", "works", "--", "--manifest-path", "Cargo.toml"], &[]);
    assert_eq!(code, Some(125), "without --range it's cargo's: {err}");
}

#[test]
fn range_leaves_the_checkout_as_it_was() {
    let ws = Ws::new("range-unchanged");
    ws.git(&["tag", "first"]);
    ws.branch("broken", &[("one", WORKS), ("two", WORKS), ("three", BREAKS)]);
    let hook = ws.dir.join(".git/hooks/post-checkout");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\n: > \"$HOOKED\"\n").unwrap();
    fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let hooked = ws.root.join("hooked");

    ws.write("app/src/lib.rs", "// staged\n");
    ws.git(&["add", "app"]);
    ws.write("base/src/lib.rs", "// unstaged\n");
    ws.write("lone/new.txt", "untracked\n");
    let before = ws.state();
    // As in a hook, where git names the repository and the index in the environment.
    let (git, index) = (ws.dir.join(".git"), ws.dir.join(".git/index"));
    let in_hook = [("GIT_DIR", git.to_str().unwrap()), ("GIT_INDEX_FILE", index.to_str().unwrap())];
    for (range, want, env) in [("broken~2..broken", 1, &in_hook[..]), ("broken~2..broken~1", 0, &[])] {
        let env = [&[("HOOKED", hooked.to_str().unwrap())], env].concat();
        let (code, err) = ws.range_with(".", &["base", "works", "--range", range], &env);
        assert_eq!(code, Some(want), "{err}");
        assert_eq!(ws.state(), before, "{range}");
    }
    assert!(!hooked.exists(), "the user's hook ran");
    assert!(ws.target.join("one-unit-range/debug").exists());
    assert!(!ws.target.join("debug").exists(), "it built into the checkout's own folder");
}

#[test]
fn range_builds_every_commit_from_its_own_files() {
    let ws = Ws::new("range-stale");
    ws.git(&["tag", "first"]);

    // In both, no file that cargo looks at is newer in the culprit.
    let lists = "#[test]\nfn works() {\n    assert_eq!(env!(\"COUNT\"), \"2\");\n}\n";
    ws.git(&["checkout", "--quiet", "-B", "list"]);
    let script = "fn main() {\n    println!(\"cargo::rustc-env=COUNT={}\", std::fs::read_dir(\"list\").unwrap().count());\n}\n";
    ws.write("base/build.rs", script);
    ws.write("base/list/a", "");
    ws.write("base/list/b", "");
    ws.write("base/src/lib.rs", lists);
    ws.commit("good");
    fs::remove_file(ws.dir.join("base/list/b")).unwrap();
    ws.commit("culprit");
    ws.write("base/src/lib.rs", &format!("// x\n{lists}"));
    ws.commit("innocent");

    let links = "mod imp;\n\n#[test]\nfn works() {\n    assert_eq!(imp::N, 1);\n}\n";
    let link = ws.dir.join("base/src/imp.rs");
    ws.git(&["checkout", "--quiet", "-B", "link", "first"]);
    ws.write("base/src/one.rs", "pub const N: u32 = 1;\n");
    ws.write("base/src/two.rs", "pub const N: u32 = 2;\n");
    std::os::unix::fs::symlink("one.rs", &link).unwrap();
    ws.write("base/src/lib.rs", links);
    ws.commit("good");
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink("two.rs", &link).unwrap();
    ws.commit("culprit");
    ws.write("base/src/lib.rs", &format!("// x\n{links}"));
    ws.commit("innocent");

    for range in ["list~2..list", "link~2..link~1"] {
        let (code, err) = ws.range(range);
        assert_eq!(walked(&err), [("good", "passed"), ("culprit", "FAILED")], "{range}: {err}");
        assert_eq!(code, Some(1), "{range}: {err}");
    }
}

#[test]
fn range_keeps_nothing_a_test_left() {
    let ws = Ws::new("range-fresh");
    // After it, git in the worktree would act on the repository above it, or on the one it names.
    let it = r#"
#[test]
fn works() {
    std::fs::create_dir(concat!(env!("CARGO_TARGET_TMPDIR"), "/made")).unwrap();
    std::fs::remove_file("../.git").unwrap();
    if let Ok(git) = std::env::var("LEADS_TO") {
        std::fs::write("../.git", format!("gitdir: {git}\n")).unwrap();
    }
}
"#;
    ws.write("base/tests/it.rs", it);
    ws.commit("one");
    ws.write("README.md", "x\n");
    ws.commit("two");
    ws.write("app/src/lib.rs", "// staged\n");
    ws.git(&["add", "app"]);
    ws.write("lone/new.txt", "untracked\n");
    let before = ws.state();

    let rustc = Command::new("rustc").arg("-vV").output().expect("run rustc");
    let version = String::from_utf8(rustc.stdout).unwrap();
    let host = version.lines().find_map(|l| l.strip_prefix("host: ")).unwrap();
    let (git, elsewhere) = (ws.dir.join(".git"), ws.root.join("elsewhere"));
    // In the checkout, where `.gitignore` hides it.
    let tmp = ws.dir.join("tmp.log");
    fs::create_dir(&tmp).unwrap();
    let args = ["base::it", "works", "--range", "main~1..main", "--"];
    let tmp = ("TMPDIR", tmp.to_str().unwrap());
    let other = [tmp, ("LEADS_TO", git.to_str().unwrap()), ("CARGO_BUILD_BUILD_DIR", elsewhere.to_str().unwrap())];
    // With a target, cargo has the test's directory in another place.
    for (target, env) in [(&[][..], &[tmp][..]), (&["--target", host], &other)] {
        let (code, err) = ws.range_with(".", &[&args, target].concat(), env);
        assert_eq!(code, Some(0), "{target:?}: {err}");
        assert_eq!(ws.state(), before, "{target:?}");
    }
    assert!(!elsewhere.exists(), "it built into the user's build folder");
}

#[test]
fn range_shares_no_worktree_and_replaces_only_its_own() {
    let ws = Ws::new("range-leftover");
    ws.git(&["tag", "first"]);
    ws.branch("fine", &[("one", WORKS), ("two", WORKS)]);
    // No commit has this directory, so nothing is built.
    ws.write("new/x", "");
    let range = |cwd: &str, env: &[(&str, &str)]| {
        let (code, err) = ws.range_with(cwd, &["base", "works", "--range", "fine~1..fine"], env);
        assert_eq!(code, Some(125), "{err}");
        err
    };
    let ended = "has no answer at";
    let list = ws.git(&["worktree", "list"]);
    assert!(last(&range("new", &[])).contains(ended));
    let [dir] = &ws.worktrees()[..] else { panic!("{:?}", ws.worktrees()) };
    assert!(!dir.exists(), "{}", dir.display());

    // Killed while git added it, while it was being removed, and after.
    let leave = || ws.git(&["worktree", "add", "--quiet", "--detach", "--lock", dir.to_str().unwrap(), "first"]);
    for left in ["locked", "without .git", "nothing"] {
        leave();
        match left {
            "without .git" => fs::remove_file(dir.join(".git")).unwrap(),
            "nothing" => fs::remove_dir_all(dir).unwrap(),
            _ => {}
        }
        let err = range("new", &[]);
        assert!(last(&err).contains(ended), "{left}: {err}");
        assert!(!dir.exists(), "{left}");
        assert_eq!(ws.git(&["worktree", "list"]), list, "{left}");
    }

    // A test left what can't be removed.
    leave();
    let mode = |mode| fs::set_permissions(dir.join("base"), std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
    mode(0o555);
    let err = range("new", &[]);
    mode(0o755);
    assert!(last(&err).contains(dir.to_str().unwrap()), "{err}");
    assert!(last(&range("new", &[])).contains(ended));

    // Another run has the build folder; or had it, and `cargo clean` took its lock file away.
    for path in [ws.target.join("one-unit-range/one-unit.lock"), dir.with_extension("lock")] {
        let lock = fs::File::open(&path).unwrap();
        lock.lock().unwrap();
        let err = range("new", &[]);
        assert!(last(&err).contains("another --range run"), "{}: {err}", path.display());
    }

    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("mine"), "").unwrap();
    let err = range("new", &[]);
    assert!(last(&err).contains("is in the way"), "{err}");
    assert!(dir.join("mine").exists());

    // Another checkout of the same repository can be running at the same time.
    let (linked, target) = (ws.root.join("linked"), ws.root.join("linked-target"));
    ws.git(&["worktree", "add", "--quiet", "--detach", linked.to_str().unwrap(), "first"]);
    fs::create_dir(linked.join("new")).unwrap();
    let err = range(linked.join("new").to_str().unwrap(), &[("CARGO_TARGET_DIR", target.to_str().unwrap())]);
    assert!(last(&err).contains(ended), "{err}");
    assert_eq!(ws.worktrees().len(), 2);
}

/// Each test says what it needs of the others in its process. `pid_*` leave a file named after their process.
const TOGETHER: &str = r#"
#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    fn leave_pid() {
        std::fs::write(format!("{}.pid", std::process::id()), "").unwrap();
    }
    #[test]
    fn pid_a() {
        leave_pid();
    }
    #[test]
    fn pid_b() {
        leave_pid();
    }
    #[test]
    #[should_panic]
    fn panics() {
        panic!();
    }
    #[test]
    #[ignore = "on purpose"]
    fn ignored() {}
    #[test]
    fn fails() {
        panic!("it broke");
    }
    #[test]
    fn aborts() {
        std::process::abort();
    }

    static TRIPPED: AtomicBool = AtomicBool::new(false);
    #[test]
    fn trips_a() {
        assert!(!TRIPPED.swap(true, Ordering::SeqCst));
    }
    #[test]
    fn trips_b() {
        assert!(!TRIPPED.swap(true, Ordering::SeqCst));
    }

    static DYING: AtomicBool = AtomicBool::new(false);
    fn die_second() {
        if DYING.swap(true, Ordering::SeqCst) {
            std::process::abort();
        }
    }
    #[test]
    fn dies_a() {
        die_second();
    }
    #[test]
    fn dies_b() {
        die_second();
    }

    // Runs a harness whose summary is the last one.
    #[test]
    fn nested_exit() {
        let mut nested = std::process::Command::new(std::env::current_exe().unwrap());
        nested.args(["--exact", "tests::pid_a", "tests::pid_b"]).status().unwrap();
        std::process::exit(0);
    }

    // No stdin, and a pipe for stderr.
    #[test]
    fn plain_io() {
        use std::os::{fd::AsFd, unix::fs::FileTypeExt};
        assert_eq!(std::io::read_to_string(std::io::stdin()).unwrap(), "");
        let stderr = std::fs::File::from(std::io::stderr().as_fd().try_clone_to_owned().unwrap());
        assert!(stderr.metadata().unwrap().file_type().is_fifo());
    }

    // The process it leaves holds stdout and stderr until the file `done` exists, or for a minute.
    fn leave_process() {
        let wait = "for i in $(seq 600); do test -e done && exit; sleep 0.1; done; touch late";
        std::process::Command::new("sh").args(["-c", wait]).spawn().unwrap();
    }
    #[test]
    fn leaks() {
        leave_process();
    }
    #[test]
    fn leaks_and_fails() {
        leave_process();
        panic!("on purpose");
    }
}
"#;

impl Ws {
    fn with_together(name: &str) -> Self {
        let ws = Self::new(name);
        ws.write("base/src/lib.rs", TOGETHER);
        ws
    }

    /// `one-unit test` with this on stdin: the exit code, stderr and stdout.
    fn list(&self, args: &[&str], stdin: &[u8]) -> (Option<i32>, String, String) {
        let file = self.root.join("stdin");
        fs::write(&file, stdin).unwrap();
        let mut cmd = self.command(".", &[&["test"], args].concat(), &[]);
        let out = cmd.stdin(Stdio::from(fs::File::open(file).unwrap())).output().expect("run one-unit");
        let text = |bytes| String::from_utf8_lossy(bytes).into_owned();
        (out.status.code(), text(&out.stderr), text(&out.stdout))
    }
}

/// What the tool itself said, without the times.
fn said(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter_map(|l| l.strip_prefix("one-unit: "))
        .map(|l| if l.ends_with(" s)") { l.rsplit_once(" (").unwrap().0 } else { l })
        .collect()
}

#[test]
fn several_tests_share_a_process_and_each_has_to_pass() {
    let ws = Ws::with_together("list-names");
    let test = |names: &str| {
        let names: Vec<_> = names.split(' ').map(|name| format!("tests::{name}")).collect();
        let args: Vec<_> = ["base"].into_iter().chain(names.iter().map(String::as_str)).collect();
        let (code, err, _) = ws.list(&args, b"");
        (code, err)
    };

    let (code, err) = test("pid_a pid_b pid_a panics");
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(said(&err), ["passed: base, 3 tests"], "{err}");
    let files = fs::read_dir(ws.dir.join("base")).unwrap().map(|entry| entry.unwrap().path());
    assert_eq!(files.filter(|path| path.extension().is_some_and(|e| e == "pid")).count(), 1, "they ran in more than one process");

    let missing = "base tests::nope: can't tell, no test has that exact name";
    let (code, err) = test("pid_a nope pid_b");
    assert_eq!(code, Some(125), "{err}");
    assert_eq!(said(&err), [missing, "can't tell, not every test ran: base, 3 tests"], "{err}");

    let (code, err) = test("pid_a ignored nope");
    assert_eq!(code, Some(125), "{err}");
    let ignored = "base tests::ignored: can't tell, the test is ignored";
    assert_eq!(said(&err), [ignored, missing, "can't tell, not every test ran: base, 3 tests"], "{err}");
}

#[test]
fn a_failure_with_others_is_tried_again_alone() {
    let ws = Ws::with_together("list-alone");
    let test = |names: &[&str]| {
        let (code, err, _) = ws.list(&[&["base"], names].concat(), b"");
        assert_eq!(code, Some(1), "{err}");
        err
    };

    // A name that matches nothing is told after a failure too.
    let err = test(&["tests::pid_a", "tests::panics", "tests::fails", "tests::nope"]);
    let missing = "base tests::nope: can't tell, no test has that exact name";
    assert_eq!(said(&err), ["base tests::fails: fails alone too", missing, "FAILED: base, 4 tests"], "{err}");

    // Whichever runs second.
    let err = test(&["tests::trips_a", "tests::trips_b"]);
    let [note, end] = said(&err)[..] else { panic!("{err}") };
    assert!(note.starts_with("base tests::trips_") && note.ends_with(": only fails together with others"), "{err}");
    assert_eq!(end, "FAILED: base, 2 tests");

    // It leaves no summary, and perhaps no line for the other one.
    let err = test(&["tests::aborts", "tests::pid_a"]);
    assert_eq!(said(&err)[0], "base tests::aborts: fails alone too", "{err}");

    let err = test(&["tests::dies_a", "tests::dies_b"]);
    let [note, end] = said(&err)[..] else { panic!("{err}") };
    assert!(note.starts_with("base: the process died; ") && note.ends_with(" of 2 tests had no result there and pass alone"), "{err}");
    assert_eq!(end, "FAILED: base, 2 tests");

    // A cargo that is gone after the first run: not being able to look again doesn't undo the failure.
    let fake = ws.root.join("cargo");
    fs::write(&fake, "#!/bin/sh\nrm \"$0\"\nexec \"$REAL_CARGO\" \"$@\"\n").unwrap();
    fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let env = [("CARGO", fake.to_str().unwrap()), ("REAL_CARGO", &real)];
    let (code, err) = ws.one_unit(".", &["test", "base", "tests::trips_a", "tests::trips_b"], &env);
    assert_eq!(code, Some(1), "{err}");
    assert!(said(&err)[0].starts_with("base: can't run its tests again: "), "{err}");
}

#[test]
fn a_flag_for_the_harness_never_stands_in_for_a_test() {
    let ws = Ws::with_together("list-flags");
    let (a, b, nope) = ("tests::pid_a", "tests::pid_b", "tests::nope");
    let refused = "after the second `--` is neither a flag nor a flag's value";
    let left_out = "base tests::pid_a: can't tell, a flag after the second `--` left it out";
    let unnamed = "base: 1 of 2 tests failed there and pass alone; the output doesn't name them";
    for (args, code, says) in [
        // Each would run as many tests as were named.
        (&[a, nope, "--", "--", b][..], 2, refused),
        (&[nope, "--", "--", "--nocapture", a], 2, refused),
        (&[a, nope, "--", b], 125, "unexpected argument"),
        (&[nope, "--", a], 125, "unexpected argument"),
        (&[a, b, "--", "--", "--exact", "--skip", nope, "--test-threads=1"], 0, "passed: base, 2 tests"),
        (&[a, b, "--", "--", "--skip", a], 125, left_out),
        (&[a, "tests::ignored", "--", "--", "--ignored"], 125, left_out),
        // This one leaves no line that names a test.
        (&["tests::trips_a", "tests::trips_b", "--", "--", "-q"], 1, unnamed),
    ] {
        let (got, err, _) = ws.list(&[&["base"], args].concat(), b"");
        assert_eq!(got, Some(code), "{args:?}: {err}");
        assert!(err.contains(says), "{args:?}: {err}");
    }
}

#[test]
fn a_summary_that_a_test_caused_is_not_the_answer() {
    let ws = Ws::with_together("list-nested");
    for names in [&["tests::nested_exit"][..], &["tests::nested_exit", "tests::panics"]] {
        let args = [&["base"], names, &["--", "--", "--test-threads=1"]].concat();
        let (code, err, _) = ws.list(&args, b"");
        assert_eq!(code, Some(125), "{err}");
        assert!(last(&err).contains("the last summary isn't the test harness's own"), "{err}");
    }
    // This one only prints a line like the harness's first.
    let (code, line) = one_unit(&["test", "fixture::other", "counts_for_itself", "--", "--", "--show-output"]);
    assert_eq!(code, Some(0), "{line}");
}

/// What "only fails together with others" says has to be the only difference.
#[test]
fn several_tests_run_as_each_would_again_alone() {
    let ws = Ws::with_together("list-io");
    let input = ws.root.join("input");
    fs::write(&input, "something\n").unwrap();
    let mut cmd = ws.command(".", &["test", "base", "tests::plain_io", "tests::pid_a"], &[]);
    let stderr = ws.root.join("stderr");
    cmd.stdin(fs::File::open(input).unwrap()).stderr(fs::File::create(&stderr).unwrap());
    let code = cmd.output().expect("run one-unit").status.code();
    let err = fs::read_to_string(stderr).unwrap();
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(said(&err), ["passed: base, 2 tests"], "{err}");
    assert!(err.contains("Compiling"), "cargo's own output is passed through: {err}");
}

#[test]
fn a_list_does_not_wait_for_a_process_that_a_test_left() {
    let ws = Ws::with_together("list-leak");
    ws.write("lone/src/lib.rs", "#[test]\nfn works() {}\n");
    // One test alone is not in it: that one waits, as `cargo test ... | cat` does.
    for (args, stdin, code) in [
        (&["base", "tests::leaks", "tests::pid_a"][..], &b""[..], 0),
        (&["base", "tests::leaks", "tests::leaks_and_fails"], b"", 1),
        (&["-"], b"base tests::leaks\nbase tests::pid_a\nlone works\n", 0),
        (&["-"], b"base tests::leaks_and_fails\nbase tests::pid_a\nlone works\n", 1),
    ] {
        let (got, err, out) = ws.list(args, stdin);
        assert_eq!(got, Some(code), "{args:?}: {err}");
        // All of the harness's output is there, to its last line.
        assert!(out.contains("\ntest result: ") && out.ends_with("s\n\n"), "{args:?}: {out}");
        assert!(!out.contains("one-unit-") && !err.contains("one-unit-"), "{args:?}: {out}{err}");
    }
    assert!(!ws.dir.join("base/late").exists(), "it waited");
    fs::write(ws.dir.join("base/done"), "").unwrap();
}

#[test]
fn nobody_reading_the_output_does_not_change_the_answer() {
    let ws = Ws::with_together("list-unread");
    for (names, code) in
        [(&["tests::pid_a"][..], 0), (&["tests::fails"], 1), (&["tests::pid_a", "tests::pid_b"], 0), (&["tests::pid_a", "tests::fails"], 1)]
    {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut cmd = ws.command(".", &[&["test", "base"], names].concat(), &[]);
        let out = cmd.stdout(writer).stderr(Stdio::piped()).spawn().unwrap().wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{names:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn every_unit_of_a_list_runs_and_the_worst_one_is_the_answer() {
    let ws = Ws::with_together("list-units");
    ws.write("lone/src/lib.rs", "#[test]\nfn works() {\n    println!(\"lone ran\");\n}\n");
    let list = |list: &str| ws.list(&["-", "--jobs", "1", "--", "--", "--nocapture"], list.as_bytes());

    // `base` runs first.
    let (code, err, out) = list("lone works\n\nbase tests::fails\n  base   tests::fails\r\n");
    assert_eq!(code, Some(1), "{err}");
    let failed = "FAILED: base tests::fails";
    assert_eq!(said(&err), [failed, "passed: lone works", "FAILED: 2 tests in 2 units; units that failed: 1"], "{err}");
    assert!(out.contains("lone ran"), "{out}");

    let (code, err, _) = list("base tests::nope\nlone works\n");
    assert_eq!(code, Some(125), "{err}");
    let unknown = "can't tell, no test has that exact name: base tests::nope";
    let total = "can't tell, not every test ran: 2 tests in 2 units; units that can't tell: 1";
    assert_eq!(said(&err), [unknown, "passed: lone works", total], "{err}");

    let (code, err, _) = list("base tests::fails\nlone nope\n");
    assert_eq!(code, Some(1), "{err}");
    assert_eq!(said(&err)[2], "FAILED: 2 tests in 2 units; units that failed: 1, that can't tell: 1", "{err}");

    let (code, err, _) = list("base tests::pid_a\nno-such-crate works\n");
    assert_eq!(code, Some(125), "{err}");

    // One unit and one test: as when they are named.
    let (code, err, _) = list("lone works\nlone works\n");
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(said(&err), ["passed: lone works"], "{err}");
}

#[test]
fn a_list_has_to_name_tests() {
    let ws = Ws::new("list-input");
    let (one, range) = (b"base adds\n", "HEAD~1..HEAD");
    for (args, stdin, code, says) in [
        (&["-"][..], &b"base adds\nlone\n"[..], 2, "line 2, `lone`"),
        (&["-"], b"base adds twice\n", 2, "line 1, `base adds twice`"),
        (&["-"], b"base --ignored\n", 2, "line 1, `base --ignored`"),
        (&["-"], b"", 125, "stdin names no test"),
        (&["-"], b"\n \n", 125, "stdin names no test"),
        (&["-"], b"base \xff\n", 125, "can't read the tests from stdin"),
        (&["-", "adds"], one, 2, "it takes no name"),
        (&["-", "--range", range], one, 2, "no --range"),
        (&["base", "adds", "more", "--range", range], b"", 2, "--range takes one test"),
        (&["base"], b"", 2, "name at least one test"),
        (&["base", "adds", "--jobs", "0"], b"", 2, "--jobs"),
        (&["base", "adds", "--jobs", "1", "--range", range], b"", 2, "cannot be used with"),
    ] {
        let (got, err, _) = ws.list(args, stdin);
        assert_eq!(got, Some(code), "{args:?}: {err}");
        assert!(err.contains(says), "{args:?}: {err}");
        assert!(!err.contains("Compiling"), "{args:?}: {err}");
    }
}

#[test]
fn units_run_at_the_same_time_up_to_the_number_of_jobs() {
    let ws = Ws::new("list-jobs");
    // `meets` waits for the other unit's; `apart` fails when the other unit's is running.
    let lib = |me: &str, other: &str| {
        format!(
            r#"
use std::time::{{Duration, Instant}};
#[test]
fn meets() {{
    std::fs::write("../{me}.met", "").unwrap();
    let start = Instant::now();
    while !std::path::Path::new("../{other}.met").exists() {{
        assert!(start.elapsed() < Duration::from_secs(15), "alone");
        std::thread::sleep(Duration::from_millis(5));
    }}
}}
#[test]
fn apart() {{
    std::fs::create_dir("../busy").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    std::fs::remove_dir("../busy").unwrap();
}}
"#
        )
    };
    ws.write("base/src/lib.rs", &lib("base", "lone"));
    ws.write("lone/src/lib.rs", &lib("lone", "base"));

    let (code, err, out) = ws.list(&["-", "--jobs", "2"], b"base meets\nlone meets\n");
    assert_eq!(code, Some(0), "{err}{out}");
    // Both were running, and neither's output is inside the other's.
    let lines: Vec<_> = out.lines().filter_map(|l| l.split_once(' ')).map(|(first, _)| first).collect();
    assert_eq!(lines, ["running", "test", "test", "running", "test", "test"], "{out}");

    let (code, err, out) = ws.list(&["-", "--jobs", "1"], b"base apart\nlone apart\n");
    assert_eq!(code, Some(0), "{err}{out}");
}

#[test]
fn license_is_one_choice_everywhere() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |f: &str| fs::read_to_string(root.join(f)).expect(f);
    assert!(read("Cargo.toml").contains("license = \"FSL-1.1-ALv2\""));
    assert!(read("README.md").contains("FSL-1.1-ALv2"));
    assert!(read("LICENSE-FSL.md").contains("Copyright 2026 Jason Pearson"));
    for old in ["LICENSE-MIT", "LICENSE-APACHE"] {
        assert!(!root.join(old).exists(), "{old} must not exist");
    }
}

fn run_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("run").join(name);
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// one-unit, as a user runs it: the exit code, stdout and stderr.
fn checked(dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_one-unit"))
        .args(args)
        .current_dir(dir)
        .env_remove("GITHUB_ACTIONS")
        .output()
        .expect("run one-unit");
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// Whether the process is there, without waiting on time.
fn alive(pid: u32) -> bool {
    Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
}

/// Waits for `done`, up to a few seconds that only a hang would use.
fn until(done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "still not there after 10 s");
        std::thread::park_timeout(std::time::Duration::from_millis(20));
    }
}

#[test]
fn run_reports_every_check_in_the_order_given() {
    let dir = run_dir("order");
    let (code, out, err) = checked(&dir, &["run", "--parallel", "slow=sh -c 'sleep 0.2; echo slow-out'", "fast=echo fast-out"]);
    assert_eq!(code, Some(0), "{out}{err}");
    let at = |what: &str| out.find(what).unwrap_or_else(|| panic!("{what} missing: {out}"));
    assert!(at("== slow: ok") < at("slow-out"), "{out}");
    assert!(at("slow-out") < at("== fast: ok"), "the order given, not the order finished: {out}");
    assert!(at("== fast: ok") < at("fast-out"), "{out}");
    assert!(err.is_empty(), "{err}");
}

#[test]
fn run_runs_every_check_and_names_the_failed() {
    let dir = run_dir("failed");
    let (code, out, err) = checked(&dir, &["run", "--parallel", "a=true", "b=sh -c 'echo boom; exit 3'", "c=echo after"]);
    assert_eq!(code, Some(1), "{out}{err}");
    for says in ["== a: ok", "== b: failed, exit 3", "boom", "== c: ok", "after"] {
        assert!(out.contains(says), "{says} missing: {out}");
    }
    assert_eq!(err.trim(), "failed: b");
}

#[test]
fn run_in_order_stops_at_nothing_and_reports_each() {
    let dir = run_dir("serial");
    let (code, out, _) = checked(&dir, &["run", "a=echo one", "b=false", "c=echo three"]);
    assert_eq!(code, Some(1), "{out}");
    let at = |what: &str| out.find(what).unwrap_or_else(|| panic!("{what} missing: {out}"));
    assert!(at("== a: ok") < at("one"), "{out}");
    assert!(at("one") < at("== b: failed"), "{out}");
    assert!(at("== b: failed") < at("== c: ok"), "{out}");
}

#[test]
fn run_refuses_a_check_without_a_name() {
    let dir = run_dir("bad");
    let (code, _, err) = checked(&dir, &["run", "--parallel", "nope"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("name=command"), "{err}");
}

#[test]
fn run_stops_the_group_on_a_signal() {
    for (signal, code) in [("INT", 130), ("TERM", 143)] {
        let dir = run_dir(&format!("signal-{signal}"));
        let pid_file = dir.join("grandchild");
        let check = format!("a=sh -c 'sleep 30 & echo $! > {}; wait'", pid_file.display());
        let child = Command::new(env!("CARGO_BIN_EXE_one-unit"))
            .args(["run", "--parallel", &check])
            .current_dir(&dir)
            .env_remove("GITHUB_ACTIONS")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start one-unit");
        until(|| pid_file.exists());
        let grandchild: u32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        assert!(alive(grandchild), "{signal}: the check never started");
        assert!(
            Command::new("kill").args(["-s", signal, &child.id().to_string()]).status().unwrap().success(),
            "{signal}: can't signal one-unit"
        );
        let out = child.wait_with_output().unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.code(), Some(code), "{signal}: {stdout}{stderr}");
        assert!(stdout.contains(&format!("== a: stopped by {signal}, still running")), "{signal}: {stdout}");
        assert!(stderr.contains(&format!("stopped by {signal}")), "{signal}: {stderr}");
        until(|| !alive(grandchild));
    }
}

impl Ws {
    /// Adds to a file, after what is there.
    fn append(&self, path: &str, text: &str) {
        let path = self.dir.join(self.sub).join(path);
        let mut old = fs::read_to_string(&path).unwrap();
        old.push_str(text);
        fs::write(path, old).unwrap();
    }
}

/// The gate's steps in `ws`, and the path table they plan from.
fn gate(ws: &Ws, steps: &str) {
    ws.append("Cargo.toml", &format!("\n[workspace.metadata.one-unit.prepush]\nbase = \"main\"\n{steps}"));
    ws.write(
        "ci-verdict.toml",
        "[check.rust]\npaths = [\"**/*.rs\"]\n\n[check.docs]\npaths = [\"docs/**\"]\n\n[check.always]\nalways = true\n",
    );
}

const STEPS: &str = r#"
[[workspace.metadata.one-unit.prepush.step]]
name = "rust"
run = "echo rust {base}"
checks = ["rust"]

[[workspace.metadata.one-unit.prepush.step]]
name = "docs"
run = "echo docs"
checks = ["docs"]

[[workspace.metadata.one-unit.prepush.step]]
name = "any"
run = "echo any"
quick = true
"#;

fn planned(ws: &Ws, args: &[&str]) -> (Option<i32>, Vec<String>, String) {
    let out = ws.command(".", &[&["prepush", "--plan"], args].concat(), &[]).output().unwrap();
    let steps = String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect();
    (out.status.code(), steps, String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn prepush_plans_the_steps_a_change_needs() {
    let ws = Ws::new("prepush-plan");
    gate(&ws, STEPS);
    ws.commit("the gate");

    // A Rust change: the steps of its check, and the one that any change runs.
    ws.write("base/src/lib.rs", "pub fn answer() -> u32 {\n    43\n}\n");
    let (code, steps, err) = planned(&ws, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(steps, ["rust", "any"], "{err}");
    // A documentation change: another step.
    ws.reset();
    ws.write("docs/a.md", "a\n");
    let (_, steps, err) = planned(&ws, &[]);
    assert_eq!(steps, ["docs", "any"], "{err}");
    // A path the table doesn't cover runs every check, so every step.
    ws.reset();
    ws.write("README.md", "a\n");
    let (_, steps, err) = planned(&ws, &[]);
    assert_eq!(steps, ["rust", "docs", "any"], "{err}");
    // Nothing changed: nothing to check.
    ws.reset();
    let (code, steps, err) = planned(&ws, &[]);
    assert_eq!((code, steps.len()), (Some(0), 0), "{err}");
    // --quick keeps its own, --all keeps every one.
    ws.write("base/src/lib.rs", "pub fn answer() -> u32 {\n    44\n}\n");
    let (_, steps, _) = planned(&ws, &["--quick"]);
    assert_eq!(steps, ["any"]);
    let (_, steps, _) = planned(&ws, &["--all"]);
    assert_eq!(steps, ["rust", "docs", "any"]);
    // No merge base: everything, never nothing.
    let (_, steps, err) = planned(&ws, &["--base", "no-such-branch"]);
    assert_eq!(steps, ["rust", "docs", "any"], "{err}");
}

#[test]
fn prepush_without_a_path_table_runs_every_step() {
    let ws = Ws::new("prepush-no-table");
    gate(&ws, STEPS);
    fs::remove_file(ws.dir.join(ws.sub).join("ci-verdict.toml")).unwrap();
    ws.write("base/src/lib.rs", "pub fn answer() -> u32 {\n    43\n}\n");
    let (_, steps, err) = planned(&ws, &[]);
    assert_eq!(steps, ["rust", "docs", "any"], "{err}");
}

#[test]
fn prepush_runs_the_steps_and_stops_at_the_first_failure() {
    let ws = Ws::new("prepush-run");
    let steps = r#"
[[workspace.metadata.one-unit.prepush.step]]
name = "ok"
run = "echo one"

[[workspace.metadata.one-unit.prepush.step]]
name = "bad"
run = "echo boom; exit 3"

[[workspace.metadata.one-unit.prepush.step]]
name = "after"
run = "echo should-not-run"
"#;
    gate(&ws, steps);
    ws.commit("the gate");
    ws.write("docs/a.md", "a\n");
    let (code, err) = ws.one_unit(".", &["prepush"], &[]);
    assert_eq!(code, Some(1), "{err}");
    for says in ["ok ... start", "ok ok", "bad ... start", "boom", "bad FAILED", "rerun: echo boom; exit 3"] {
        assert!(err.contains(says), "{says} missing: {err}");
    }
    assert!(!err.contains("should-not-run"), "{err}");
}

#[test]
fn prepush_skips_what_a_pass_covers_and_what_cant_run() {
    let ws = Ws::new("prepush-skip");
    let steps = r#"
[[workspace.metadata.one-unit.prepush.step]]
name = "fast"
run = "echo fast"
skips = ["slow"]

[[workspace.metadata.one-unit.prepush.step]]
name = "slow"
run = "echo slow"

[[workspace.metadata.one-unit.prepush.step]]
name = "needs"
run = "echo needs"
missing = "false"
why = "no tool here"
"#;
    gate(&ws, steps);
    ws.commit("the gate");
    ws.write("docs/a.md", "a\n");
    let (code, err) = ws.one_unit(".", &["prepush"], &[]);
    assert_eq!(code, Some(0), "{err}");
    assert!(err.contains("slow skipped (fast passed)"), "{err}");
    assert!(err.contains("needs skipped (no tool here)"), "{err}");
    assert!(!err.contains("slow\n") && !err.contains("needs\n"), "{err}");
}

#[test]
fn prepush_goes_on_when_a_soft_step_cant_tell() {
    let ws = Ws::new("prepush-soft");
    let steps = r#"
[[workspace.metadata.one-unit.prepush.step]]
name = "maybe"
run = "echo \"one-unit: can't tell, why\"; exit 125"
soft = true

[[workspace.metadata.one-unit.prepush.step]]
name = "after"
run = "echo after"
"#;
    gate(&ws, steps);
    ws.commit("the gate");
    ws.write("docs/a.md", "a\n");
    let (code, err) = ws.one_unit(".", &["prepush"], &[]);
    assert_eq!(code, Some(0), "{err}");
    assert!(err.contains("one-unit: can't tell, why"), "{err}");
    assert!(err.contains("maybe can't tell (exit 125)"), "{err}");
    assert!(err.contains("after ok"), "{err}");
}

#[test]
fn prepush_needs_its_steps() {
    let ws = Ws::new("prepush-none");
    let (code, err) = ws.one_unit(".", &["prepush"], &[]);
    assert_eq!(code, Some(125), "{err}");
    assert!(err.contains("no prepush steps"), "{err}");
}

#[test]
fn hook_install_points_git_at_the_hooks_it_writes() {
    let ws = Ws::new("hook-install");
    let hook = ws.dir.join(".githooks/pre-push");
    let (code, err) = ws.one_unit(".", &["hook", "install"], &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(ws.git(&["config", "core.hooksPath"]).trim(), ".githooks");
    let text = fs::read_to_string(&hook).unwrap();
    assert!(text.contains("exec 'one-unit' prepush"), "{text}");
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(fs::metadata(&hook).unwrap().permissions().mode() & 0o111 != 0, "not executable");
    }
    // The same again is fine; a different hook is not, without --force.
    assert_eq!(ws.one_unit(".", &["hook", "install"], &[]).0, Some(0));
    fs::write(&hook, "#!/bin/sh\necho mine\n").unwrap();
    let (code, err) = ws.one_unit(".", &["hook", "install"], &[]);
    assert_eq!(code, Some(125), "{err}");
    assert!(err.contains("--force"), "{err}");
    let (code, err) = ws.one_unit(".", &["hook", "install", "--force", "--binary", "/opt/my tools/one-unit"], &[]);
    assert_eq!(code, Some(0), "{err}");
    assert!(fs::read_to_string(&hook).unwrap().contains("exec '/opt/my tools/one-unit' prepush"));
}

#[test]
fn check_runs_the_gates_in_one_command() {
    let ws = Ws::new("check");
    ws.write("deny.toml", "[licenses]\nallow = [\"MIT\"]\n\n[bans]\nwildcards = \"allow\"\n");
    // An empty file isn't rustfmt-clean.
    ws.write("lone/src/lib.rs", "pub fn nothing() {}\n");
    let (code, err) = ws.one_unit(".", &["check", "--no-test"], &[]);
    assert_eq!(code, Some(0), "{err}");
    // A warning fails clippy, and clippy is after fmt.
    ws.write("lone/src/lib.rs", "pub fn bad() {\n    let unused = 1;\n}\n");
    let (code, err) = ws.one_unit(".", &["check", "--no-test"], &[]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("FAILED: clippy"), "{err}");
}

#[test]
fn check_tests_unless_told_not_to() {
    let ws = Ws::new("check-test");
    ws.write("deny.toml", "[licenses]\nallow = [\"MIT\"]\n\n[bans]\nwildcards = \"allow\"\n");
    ws.write("lone/src/lib.rs", "pub fn nothing() {}\n");
    let (code, err) = ws.one_unit(".", &["check"], &[]);
    assert_eq!(code, Some(0), "{err}");
    ws.write("base/src/lib.rs", "pub fn answer() -> u32 {\n    42\n}\n\n#[test]\nfn adds() {\n    assert_eq!(2 + 2, 5);\n}\n");
    let (code, err) = ws.one_unit(".", &["check", "--no-test"], &[]);
    assert_eq!(code, Some(0), "the tests were left out: {err}");
    let (code, err) = ws.one_unit(".", &["check"], &[]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("FAILED: test"), "{err}");
}

#[test]
fn leak_check_passes_when_nothing_is_left() {
    let ws = Ws::new("leak-clean");
    let temp = ws.root.join("temp");
    fs::create_dir_all(&temp).unwrap();
    let (code, err) = ws.one_unit(".", &["test", "--leak-check", "--prefix", "one-unit-leak-test-"], &[("TMPDIR", temp.to_str().unwrap())]);
    assert_eq!(code, Some(0), "{err}");
    assert!(err.contains("nothing left behind"), "{err}");
}

#[test]
fn leak_check_names_a_file_a_test_left() {
    let ws = Ws::new("leak-file");
    let temp = ws.root.join("temp");
    fs::create_dir_all(&temp).unwrap();
    ws.append(
        "base/src/lib.rs",
        r#"
#[test]
fn leaves() {
    let dir = std::env::var("TMPDIR").unwrap();
    std::fs::write(std::path::Path::new(&dir).join("one-unit-leak-test-left"), "x").unwrap();
}
"#,
    );
    let (code, err) = ws.one_unit(".", &["test", "--leak-check", "--prefix", "one-unit-leak-test-"], &[("TMPDIR", temp.to_str().unwrap())]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("left behind"), "{err}");
    assert!(err.contains("one-unit-leak-test-left"), "{err}");
}

#[test]
fn leak_check_kills_a_process_a_test_left() {
    if !Command::new("setsid").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success()) {
        // Without setsid there is no session to find them in: the script checked directories only on macOS too.
        return;
    }
    let ws = Ws::new("leak-process");
    let temp = ws.root.join("temp");
    fs::create_dir_all(&temp).unwrap();
    ws.append(
        "base/src/lib.rs",
        r#"
#[test]
fn leaves_a_process() {
    let child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    let dir = std::env::var("TMPDIR").unwrap();
    std::fs::write(std::path::Path::new(&dir).join("one-unit-leak-test-pid"), child.id().to_string()).unwrap();
}
"#,
    );
    let (code, err) = ws.one_unit(".", &["test", "--leak-check", "--prefix", "one-unit-leak-test-"], &[("TMPDIR", temp.to_str().unwrap())]);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("still running (killed)"), "{err}");
    let pid: u32 = fs::read_to_string(temp.join("one-unit-leak-test-pid")).unwrap().trim().parse().unwrap();
    until(|| !alive(pid));
}

#[test]
fn stress_runs_the_tests_under_load() {
    let ws = Ws::new("stress");
    let env = [("STRESS_FACTOR", "1"), ("NEXTEST_FACTOR", "1"), ("STRESS_RUNS", "1"), ("STRESS_TIMEOUT", "120s")];
    let (code, err) = ws.one_unit(".", &["test", "--stress"], &env);
    assert_eq!(code, Some(0), "{err}");
    assert!(err.contains("pass 1: cargo test"), "{err}");
    // A failing suite is a failure under stress too.
    ws.write("base/src/lib.rs", "pub fn answer() -> u32 {\n    42\n}\n\n#[test]\nfn adds() {\n    assert_eq!(2 + 2, 5);\n}\n");
    let (code, err) = ws.one_unit(".", &["test", "--stress"], &env);
    assert_eq!(code, Some(1), "{err}");
}
