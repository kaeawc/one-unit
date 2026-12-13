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
    /// The git top level.
    dir: PathBuf,
    /// Where the workspace is, below `dir`.
    sub: &'static str,
    target: PathBuf,
}

impl Ws {
    fn new(name: &str) -> Self {
        Self::below(name, "")
    }

    /// The same workspace, `sub` below the git top level.
    fn below(name: &str, sub: &'static str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("affected").join(name);
        drop(fs::remove_dir_all(&root));
        let ws = Self { dir: root.join("ws"), target: root.join("target"), sub, root };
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

    /// Writes `Cargo.lock` now, so that running `affected` doesn't change it.
    fn lock(&self) {
        let status = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .arg("generate-lockfile")
            .current_dir(self.dir.join(self.sub))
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
        let out = Command::new(env!("CARGO_BIN_EXE_one-unit"))
            .arg("affected")
            .args(args)
            .current_dir(self.dir.join(cwd))
            .envs(env.iter().copied())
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

const LIB_TESTED: &str = "pub fn answer() -> u32 {\n    42\n}\n\n#[test]\nfn adds() {\n    assert_eq!(2 + 2, 4);\n}\n";

impl Ws {
    /// `app` now uses `vendor/mid`, a path crate outside the workspace, which uses `base`.
    fn with_vendor(&self) {
        let manifest = |name: &str, deps: &str| {
            format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\n{deps}")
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
    ws.write("Cargo.toml", "[workspace]\nmembers = [\"base\", \"app\", \"lone\"]\nresolver = \"3\"\n# x\n");
    let (code, err) = ws.affected_in("rust", &["main", "--ignore", "docs", "--ignore", "scripts", "--ignore", "rust"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("rust/Cargo.toml"), "{err}");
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

#[test]
fn affected_looks_at_the_lock_file_after_cargo_resolved() {
    let ws = Ws::new("lock");
    // A new edge is a new line in `Cargo.lock`, which cargo writes while it runs.
    ws.write(
        "lone/Cargo.toml",
        "[package]\nname = \"lone\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\nbase = { path = \"../base\" }\n",
    );
    let (code, err) = ws.affected(&["main"]);
    assert_eq!(code, Some(125), "{err}");
    assert!(last(&err).contains("Cargo.lock"), "{err}");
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
