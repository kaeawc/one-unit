//! The gates to pass before a push, in one command: format, clippy, dependency policy, tests.

use std::process::{Command, Stdio};

use anyhow::Context;

use crate::unit::Verdict;
use crate::{cargo, say};

/// The steps, in order, and what they are.
pub(crate) fn run(test: bool, low_disk: bool) -> anyhow::Result<(Verdict, String)> {
    let disk = low_disk.then(Disk::now).transpose()?;
    if let Some(disk) = &disk {
        say(&format!("low disk: on, {} GB free", disk.gb()));
    }
    let mut ran = Vec::new();
    for (name, mut cmd) in steps(test) {
        if let Some(disk) = &disk {
            disk.room()?;
            apply_low_disk(&mut cmd);
        }
        say(&format!("== {name}"));
        let status = cmd.status().with_context(|| format!("start {name}"))?;
        if !status.success() {
            return Ok((Verdict::Failed, name.to_owned()));
        }
        ran.push(name);
    }
    Ok((Verdict::Passed, format!("check: {}", ran.join(", "))))
}

fn steps(test: bool) -> Vec<(&'static str, Command)> {
    let mut steps = vec![
        ("fmt", cargo_with(&["fmt", "--all", "--check"])),
        ("clippy", cargo_with(&["clippy", "--all-targets", "--", "-D", "warnings"])),
    ];
    if installed("cargo-deny") {
        steps.push(("deny", cargo_with(&["deny", "check"])));
    } else {
        say("deny skipped (cargo-deny isn't installed)");
    }
    if test {
        if installed("cargo-nextest") {
            steps.push(("test", cargo_with(&["nextest", "run"])));
        } else {
            steps.push(("test", cargo_with(&["test"])));
        }
    }
    steps
}

fn cargo_with(args: &[&str]) -> Command {
    let mut cmd = cargo();
    cmd.args(args);
    cmd
}

fn installed(tool: &str) -> bool {
    Command::new(tool).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
}

/// The room a build has, and what a low-disk build does without.
struct Disk {
    free_kb: u64,
}

impl Disk {
    fn now() -> anyhow::Result<Self> {
        let out = Command::new("df").args(["-k", "."]).output().context("start df")?;
        anyhow::ensure!(out.status.success(), "can't tell, df failed");
        let text = String::from_utf8_lossy(&out.stdout);
        // The line after the header: filesystem, blocks, used, available, ...
        let free_kb = text
            .lines()
            .nth(1)
            .and_then(|line| line.split_whitespace().nth(3))
            .and_then(|kb| kb.parse().ok())
            .context("can't tell, df printed something else")?;
        Ok(Self { free_kb })
    }

    /// The free space, in GB, with one decimal.
    fn gb(&self) -> String {
        let tenths = self.free_kb.saturating_mul(10) / (1024 * 1024);
        format!("{}.{}", tenths / 10, tenths % 10)
    }

    /// A build needs a few GB: fail before one fills the disk instead of in the middle of a link.
    fn room(&self) -> anyhow::Result<()> {
        const NEED_KB: u64 = 2 * 1024 * 1024;
        anyhow::ensure!(
            self.free_kb >= NEED_KB,
            "{} GB free, need {} GB: clean the target directory first",
            self.gb(),
            NEED_KB / (1024 * 1024)
        );
        Ok(())
    }
}

/// No incremental output or debuginfo, and no more jobs than the memory fits.
fn apply_low_disk(cmd: &mut Command) {
    cmd.env("CARGO_INCREMENTAL", "0").env("CARGO_PROFILE_DEV_DEBUG", "0").env("CARGO_PROFILE_TEST_DEBUG", "0");
    if let Some(jobs) = jobs() {
        cmd.env("CARGO_BUILD_JOBS", jobs.to_string());
    }
}

/// One job for each core, and at most one for each 2 GB of memory.
fn jobs() -> Option<usize> {
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let memory = memory_kb().map(|kb| usize::try_from(kb / (2 * 1024 * 1024)).unwrap_or(1))?;
    Some(cores.min(memory).max(1))
}

/// The memory a build can have, in kB: what is available on Linux, all of it on macOS.
fn memory_kb() -> Option<u64> {
    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        return meminfo.lines().find_map(|line| line.strip_prefix("MemAvailable:")?.strip_suffix("kB"))?.trim().parse().ok();
    }
    let out = Command::new("sysctl").args(["-n", "hw.memsize"]).output().ok()?;
    String::from_utf8(out.stdout).ok()?.trim().parse::<u64>().ok().map(|bytes| bytes / 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_steps_are_format_clippy_deny_and_tests() {
        let names = |test: bool| steps(test).iter().map(|(name, _)| *name).collect::<Vec<_>>();
        let without_deny: Vec<_> = names(true).into_iter().filter(|name| *name != "deny").collect();
        assert_eq!(without_deny, ["fmt", "clippy", "test"]);
        assert!(!names(false).contains(&"test"));
    }

    #[test]
    fn a_disk_with_less_than_two_gb_has_no_room() {
        assert!(Disk { free_kb: 2 * 1024 * 1024 }.room().is_ok());
        let err = Disk { free_kb: 1024 * 1024 }.room().unwrap_err().to_string();
        assert!(err.contains("1.0 GB free, need 2 GB"), "{err}");
    }

    #[test]
    fn jobs_fit_the_memory() {
        if let Some(jobs) = jobs() {
            assert!(jobs >= 1);
        }
    }
}
