//! Runs one test, or lints one crate, and says whether it passed.

mod affected;
mod unit;

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use anyhow::Context;
use clap::{Parser, Subcommand};

use affected::{Dep, Member};
use unit::{Tally, Unit, Verdict};

#[derive(Parser)]
#[command(
    name = "one-unit",
    version,
    about,
    after_help = "Exit codes: 0 passed, 1 failed, 2 bad usage, 125 can't tell (no such test or crate, it \
                  didn't build, or `affected` has nothing to vouch for). `git bisect run` skips a commit on 125."
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run one test, named as nextest prints it: `one-unit test app::e2e serves_http`.
    Test {
        /// `crate`, `crate::test_target` or `crate::bin/name`.
        unit: Unit,
        /// The test's full path, such as `stats::tests::parses_durations`.
        name: String,
        /// More arguments for cargo, such as `--features postgres`.
        #[arg(last = true)]
        cargo: Vec<OsString>,
    },
    /// Lint every target of one crate; a warning fails.
    Clippy {
        package: String,
        #[arg(last = true)]
        cargo: Vec<OsString>,
    },
    /// Build one crate's docs; a warning, such as a broken link, fails.
    Doc {
        package: String,
        #[arg(last = true)]
        cargo: Vec<OsString>,
    },
    /// Type-check one crate with one feature and no default features.
    Feature {
        package: String,
        feature: String,
        #[arg(last = true)]
        cargo: Vec<OsString>,
    },
    /// Check what a change touched: clippy and test its crates, then check the crates that use them.
    Affected {
        /// A commit, branch or tag; the change is everything since its merge base with HEAD, and the
        /// working tree.
        base: String,
    },
}

fn main() -> ExitCode {
    let start = Instant::now();
    match run(Cli::parse().command) {
        Ok((verdict, what)) => {
            eprintln!("one-unit: {verdict}: {what} ({:.2} s)", start.elapsed().as_secs_f64());
            ExitCode::from(verdict.code())
        }
        Err(e) => {
            eprintln!("one-unit: {e:#}");
            ExitCode::from(Verdict::Unknown("").code())
        }
    }
}

fn run(command: Cmd) -> anyhow::Result<(Verdict, String)> {
    match command {
        Cmd::Test { unit, name, cargo } => {
            let what = format!("{unit} {name}");
            Ok((test(&unit, &name, &cargo)?, what))
        }
        Cmd::Clippy { package, cargo: extra } => {
            let mut cmd = cargo();
            cmd.args(["clippy", "--all-targets", "-p", &package]).args(extra).args(["--", "-D", "warnings"]);
            Ok((check(cmd, &package)?, format!("clippy {package}")))
        }
        Cmd::Doc { package, cargo: extra } => {
            let mut cmd = cargo();
            cmd.args(["doc", "--no-deps", "-p", &package]).args(extra).env("RUSTDOCFLAGS", "-D warnings");
            Ok((check(cmd, &package)?, format!("doc {package}")))
        }
        Cmd::Feature { package, feature, cargo: extra } => {
            let mut cmd = cargo();
            cmd.args(["check", "--no-default-features", "-p", &package, "--features", &feature]).args(extra);
            Ok((check(cmd, &package)?, format!("feature {package}/{feature}")))
        }
        Cmd::Affected { base } => affected(&base),
    }
}

/// The cargo that started us (`cargo run`), else the one on `PATH`.
fn cargo() -> Command {
    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

/// Runs the test and passes its output through, reading the harness's own count: a name that
/// matches nothing exits 0 in cargo, and must not pass here.
fn test(unit: &Unit, name: &str, extra: &[OsString]) -> anyhow::Result<Verdict> {
    let mut child = cargo()
        .arg("test")
        .args(unit.cargo_args())
        .args(extra)
        .args(["--", "--exact", name])
        .stdout(Stdio::piped())
        .spawn()
        .context("start cargo")?;
    let mut tally = Tally::default();
    let mut out = std::io::stdout().lock();
    for line in BufReader::new(child.stdout.take().context("cargo's output")?).split(b'\n') {
        let line = line?;
        tally.read(&String::from_utf8_lossy(&line));
        out.write_all(&line)?;
        out.write_all(b"\n")?;
    }
    Ok(tally.verdict(child.wait()?.success()))
}

/// Runs a check that fails by exit code. Only a failure costs the second question: is there such a
/// crate at all?
fn check(mut cmd: Command, package: &str) -> anyhow::Result<Verdict> {
    if cmd.status().context("start cargo")?.success() {
        return Ok(Verdict::Passed);
    }
    let known = cargo().args(["pkgid", "-p", package]).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
    Ok(if known.success() { Verdict::Failed } else { Verdict::Unknown("no such crate, or the workspace doesn't load") })
}

/// Clippy and test the changed crates, then check their dependents; the first step to fail ends it.
fn affected(base: &str) -> anyhow::Result<(Verdict, String)> {
    let top = PathBuf::from(git(Path::new("."), &["rev-parse", "--show-toplevel"])?.trim_end().to_owned()).canonicalize()?;
    let changed = changed_files(&top, base)?;
    let (root, members) = workspace()?;
    anyhow::ensure!(!changed.is_empty(), "can't tell, nothing changed since the merge base of {base}");

    let plan = affected::plan(&root, &members, &changed);
    let shown =
        |files: &[PathBuf]| files.iter().map(|f| f.strip_prefix(&root).unwrap_or(f).display().to_string()).collect::<Vec<_>>().join(", ");
    if !plan.outside.is_empty() {
        eprintln!("one-unit: not in any crate: {}", shown(&plan.outside));
    }
    anyhow::ensure!(
        !plan.changed.is_empty(),
        "can't tell, no changed file belongs to a crate{}",
        if plan.workspace_wide.is_empty() { String::new() } else { format!(" (workspace-wide: {})", shown(&plan.workspace_wide)) }
    );

    let steps = [("clippy", &plan.changed), ("test", &plan.changed), ("check", &plan.dependents)];
    for (verb, crates) in steps.into_iter().filter(|(_, crates)| !crates.is_empty()) {
        let mut cmd = cargo();
        match verb {
            "clippy" => cmd.args(["clippy", "--all-targets"]),
            "test" => cmd.args(["test", "--no-fail-fast"]),
            _ => cmd.args(["check", "--all-targets"]),
        };
        cmd.args(crates.iter().flat_map(|name| ["-p", name]));
        if verb == "clippy" {
            cmd.args(["--", "-D", "warnings"]);
        }
        if !cmd.status().context("start cargo")?.success() {
            return Ok((Verdict::Failed, format!("affected {base}: {verb} {}", crates.join(", "))));
        }
    }

    let mut ran = format!("clippy and test {}", plan.changed.join(", "));
    if !plan.dependents.is_empty() {
        ran.push_str(&format!("; check {}", plan.dependents.join(", ")));
    }
    // Such a file can break any crate; checking them all would grow the work with the repository.
    if !plan.workspace_wide.is_empty() && members.len() > plan.changed.len() {
        anyhow::bail!("can't tell, {} changed and not every crate was checked (affected {base}: {ran})", shown(&plan.workspace_wide));
    }
    Ok((Verdict::Passed, format!("affected {base}: {ran}")))
}

/// Runs git in `dir` and returns its output, or what it said on failure.
fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).stdin(Stdio::null()).output().context("start git")?;
    anyhow::ensure!(out.status.success(), "`git {}` said: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    String::from_utf8(out.stdout).context("can't tell, git printed a path that isn't UTF-8")
}

/// Every path that differs from the merge base of `base` and `HEAD`, in the working tree or not
/// tracked yet, joined to `top`. A deleted file has no real path to canonicalize.
fn changed_files(top: &Path, base: &str) -> anyhow::Result<Vec<PathBuf>> {
    let commit = format!("{base}^{{commit}}");
    let sha =
        git(top, &["rev-parse", "--verify", "--end-of-options", &commit]).with_context(|| format!("can't tell, no such base: {base}"))?;
    let merge_base = git(top, &["merge-base", sha.trim(), "HEAD"]).with_context(|| format!("can't tell, no merge base with {base}"))?;
    let tracked = git(top, &["diff", "--name-only", "-z", "--no-renames", "--no-relative", "--no-ext-diff", merge_base.trim(), "--"])?;
    let untracked = git(top, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut files: Vec<PathBuf> = tracked.split('\0').chain(untracked.split('\0')).filter(|p| !p.is_empty()).map(|p| top.join(p)).collect();
    files.sort();
    files.dedup();
    Ok(files)
}

/// The workspace root and its members with the members they depend on, from `cargo metadata`
/// without resolving the graph.
fn workspace() -> anyhow::Result<(PathBuf, Vec<Member>)> {
    let out = cargo()
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("start cargo")?;
    anyhow::ensure!(out.status.success(), "can't tell, the workspace doesn't load");
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).context("can't tell, cargo metadata printed something else")?;
    let text = |v: &serde_json::Value, key: &str| v[key].as_str().map(PathBuf::from).context("can't tell, cargo metadata lacks a field");
    let dir = |p: PathBuf| p.canonicalize().with_context(|| format!("can't tell, no such directory: {}", p.display()));

    let root = dir(text(&meta, "workspace_root")?)?;
    let packages = meta["packages"].as_array().context("can't tell, cargo metadata lacks packages")?;
    let mut dirs = Vec::new();
    for package in packages {
        let manifest = text(package, "manifest_path")?;
        dirs.push(dir(manifest.parent().context("a manifest has a directory")?.to_owned())?);
    }
    let mut members = Vec::new();
    for (package, member_dir) in packages.iter().zip(&dirs) {
        let mut deps = Vec::new();
        // Only dependencies by path can be members. Which member is by directory: the name may be renamed.
        for dep in package["dependencies"].as_array().into_iter().flatten() {
            let Some(path) = dep["path"].as_str().and_then(|p| Path::new(p).canonicalize().ok()) else { continue };
            if let Some(i) = dirs.iter().position(|d| *d == path) {
                let name = packages[i]["name"].as_str().context("can't tell, cargo metadata lacks a name")?;
                deps.push(Dep { name: name.to_owned(), dev: dep["kind"].as_str() == Some("dev") });
            }
        }
        let name = package["name"].as_str().context("can't tell, cargo metadata lacks a name")?;
        members.push(Member { name: name.to_owned(), dir: member_dir.clone(), deps });
    }
    Ok((root, members))
}
