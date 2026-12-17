//! Runs the tests and fails if they leave files or processes behind.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::Context;
use rustix::process::{Pid, Signal, kill_process};

use crate::unit::{Extra, Verdict};
use crate::{cargo, say};

/// The tests of the whole workspace, under a leak check.
pub(crate) fn run(extra: &Extra, prefixes: &[String]) -> anyhow::Result<(Verdict, String)> {
    let dirs = dirs();
    let before = entries(&dirs, prefixes);
    let mut cmd = tests(extra);
    let session = Session::start(&mut cmd);
    let status = cmd.status().context("start cargo")?;
    // Everything a test left behind keeps the session's id, even when it let go of the output.
    let leaked = session.map_or_else(Vec::new, Session::stop);
    let after = entries(&dirs, prefixes);
    let new: Vec<String> = after.difference(&before).map(|path| path.display().to_string()).collect();

    let mut left = Vec::new();
    if !new.is_empty() {
        left.push(format!("left behind: {}", new.join(", ")));
    }
    if !leaked.is_empty() {
        left.push(format!("still running (killed): {}", leaked.join(", ")));
    }
    if !left.is_empty() {
        return Ok((Verdict::Failed, format!("leak-check: {}", left.join("; "))));
    }
    if !status.success() {
        let code = status.code().map_or_else(|| "signal".to_owned(), |code| code.to_string());
        return Ok((Verdict::Failed, format!("leak-check: the tests failed (exit {code})")));
    }
    say("leak-check: nothing left behind");
    Ok((Verdict::Passed, "leak-check".into()))
}

/// The test command: nextest over the workspace, or the standard harness.
fn tests(extra: &Extra) -> Command {
    let mut cmd = cargo();
    if installed("cargo-nextest") {
        cmd.args(["nextest", "run", "--workspace"]).args(&extra.cargo);
    } else {
        cmd.args(["test", "--workspace"]).args(&extra.cargo);
        if !extra.harness.is_empty() {
            cmd.arg("--").args(&extra.harness);
        }
    }
    cmd
}

fn installed(tool: &str) -> bool {
    Command::new(tool).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
}

/// Where a test's temporary files go: this process's temp directory, and `/tmp`.
fn dirs() -> Vec<PathBuf> {
    let mut dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for dir in [std::env::var_os("TMPDIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from), PathBuf::from("/tmp")] {
        // A symlink (macOS: /tmp is private/tmp) is followed, so the two are one.
        dirs.insert(dir.canonicalize().unwrap_or(dir));
    }
    dirs.into_iter().collect()
}

/// The entries of `dirs` whose name starts with one of `prefixes`, or all of them when there is none.
fn entries(dirs: &[PathBuf], prefixes: &[String]) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if prefixes.is_empty() || prefixes.iter().any(|prefix| name.starts_with(prefix)) {
                found.insert(entry.path());
            }
        }
    }
    found
}

/// The session the command runs in, so that a process a test orphaned can be found: on Linux, where `setsid` and
/// `ps -o sid` are. Elsewhere only the directories are checked, as the script did on macOS.
struct Session {
    sid: PathBuf,
}

impl Session {
    fn start(cmd: &mut Command) -> Option<Self> {
        if !installed("setsid") || !Command::new("ps").args(["-o", "sid=", "-p", "1"]).output().is_ok_and(|out| out.status.success()) {
            return None;
        }
        #[expect(clippy::disallowed_methods, reason = "a session id file for the child, beside the command's own temporary files")]
        let sid = std::env::temp_dir().join(format!("one-unit-{}.sid", std::process::id()));
        // `setsid` forks when it is already a group leader, so the new sh writes the new session's id, then becomes
        // the command. --wait keeps our exit status the command's.
        let mut wrapped = Command::new("setsid");
        wrapped.args(["--wait", "sh", "-c", "ps -o sid= -p $$ > \"$0\"; exec \"$@\"", &sid.to_string_lossy()]);
        wrapped.arg(cmd.get_program()).args(cmd.get_args()).stdin(Stdio::null());
        *cmd = wrapped;
        Some(Self { sid })
    }

    /// What is still in the session, as `ps` prints it, killed so one check doesn't feed the next.
    fn stop(self) -> Vec<String> {
        let sid = fs::read_to_string(&self.sid).ok().map(|sid| sid.trim().to_owned()).filter(|sid| !sid.is_empty());
        drop(fs::remove_file(&self.sid));
        let Some(sid) = sid else {
            say("leak-check: couldn't read the session id");
            return Vec::new();
        };
        let mut leaked = Vec::new();
        for (pid, args) in members(&sid) {
            if let Some(pid) = Pid::from_raw(pid) {
                let _ = kill_process(pid, Signal::KILL);
            }
            leaked.push(format!("{pid} {args}").trim_end().to_owned());
        }
        leaked
    }
}

/// The processes still in session `sid`, zombies left out, with their arguments.
fn members(sid: &str) -> Vec<(i32, String)> {
    let Ok(out) = Command::new("ps").args(["-e", "-o", "sid=,stat=,pid=,args="]).output() else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut found = Vec::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let (Some(session), Some(state), Some(pid)) = (words.next(), words.next(), words.next()) else {
            continue;
        };
        let Ok(pid) = pid.parse() else {
            continue;
        };
        if session != sid || state.starts_with('Z') {
            continue;
        }
        found.push((pid, words.collect::<Vec<_>>().join(" ").trim_end().to_owned()));
    }
    found
}
