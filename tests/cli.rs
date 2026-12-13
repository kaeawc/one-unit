//! Runs the built binary on `tests/fixture`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The exit code, and the last line the tool wrote.
fn one_unit(args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_one-unit"))
        .args(args)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixture"))
        .env("CARGO_TARGET_DIR", concat!(env!("CARGO_TARGET_TMPDIR"), "/fixture"))
        .output()
        .expect("run one-unit");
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
/// commit on `main`. Its own git and target dir, so tests neither share nor see the user's config.
struct Ws {
    root: PathBuf,
    dir: PathBuf,
    target: PathBuf,
}

impl Ws {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("affected").join(name);
        drop(fs::remove_dir_all(&root));
        let ws = Self { dir: root.join("ws"), target: root.join("target"), root };
        let manifest = |name: &str, deps: &str| {
            format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\n{deps}")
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
        ws.commit("first");
        ws
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Git as the tests want it: nothing from the user's or the environment's configuration.
    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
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
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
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
        let out = Command::new(env!("CARGO_BIN_EXE_one-unit"))
            .arg("affected")
            .args(args)
            .current_dir(self.dir.join(cwd))
            .env("CARGO_TARGET_DIR", &self.target)
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("run one-unit");
        (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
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
    assert!(last(&err).starts_with("one-unit: passed: affected main: clippy and test base; check app ("), "{err}");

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
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: clippy base ("), "{err}");

    // Its own tests pass; what uses it doesn't build.
    ws.write("base/src/lib.rs", &lib("pub fn answered() -> u32 {\n    42\n}"));
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(last(&err).starts_with("one-unit: FAILED: affected main: check app ("), "{err}");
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
    ws.write("Cargo.toml", "[workspace]\nmembers = [\"base\", \"app\", \"lone\"]\nresolver = \"3\"\n# x\n");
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
