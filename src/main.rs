//! Runs one test, or lints one crate, and says whether it passed.

mod affected;
mod check;
mod depinfo;
mod deps;
mod leak;
mod list;
mod prepush;
mod proc;
mod range;
mod repo;
mod run;
mod stress;
mod unit;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{BufRead, BufReader, PipeReader, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Output, Stdio};
use std::str::FromStr;
use std::time::Instant;

use anyhow::Context;
use clap::error::ErrorKind;
use clap::{CommandFactory, Parser, Subcommand};

use affected::Krate;
use depinfo::Artifact;
use deps::Features;
use range::Range;
use repo::Workspace;
use unit::{Extra, Tally, Tests, Unit, Verdict};

#[derive(Parser)]
#[command(
    name = "one-unit",
    version,
    about,
    after_help = "Exit codes: 0 passed, 1 failed, 2 bad usage, 125 can't tell (no such test or crate, it \
                  didn't build, `affected` has nothing to vouch for, or `--range` has no answer). \
                  `git bisect run` skips a commit on 125."
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run one test or several, named as nextest prints them: `one-unit test app::e2e serves_http`.
    Test {
        /// `crate`, `crate::test_target` or `crate::bin/name`. Or `-`, to read the tests from stdin, one `unit name` a
        /// line: `cargo nextest list -T oneline | one-unit test -`. Left out with `--stress` or `--leak-check`, which run
        /// the whole workspace.
        #[arg(required_unless_present_any = ["stress", "leak_check"], conflicts_with_all = ["stress", "leak_check"])]
        unit: Option<Source>,
        /// The test's full path, such as `stats::tests::parses_durations`. Several run in one process.
        #[arg(conflicts_with_all = ["stress", "leak_check"])]
        names: Vec<String>,
        /// How many units of a list to run at the same time [default: one for each core, and fewer on Linux when free
        /// memory is short].
        #[arg(long, value_name = "N", conflicts_with_all = ["range", "stress", "leak_check"])]
        jobs: Option<NonZeroUsize>,
        /// Find the commit that broke it: run it at `good`, then at each first-parent commit up to `bad` (`HEAD` if left
        /// out), in a worktree of its own, until one fails.
        #[arg(long, value_name = "GOOD..BAD", conflicts_with_all = ["stress", "leak_check"])]
        range: Option<Range>,
        /// Run the tests on a host overloaded on purpose, so load flakes show here: the whole workspace, twice, under a
        /// burner. Takes cargo arguments after `--`; `STRESS_FACTOR`, `NEXTEST_FACTOR`, `STRESS_RUNS` and `STRESS_TIMEOUT`
        /// tune it.
        #[arg(long, conflicts_with = "leak_check")]
        stress: bool,
        /// Run the tests of the whole workspace and fail if they leave files in the temp directories or processes
        /// behind. Takes cargo arguments after `--`; `--prefix` narrows what counts as left behind.
        #[arg(long)]
        leak_check: bool,
        /// What a leftover in the temp directories is named [default: any new entry]. Repeatable.
        #[arg(long, value_name = "PREFIX", requires = "leak_check")]
        prefix: Vec<String>,
        /// More arguments for cargo, such as `--features postgres`. After another `--`, flags for the test harness, such
        /// as `--nocapture`.
        #[arg(last = true)]
        cargo: Vec<OsString>,
    },
    /// The gates to pass before a push: format, clippy, dependency policy and the tests.
    Check {
        /// Leave out the tests.
        #[arg(long)]
        no_test: bool,
        /// Make room first: no incremental output or debuginfo, fewer jobs, and fail before a build fills the disk.
        #[arg(long)]
        low_disk: bool,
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
    /// Check what a change touched: clippy its crates and the crates that use them, then test its crates.
    Affected {
        /// A commit, branch or tag; the change is everything since its merge base with HEAD, and the
        /// working tree.
        base: String,
        /// A file, or everything under a directory, that can't affect any crate: a path from the git
        /// top level, in no crate, in one cargo doesn't load, or of a source file nothing compiles. Repeatable. Adds to
        /// `ignore` in the root `Cargo.toml`, see the README.
        #[arg(long, value_name = "PATH", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        ignore: Vec<String>,
        /// Turn on every feature of every crate, for the graph, clippy and the tests.
        #[arg(long)]
        all_features: bool,
        /// Run the tests with `cargo nextest run`, only those this nextest filterset matches: `-E <EXPR>`. A filterset that
        /// matches no test, or that nextest rejects, is 125.
        #[arg(long, value_name = "EXPR", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        filterset: Option<String>,
    },
    /// Run named checks and report each one, in the order given, with its output and how long it took.
    Run {
        /// Run them at the same time; without it, one after another.
        #[arg(long)]
        parallel: bool,
        /// `name=command`, each command a string for the shell, such as `lint=cargo clippy`.
        #[arg(value_name = "NAME=COMMAND", required = true)]
        checks: Vec<String>,
    },
    /// The local gate: the steps a change needs, fastest first, stopping at the first failure.
    Prepush {
        /// Only the quick steps, still change-aware.
        #[arg(long, conflicts_with = "all")]
        quick: bool,
        /// Every step, whatever changed.
        #[arg(long)]
        all: bool,
        /// Print the steps it would run, and run nothing.
        #[arg(long)]
        plan: bool,
        /// What the change is against [default: the `base` in the config, else origin/main].
        #[arg(long, value_name = "REF")]
        base: Option<String>,
    },
    /// The steps a change needs, one a line, and run nothing.
    Plan {
        /// What the change is against [default: the `base` in the config, else origin/main].
        #[arg(long, value_name = "REF")]
        base: Option<String>,
    },
    /// Git hooks.
    Hook {
        #[command(subcommand)]
        command: HookCmd,
    },
}

#[derive(Subcommand)]
enum HookCmd {
    /// Point git at .githooks/ and put the pre-push hook there.
    Install {
        /// Replace a hook that is there and different.
        #[arg(long)]
        force: bool,
        /// What the hook runs, if not `one-unit` from PATH.
        #[arg(long, value_name = "PATH")]
        binary: Option<String>,
    },
}

/// Where the tests are named: on the command line, with their unit, or on stdin.
#[derive(Clone)]
enum Source {
    Stdin,
    Unit(Unit),
}

impl FromStr for Source {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        if s == "-" { Ok(Self::Stdin) } else { s.parse().map(Self::Unit) }
    }
}

fn main() -> ExitCode {
    let start = Instant::now();
    match run(Cli::parse().command) {
        Ok(Answered::Verdict(verdict, what)) => {
            say(&format!("{verdict}: {what} ({:.2} s)", start.elapsed().as_secs_f64()));
            ExitCode::from(verdict.code())
        }
        Ok(Answered::Code(code)) => ExitCode::from(code),
        Err(e) => {
            say(&format!("{e:#}"));
            ExitCode::from(Verdict::Unknown("").code())
        }
    }
}

/// What a command came to: a verdict to print, or an exit code it has reported itself.
enum Answered {
    Verdict(Verdict, String),
    Code(u8),
}

impl From<(Verdict, String)> for Answered {
    fn from((verdict, what): (Verdict, String)) -> Self {
        Self::Verdict(verdict, what)
    }
}

/// Nobody reading it doesn't change the answer, so this doesn't panic as `eprintln!` does.
pub(crate) fn say(line: &str) {
    drop(writeln!(std::io::stderr(), "one-unit: {line}"));
}

fn run(command: Cmd) -> anyhow::Result<Answered> {
    match command {
        Cmd::Test { unit, names, jobs, range, cargo, stress, leak_check, prefix } => {
            let extra = Extra::read(cargo).unwrap_or_else(|e| misuse(ErrorKind::ValueValidation, e));
            if stress {
                return stress::run(&extra.cargo).map(Answered::from);
            }
            if leak_check {
                return leak::run(&extra, &prefix).map(Answered::from);
            }
            let names: BTreeSet<String> = names.into_iter().collect();
            let tests = match unit {
                Some(Source::Stdin) if names.is_empty() && range.is_none() => read_stdin()?,
                Some(Source::Stdin) => {
                    misuse(ErrorKind::ArgumentConflict, "`-` reads the tests from stdin, so it takes no name and no --range")
                }
                Some(Source::Unit(_)) if names.is_empty() => misuse(ErrorKind::MissingRequiredArgument, "name at least one test"),
                Some(Source::Unit(unit)) => Tests::from([(unit, names)]),
                None => misuse(ErrorKind::MissingRequiredArgument, "name a unit, or use --stress or --leak-check"),
            };
            let Some(range) = range else { return list::run(&tests, &extra, jobs).map(Answered::from) };
            let Some((unit, names)) = tests.first_key_value().filter(|(_, names)| names.len() == 1) else {
                misuse(ErrorKind::ArgumentConflict, "--range takes one test");
            };
            refuse_paths(&extra.cargo);
            walk(&list::title(unit, names), || test_command(unit, names, &extra), &range).map(Answered::from)
        }
        Cmd::Check { no_test, low_disk } => check::run(!no_test, low_disk).map(Answered::from),
        Cmd::Clippy { package, cargo: extra } => {
            let mut cmd = cargo();
            cmd.args(["clippy", "--all-targets", "-p", &package]).args(extra).args(["--", "-D", "warnings"]);
            Ok((check(cmd, &package)?, format!("clippy {package}")).into())
        }
        Cmd::Doc { package, cargo: extra } => {
            let mut cmd = cargo();
            cmd.args(["doc", "--no-deps", "-p", &package]).args(extra).env("RUSTDOCFLAGS", "-D warnings");
            Ok((check(cmd, &package)?, format!("doc {package}")).into())
        }
        Cmd::Feature { package, feature, cargo: extra } => {
            let mut cmd = cargo();
            cmd.args(["check", "--no-default-features", "-p", &package, "--features", &feature]).args(extra);
            Ok((check(cmd, &package)?, format!("feature {package}/{feature}")).into())
        }
        Cmd::Affected { base, ignore, all_features, filterset } => {
            affected(&base, &ignore, all_features, filterset.as_deref()).map(Answered::from)
        }
        Cmd::Run { parallel, checks } => {
            let checks = run::parse(&checks).unwrap_or_else(|e| misuse(ErrorKind::ValueValidation, e));
            Ok(Answered::Code(run::all(parallel, &checks)?))
        }
        Cmd::Prepush { quick, all, plan, base } => {
            let mode = if all {
                prepush::Mode::All
            } else if quick {
                prepush::Mode::Quick
            } else {
                prepush::Mode::Normal
            };
            gate()?.gate(mode, base.as_deref(), plan).map(Answered::from)
        }
        Cmd::Plan { base } => gate()?.gate(prepush::Mode::Normal, base.as_deref(), true).map(Answered::from),
        Cmd::Hook { command: HookCmd::Install { force, binary } } => prepush::hook_install(force, binary.as_deref()).map(Answered::from),
    }
}

/// The gate's steps and settings, from this workspace's manifest.
fn gate() -> anyhow::Result<prepush::Prepush> {
    let (root, metadata) = repo::workspace_metadata()?;
    prepush::Prepush::read(&metadata, &root)?
        .context("can't tell, no prepush steps: [workspace.metadata.one-unit.prepush] in Cargo.toml, with a `step` list (see the README)")
}

/// The cargo that started us (`cargo run`), else the one on `PATH`.
pub(crate) fn cargo() -> Command {
    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

pub(crate) fn test_command(unit: &Unit, names: &BTreeSet<String>, extra: &Extra) -> Command {
    let mut cmd = cargo();
    // Cargo takes one name itself. With ours there it refuses one among the user's arguments, which would be one more test
    // to run and could stand in for a named one that is missing.
    cmd.arg("test").args(unit.cargo_args()).args(names.first()).args(&extra.cargo);
    cmd.args(["--", "--exact"]).args(names.iter().skip(1)).args(&extra.harness);
    cmd
}

/// Runs one test and passes its output through, reading the harness's own count: a name that
/// matches nothing exits 0 in cargo, and must not pass here. The second part is whether cargo succeeded.
pub(crate) fn stream(mut cmd: Command) -> anyhow::Result<(Tally, bool)> {
    let mut child = cmd.stdout(Stdio::piped()).spawn().context("start cargo")?;
    let mut tally = Tally::default();
    let mut out = std::io::stdout().lock();
    for line in BufReader::new(child.stdout.take().context("cargo's output")?).split(b'\n') {
        let line = line?;
        tally.read(&String::from_utf8_lossy(&line));
        // Nobody reading it doesn't change the answer, and cargo still has to finish.
        drop(out.write_all(&line).and_then(|()| out.write_all(b"\n")));
    }
    Ok((tally, child.wait()?.success()))
}

/// Runs cargo without stdin and returns its output, passing it through as it comes if `live`. The tests can't tell the two
/// apart.
///
/// It ends when cargo does, and not when the pipes close: a process that a test left behind can hold them open for good.
/// When cargo has ended, all that it and the tests wrote is in the pipes, and the mark goes in behind it.
pub(crate) fn output(mut cmd: Command, live: bool) -> anyhow::Result<Output> {
    let (out, mut out_end) = std::io::pipe()?;
    let (err, mut err_end) = std::io::pipe()?;
    cmd.stdin(Stdio::null()).stdout(out_end.try_clone()?).stderr(err_end.try_clone()?);
    let mut child = cmd.spawn().context("start cargo")?;
    // No test can know it. It is short enough to go in whole, whoever else writes.
    let mark = format!("one-unit-{:016x}\n", RandomState::new().build_hasher().finish());
    let mark = mark.as_bytes();
    let (status, stdout, stderr) = std::thread::scope(|scope| {
        let stdout = scope.spawn(|| read_to(mark, out, live.then(std::io::stdout)));
        let stderr = scope.spawn(|| read_to(mark, err, live.then(std::io::stderr)));
        let status = child.wait();
        // Before anything can return: the readers wait for it.
        for end in [&mut out_end, &mut err_end] {
            // What a test started can have made the pipe non-blocking, and then a full one is an error. On any other, the
            // reader is gone.
            while end.write_all(mark).is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock) {
                std::thread::yield_now();
            }
        }
        (status, stdout.join(), stderr.join())
    });
    let read = |bytes: std::thread::Result<std::io::Result<Vec<u8>>>| {
        bytes.map_err(|_| anyhow::anyhow!("a thread panicked"))?.context("read cargo's output")
    };
    Ok(Output { status: status?, stdout: read(stdout)?, stderr: read(stderr)? })
}

fn read_to(mark: &[u8], pipe: PipeReader, mut live: Option<impl Write>) -> std::io::Result<Vec<u8>> {
    let mut pipe = BufReader::new(pipe);
    let mut all = Vec::new();
    loop {
        let start = all.len();
        let n = pipe.read_until(b'\n', &mut all)?;
        // Its line can begin with the end of an output that has no newline.
        let end = all.ends_with(mark);
        if end {
            all.truncate(all.len() - mark.len());
        }
        if let Some(to) = &mut live {
            // Nobody reading it doesn't change the answer.
            drop(to.write_all(&all[start..]).and_then(|()| to.flush()));
        }
        if end || n == 0 {
            return Ok(all);
        }
    }
}

/// Prints each command's whole output, with nothing in between.
pub(crate) fn show(outputs: &[Output]) {
    let mut stdout = std::io::stdout().lock();
    for out in outputs {
        // Nobody reading it doesn't change the answer.
        drop(std::io::stderr().write_all(&out.stderr));
        drop(stdout.write_all(&out.stdout).and_then(|()| stdout.flush()));
    }
}

fn misuse(kind: ErrorKind, why: impl std::fmt::Display) -> ! {
    Cli::command().error(kind, why).exit()
}

fn read_stdin() -> anyhow::Result<Tests> {
    let list = std::io::read_to_string(std::io::stdin()).context("can't tell, can't read the tests from stdin")?;
    let tests = unit::read_list(&list).unwrap_or_else(|e| misuse(ErrorKind::ValueValidation, e));
    anyhow::ensure!(!tests.is_empty(), "can't tell, stdin names no test");
    Ok(tests)
}

/// Bad usage with `--range`: these would have every commit test the same tree, or build into the same folder as it.
fn refuse_paths(extra: &[OsString]) {
    let flags = ["--manifest-path", "--target-dir"];
    let given = |flag: &&str| extra.iter().any(|arg| arg.to_string_lossy().split('=').next() == Some(flag));
    if let Some(flag) = flags.iter().find(|flag| given(flag)) {
        let why = format!("{flag} can't go with --range, which has its own directories: start one-unit in the directory you want instead");
        misuse(ErrorKind::ArgumentConflict, why);
    }
}

/// Runs the test at each commit of the range, oldest first, up to the first that fails. Only that one's output is shown.
fn walk(what: &str, command: impl Fn() -> Command, range: &Range) -> anyhow::Result<(Verdict, String)> {
    let commits = repo::commits(range)?;
    let prefix = repo::prefix()?;
    // Not the checkout's own: an old commit's binary would replace the current one.
    let tree = repo::Worktree::new(&repo::target_dir()?.join("one-unit-range"))?;
    let mut seen = Vec::new();
    for commit in commits {
        let start = Instant::now();
        tree.check_out(&commit.sha)?;
        let dir = tree.dir.join(&prefix);
        let verdict = if dir.is_dir() {
            let mut cmd = command();
            for var in repo::GIT_ENV {
                cmd.env_remove(var);
            }
            // Both: a `build.build-dir` in the user's configuration would take part of it elsewhere.
            cmd.env("CARGO_TARGET_DIR", &tree.build).env("CARGO_BUILD_BUILD_DIR", &tree.build);
            let out = cmd.current_dir(dir).output().context("start cargo")?;
            let verdict = Tally::of(&out.stdout).verdict(out.status.success(), 1);
            if verdict == Verdict::Failed {
                show(&[out]);
            }
            verdict
        } else {
            Verdict::Unknown("it doesn't have this directory")
        };
        say(&format!("{} {verdict} ({:.2} s) {}", commit.short, start.elapsed().as_secs_f64(), commit.subject));
        let failed = verdict == Verdict::Failed;
        seen.push((commit.short, verdict));
        if failed {
            break;
        }
    }
    range::summary(what, &seen)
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

/// Runs cargo and returns what it compiled, now or before. The user sees what they would without the JSON: what cargo
/// says on stderr, and on stdout what a macro printed.
fn compile(mut cmd: Command) -> anyhow::Result<(ExitStatus, Vec<Artifact>)> {
    let mut child = cmd.stdout(Stdio::piped()).spawn().context("start cargo")?;
    let read = |child: &mut Child| -> anyhow::Result<Vec<Artifact>> {
        let mut artifacts = Vec::new();
        for line in BufReader::new(child.stdout.take().context("cargo's output")?).split(b'\n') {
            let mut line = line?;
            match serde_json::from_slice::<serde_json::Value>(&line) {
                Ok(message) if message["reason"].is_string() => artifacts.extend(depinfo::artifact(&message)),
                _ => {
                    line.push(b'\n');
                    // Nobody reading it doesn't change the answer, and cargo still has to finish.
                    drop(std::io::stdout().write_all(&line));
                }
            }
        }
        Ok(artifacts)
    };
    match read(&mut child) {
        Ok(artifacts) => Ok((child.wait()?, artifacts)),
        Err(e) => {
            // Not left running after we are gone.
            drop(child.kill());
            drop(child.wait());
            Err(e)
        }
    }
}

/// Clippy for these crates, or their tests: under nextest, those that the filterset matches.
fn step<'a>(verb: &str, crates: impl IntoIterator<Item = &'a Krate>, all_features: bool, filterset: Option<&str>) -> Command {
    let mut cmd = cargo();
    let nextest = filterset.filter(|_| verb == "test");
    cmd.args(match (verb, nextest) {
        ("clippy", _) => &["clippy", "--all-targets"][..],
        (_, None) => &["test", "--no-fail-fast"],
        (_, Some(_)) => &["nextest", "run", "--no-fail-fast"],
    });
    cmd.args(all_features.then_some("--all-features"));
    cmd.args(crates.into_iter().flat_map(|k| ["-p", &k.id]));
    if verb == "clippy" {
        // Not `--no-deps`: cargo would then reuse what it built of a crate without linting it.
        cmd.args(["--message-format", "json-render-diagnostics", "--", "-D", "warnings"]);
    }
    if let Some(expr) = nextest {
        // Its default lets a filterset that matches nothing pass.
        cmd.args(["--no-tests=fail", "-E", expr]);
    }
    cmd
}

/// Whether a step passed. Cargo that never got to compile is not a crate that failed, nor is a nextest that is missing or
/// that the filterset left nothing to run.
fn passed(verb: &str, status: ExitStatus, filterset: Option<&str>) -> anyhow::Result<bool> {
    if !status.success() {
        // `cargo clippy` starts another cargo, and exits with 255 when that one is killed.
        let killed = status.code().is_none() || (verb == "clippy" && status.code() == Some(255));
        anyhow::ensure!(!killed, "can't tell, cargo was killed ({verb})");
        if verb == "clippy" {
            let clippy = cargo().args(["clippy", "--version"]).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
            anyhow::ensure!(clippy.success(), "can't tell, clippy isn't installed");
        }
        if verb == "test" && filterset.is_some() {
            let nextest = cargo().args(["nextest", "--version"]).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
            anyhow::ensure!(nextest.success(), "can't tell, cargo-nextest isn't installed");
            // nextest's exit code for "no tests to run".
            anyhow::ensure!(status.code() != Some(4), "can't tell, the filterset matches no test");
            // Its exit code for a filterset it rejects: a syntax error, but also a `binary()` or `package()` that this commit
            // doesn't have. The code can't tell them apart.
            anyhow::ensure!(status.code() != Some(94), "can't tell, nextest rejects the filterset");
        }
    }
    Ok(status.success())
}

/// `text` as one word of a shell, so that the line it is in can be pasted back.
pub(crate) fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn names<'a>(crates: impl IntoIterator<Item = &'a Krate>) -> String {
    crates.into_iter().map(|k| k.name.as_str()).collect::<Vec<_>>().join(", ")
}

/// The features of every package in a build of the whole workspace, at the merge base and now.
fn features_around(workspace: &Workspace, top: &Path, merge_base: &str, files: &[PathBuf]) -> anyhow::Result<(Features, Features)> {
    std::thread::scope(|scope| {
        let now = scope.spawn(|| workspace.features(None));
        let before = workspace.features_before(top, merge_base, files);
        Ok((before?, now.join().map_err(|_| anyhow::anyhow!("reading the features panicked"))??))
    })
}

/// Clippy, then test, the members that use a package whose features changed, and that the tests in `steps` weren't run for.
/// `steps` have passed. `None` if there is no such member.
fn recheck(
    workspace: &Workspace,
    (before, whole): &(Features, Features),
    steps: &[(&str, Vec<Krate>); 2],
    filterset: Option<&str>,
) -> anyhow::Result<Option<(Verdict, String)>> {
    let nodes = &workspace.nodes;
    let moved = &affected::refeatured(nodes, whole, before);
    let mut shared = affected::who_uses(nodes, moved);
    shared.retain(|k| !steps[1].1.contains(k));
    if shared.is_empty() {
        return Ok(None);
    }
    say(&format!("features changed of {}, used by {}", names(moved.iter().map(|&i| &nodes[i].krate)), names(&shared)));
    // The packages that a step builds with other features than the whole workspace does.
    let others = |crates: &BTreeSet<Krate>| -> anyhow::Result<BTreeSet<usize>> {
        Ok(affected::refeatured(nodes, &workspace.features(Some(crates)).context("can't tell")?, whole))
    };
    let mut helpers = BTreeSet::new();
    for (verb, done) in steps {
        let done = done.iter().cloned().collect();
        let mut crates = &shared - &done;
        if crates.len() < shared.len() && !others(&done)?.is_disjoint(moved) {
            crates.clone_from(&shared);
        }
        if crates.is_empty() {
            continue;
        }
        // Alone they would pass without the feature that the change turned on.
        crates.extend(affected::who_uses(nodes, &(&others(&crates)? & moved)));
        loop {
            let mut cmd = step(verb, &crates, workspace.all_features, filterset);
            let status = if *verb == "clippy" { compile(cmd)?.0 } else { cmd.status().context("start cargo")? };
            if passed(verb, status, filterset)? {
                break;
            }
            // One of them can use a feature that only some other crate asks for. That isn't the change's fault, so it has to fail
            // with that crate too.
            let more = &affected::who_uses(nodes, &others(&crates)?) - &crates;
            if more.is_empty() {
                return Ok(Some((Verdict::Failed, format!("{verb} {}", names(&crates)))));
            }
            say(&format!("{verb} again with {}, for the features of the whole workspace", names(&more)));
            crates.extend(more);
        }
        helpers.extend(&crates - &shared);
    }
    let with = if helpers.is_empty() { String::new() } else { format!(" (built with {})", names(&helpers)) };
    Ok(Some((Verdict::Passed, format!("clippy and test {}{with}", names(&shared)))))
}

/// Clippy the changed crates and their dependents, then test the changed ones; the first step to fail ends it. Only then the
/// members that a changed feature reaches, so that nothing which is there for them can hide a failure.
/// A passing run still says so when a changed file is one that no step covers, or a source file that nothing compiled.
fn affected(base: &str, ignore: &[String], all_features: bool, filterset: Option<&str>) -> anyhow::Result<(Verdict, String)> {
    let top = PathBuf::from(repo::git(Path::new("."), &["rev-parse", "--show-toplevel"])?.trim_end().to_owned()).canonicalize()?;
    // First: resolving can rewrite `Cargo.lock`, which is then a change.
    let workspace = repo::workspace(&top, all_features)?;
    let (root, nodes) = (&workspace.root, &workspace.nodes);
    let merge_base = repo::merge_base(&top, base)?;
    let files = repo::changed_files(&top, &merge_base)?;
    anyhow::ensure!(!files.is_empty(), "can't tell, nothing changed since the merge base of {base}");
    let filter = filterset.map_or_else(String::new, |expr| format!(" --filterset {}", quoted(expr)));
    let what = format!("affected {base}{}{filter}", if all_features { " --all-features" } else { "" });

    let lists = repo::lists(&top, &merge_base, &workspace, &files, ignore)?;
    let narrowed = repo::narrow(&top, &merge_base, root, nodes, &files);
    let plan = affected::plan(root, nodes, &files, &narrowed, &repo::manifest_dirs(&top, &files), &lists);
    let shown =
        |files: &[&Path]| files.iter().map(|f| f.strip_prefix(&top).unwrap_or(f).display().to_string()).collect::<Vec<_>>().join(", ");
    if !lists.edited.is_empty() {
        let manifests = shown(&lists.edited.iter().map(PathBuf::as_path).collect::<Vec<_>>());
        say(&format!("this change edits the list in {manifests}, so it excuses no file yet"));
    }
    if !plan.outside.is_empty() {
        eprintln!("one-unit: not in any crate: {}", shown(&plan.outside.iter().map(PathBuf::as_path).collect::<Vec<_>>()));
    }

    // Clippy type-checks the dependents too, and in one run, so nothing is built a second time for them.
    let steps = [("clippy", [&plan.changed[..], &plan.dependents].concat()), ("test", plan.changed.clone())];
    let mut linted = Vec::new();
    let (mut unread, mut untested) = (BTreeSet::new(), BTreeSet::new());
    for (verb, crates) in steps.iter().filter(|(_, crates)| !crates.is_empty()) {
        let mut cmd = step(verb, crates, all_features, filterset);
        let status = if *verb == "clippy" {
            let (status, artifacts) = compile(cmd)?;
            linted = artifacts;
            if status.success() {
                unread = repo::unread(root, &plan.sources, &linted.iter().collect::<Vec<_>>());
            }
            status
        } else if !all_features && !plan.dependents.is_empty() && linted.iter().any(|a| !a.features.is_empty()) {
            // Clippy ran with the dependents, and so with the features they ask for. The tests run without.
            // `cargo test`'s build even under nextest: it is the one nextest makes, and the one whose messages are read here.
            let mut no_run = step(verb, crates, all_features, None);
            no_run.args(["--no-run", "--message-format", "json-render-diagnostics"]);
            let (status, built) = compile(no_run)?;
            if status.success() {
                // Named: a file that clippy read with other features than the tests have, and that no test read.
                let other = |a: &&Artifact| !a.no_tests && built.iter().any(|b| a.package == b.package && a.features != b.features);
                let others = repo::unread(root, &plan.sources, &linted.iter().filter(other).collect::<Vec<_>>());
                untested = repo::unread(root, &plan.sources, &built.iter().collect::<Vec<_>>());
                untested.retain(|file| !others.contains(file));
                cmd.status().context("start cargo")?
            } else {
                status
            }
        } else {
            cmd.status().context("start cargo")?
        };
        if !passed(verb, status, filterset)? {
            return Ok((Verdict::Failed, format!("{what}: {verb} {}", names(crates))));
        }
    }

    let mut ran = Vec::new();
    if !plan.changed.is_empty() {
        ran.push(format!("clippy and test {}", names(&plan.changed)));
    }
    if !plan.dependents.is_empty() {
        ran.push(format!("clippy {}", names(&plan.dependents)));
    }
    // Nothing else changes the features of a package. If every member changed, nobody is left to find.
    let mut blind = None;
    if plan.changed.len() < plan.members && files.iter().any(|f| f.ends_with("Cargo.toml") || f.ends_with("Cargo.lock")) {
        match features_around(&workspace, &top, &merge_base, &files) {
            Ok(features) => match recheck(&workspace, &features, &steps, filterset)? {
                Some((Verdict::Passed, which)) => ran.push(format!("for changed features {which}")),
                Some((verdict, which)) => return Ok((verdict, format!("{what}: {which}"))),
                None => {}
            },
            Err(e) => blind = Some(format!("{e:#}")),
        }
    }
    if ran.is_empty() {
        let wide: Vec<_> = plan.workspace_wide.iter().map(PathBuf::as_path).collect();
        let is_ignored = |f: &&Path| !wide.contains(f) && lists.ignore.iter().any(|i| f.starts_with(i));
        let ignored: Vec<_> = files.iter().map(PathBuf::as_path).filter(is_ignored).collect();
        let why = [("workspace-wide", wide), ("ignored", ignored)].into_iter().filter(|(_, files)| !files.is_empty());
        let why = why.map(|(what, files)| format!(" ({what}: {})", shown(&files))).collect::<Vec<_>>().concat();
        anyhow::bail!("can't tell, no changed file belongs to a crate{why}");
    }
    let ran = format!("{what}: {}", ran.join("; "));
    let unchecked = plan.unchecked();
    let untested: Vec<&Path> = untested.difference(&unread).map(PathBuf::as_path).filter(|f| !unchecked.contains(f)).collect();
    let unread: Vec<&Path> = unread.iter().map(PathBuf::as_path).filter(|f| !unchecked.contains(f)).collect();
    let mut reasons = Vec::new();
    if !unchecked.is_empty() {
        reasons.push(format!("{} changed and no step covers it", shown(&unchecked)));
    }
    if !unread.is_empty() {
        let hint = if all_features { "" } else { " (try --all-features)" };
        reasons.push(format!("{} changed and nothing compiled it{hint}", shown(&unread)));
    }
    if !untested.is_empty() {
        let why = "changed and the tests ran without it, behind a feature only a dependent turns on (try --all-features)";
        reasons.push(format!("{} {why}", shown(&untested)));
    }
    if let Some(why) = blind {
        reasons.push(format!("the features before the change can't be read, so it can break a crate that only shares a dependency: {why}"));
    }
    anyhow::ensure!(reasons.is_empty(), "can't tell, {} ({ran})", reasons.join("; "));
    Ok((Verdict::Passed, ran))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(cmd: &Command) -> Vec<String> {
        cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn a_filterset_is_quoted_for_a_shell() {
        assert_eq!(quoted("test(a)"), "'test(a)'");
        assert_eq!(quoted("test(it's)"), r"'test(it'\''s)'");
        assert_eq!(quoted(""), "''");
    }

    #[test]
    fn the_filterset_goes_to_nextest_after_the_crates() {
        let crates = [Krate { name: "a".into(), id: "path+file:///a#0.1.0".into() }, Krate { name: "b".into(), id: "b@0.1.0".into() }];
        let ids = ["-p", "path+file:///a#0.1.0", "-p", "b@0.1.0"];
        // Without one, what it ran before.
        assert_eq!(args(&step("test", &crates, false, None)), [&["test", "--no-fail-fast"][..], &ids].concat());
        assert_eq!(args(&step("test", &crates, true, None)), [&["test", "--no-fail-fast", "--all-features"][..], &ids].concat());
        let expr = "not (binary(e2e) & test(/^release_/))";
        assert_eq!(
            args(&step("test", &crates, true, Some(expr))),
            [&["nextest", "run", "--no-fail-fast", "--all-features"][..], &ids, &["--no-tests=fail", "-E", expr]].concat()
        );
        // Clippy has no tests to filter.
        assert_eq!(args(&step("clippy", &crates, false, Some(expr))), args(&step("clippy", &crates, false, None)));
    }
}
