//! Runs the tests on a host overloaded on purpose, so load flakes show here and not by accident in CI.

use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context;
use rustix::process::Signal;

use crate::proc;
use crate::unit::Verdict;
use crate::{cargo, say};

/// The stress run: both test runners under a burner, `STRESS_RUNS` times.
pub(crate) fn run(args: &[OsString]) -> anyhow::Result<(Verdict, String)> {
    let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let factor = number("STRESS_FACTOR", 16)?;
    let nextest_factor = number("NEXTEST_FACTOR", 4)?;
    let runs = number("STRESS_RUNS", 1)?;
    let limit = limit();

    // Build first, unloaded: the load is for the tests, not the compiler.
    say("building first, without the load");
    let mut build = cargo();
    build.args(["test", "--locked", "--no-run"]).args(args);
    anyhow::ensure!(build.status().context("start cargo")?.success(), "the build failed");

    let nextest = installed("cargo-nextest");
    let mut failed = false;
    for one in 1..=runs {
        let burner = Burner::start(cores);
        say(&format!("run {one}/{runs} pass 1: cargo test, {} threads on {cores} cores", cores * factor));
        let mut test = cargo();
        test.args(["test", "--locked"]).args(args).args(["--", &format!("--test-threads={}", cores * factor)]);
        failed |= !within(&mut test, limit)?;
        if nextest {
            say(&format!("run {one}/{runs} pass 2: nextest, {} threads on {cores} cores", cores * nextest_factor));
            let mut test = cargo();
            test.args(["nextest", "run", "--locked", "--no-fail-fast", &format!("--test-threads={}", cores * nextest_factor)]).args(args);
            failed |= !within(&mut test, limit)?;
        } else {
            say("cargo-nextest isn't installed: skipping pass 2");
        }
        drop(burner);
    }
    Ok(if failed { (Verdict::Failed, "stress: a pass failed".into()) } else { (Verdict::Passed, format!("stress: {runs} run(s)")) })
}

fn within(cmd: &mut Command, limit: Duration) -> anyhow::Result<bool> {
    let mut child = proc::spawn(cmd).context("start cargo")?;
    proc::run_within(&mut child, limit).context("wait for cargo")
}

fn installed(tool: &str) -> bool {
    Command::new(tool).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
}

/// A positive number from the environment, or the default.
fn number(name: &str, default: usize) -> anyhow::Result<usize> {
    let Some(text) = std::env::var_os(name) else { return Ok(default) };
    let text = text.to_string_lossy();
    let n: usize = text.parse().with_context(|| format!("{name} isn't a number: {text}"))?;
    anyhow::ensure!(n > 0, "{name} has to be a positive number");
    Ok(n)
}

/// `STRESS_TIMEOUT`, as `90s`, `30m` or `2h`, or seconds without a unit.
fn limit() -> Duration {
    let text = std::env::var("STRESS_TIMEOUT").unwrap_or_else(|_| "30m".into());
    duration(&text).unwrap_or(Duration::from_mins(30))
}

fn duration(text: &str) -> Option<Duration> {
    let at = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    let n: u64 = text.get(..at)?.parse().ok()?;
    let seconds = match &text[at..] {
        "" | "s" => n,
        "m" => n * 60,
        "h" => n * 60 * 60,
        _ => return None,
    };
    Some(Duration::from_secs(seconds))
}

/// The load the tests run under: `stress-ng` when it is installed, else busy and forking threads.
struct Burner {
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
    tool: Option<Child>,
}

impl Burner {
    fn start(cores: usize) -> Self {
        let mut burner = Self { stop: Arc::new(AtomicBool::new(false)), threads: Vec::new(), tool: None };
        let mut tool = Command::new("stress-ng");
        tool.args(["--cpu", &(cores * 2).to_string(), "--fork", &cores.to_string(), "--quiet"]);
        match proc::spawn(&mut tool) {
            Ok(child) => {
                burner.tool = Some(child);
                say(&format!("burner: stress-ng --cpu {} --fork {cores}", cores * 2));
            }
            Err(_) => burner.spin(cores),
        }
        burner
    }

    fn spin(&mut self, cores: usize) {
        for _ in 0..cores * 2 {
            let stop = Arc::clone(&self.stop);
            self.threads.push(std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    std::hint::black_box(std::hint::black_box(0u64).wrapping_add(1));
                }
            }));
        }
        for _ in 0..cores {
            let stop = Arc::clone(&self.stop);
            self.threads.push(std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let _ = Command::new("/bin/true").stdout(Stdio::null()).stderr(Stdio::null()).status();
                }
            }));
        }
        say(&format!("burner: {} busy loops + {cores} fork loops (install stress-ng for a stronger one)", cores * 2));
    }
}

impl Drop for Burner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        if let Some(mut tool) = self.tool.take() {
            proc::signal_group(&tool, Signal::TERM);
            let _ = proc::run_within(&mut tool, Duration::from_secs(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_read_as_timeout_writes_them() {
        assert_eq!(duration("30m"), Some(Duration::from_mins(30)));
        assert_eq!(duration("90s"), Some(Duration::from_secs(90)));
        assert_eq!(duration("2h"), Some(Duration::from_hours(2)));
        assert_eq!(duration("45"), Some(Duration::from_secs(45)));
        assert_eq!(duration("10x"), None);
        assert_eq!(duration("m"), None);
    }

    #[test]
    fn a_burner_burns_and_then_stops() {
        let burner = Burner::start(1);
        std::thread::park_timeout(Duration::from_millis(50));
        drop(burner);
    }
}
