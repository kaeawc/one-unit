//! Runs one test, or lints one crate, and says whether it passed.

mod unit;

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use anyhow::Context;
use clap::{Parser, Subcommand};

use unit::{Tally, Unit, Verdict};

#[derive(Parser)]
#[command(
    name = "one-unit",
    version,
    about,
    after_help = "Exit codes: 0 passed, 1 failed, 2 bad usage, 125 can't tell (no such test or crate, or \
                  it didn't build). `git bisect run` skips a commit on 125."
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
