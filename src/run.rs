//! Runs named checks, at the same time or one after another, and reports each in the order given.

use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Context;
use rustix::process::Signal;
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::proc;

/// One check: the name it is reported by, and a command for the shell.
pub(crate) struct Check {
    name: String,
    command: String,
}

/// The `name=command` arguments.
pub(crate) fn parse(args: &[String]) -> anyhow::Result<Vec<Check>> {
    args.iter()
        .map(|arg| {
            let (name, command) = arg.split_once('=').with_context(|| format!("want `name=command`, got `{arg}`"))?;
            anyhow::ensure!(!name.is_empty() && !command.is_empty(), "want `name=command`, got `{arg}`");
            Ok(Check { name: name.into(), command: command.into() })
        })
        .collect()
}

/// Runs every check. The exit code: 0 when all passed, 1 when one failed, 130 or 143 when a signal stopped them.
pub(crate) fn all(parallel: bool, checks: &[Check]) -> anyhow::Result<u8> {
    if parallel { at_once(checks) } else { in_order(checks) }
}

/// One check that was started. Its output and errors go to one pipe, as `2>&1` would, so their order is kept.
struct Started {
    name: String,
    child: Child,
    /// What the check wrote, as it comes.
    log: Arc<Mutex<Vec<u8>>>,
    /// The other end of the pipe, held until the check has ended: it writes the mark that stops the reader even
    /// when a process the check left behind holds the pipe.
    end: Option<PipeWriter>,
    reader: Option<JoinHandle<io::Result<()>>>,
    mark: Vec<u8>,
    start: Instant,
    status: Option<ExitStatus>,
    elapsed: Duration,
}

impl Started {
    fn start(check: &Check, i: usize, group: bool) -> anyhow::Result<Self> {
        let (reader, end) = io::pipe()?;
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &check.command]).stdout(Stdio::from(end.try_clone()?)).stderr(Stdio::from(end.try_clone()?));
        let child = if group { proc::spawn(&mut cmd) } else { cmd.spawn() }.with_context(|| format!("start {}", check.name))?;
        // No check can know it: short enough to go in whole, whoever else writes.
        let mark = format!("one-unit-{i:016x}\n").into_bytes();
        let log = Arc::new(Mutex::new(Vec::new()));
        let into = Arc::clone(&log);
        let stop = mark.clone();
        let reader = std::thread::spawn(move || read_into(&stop, reader, &into));
        Ok(Self {
            name: check.name.clone(),
            child,
            log,
            end: Some(end),
            reader: Some(reader),
            mark,
            start: Instant::now(),
            status: None,
            elapsed: Duration::ZERO,
        })
    }

    /// Ends the reader: after this the log is whole, and no longer changes.
    fn close(&mut self) -> anyhow::Result<()> {
        if let Some(mut end) = self.end.take() {
            end.write_all(&self.mark).context("write to a check's output")?;
        }
        Ok(())
    }

    /// The text it wrote, whole: the check has ended, and the reader with it.
    fn text(&mut self) -> anyhow::Result<String> {
        self.close()?;
        if let Some(reader) = self.reader.take() {
            reader.join().map_err(|_| anyhow::anyhow!("a reader panicked"))??;
        }
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(String::from_utf8_lossy(&log).into_owned())
    }

    /// Waits for it to end, and records how it did and how long it took.
    fn reaped(&mut self) -> io::Result<bool> {
        if self.status.is_none()
            && let Some(status) = self.child.try_wait()?
        {
            self.status = Some(status);
            self.elapsed = self.start.elapsed();
        }
        Ok(self.status.is_some())
    }
}

/// Reads the pipe into `into` until the mark, which is not part of the output, or the end.
fn read_into(mark: &[u8], mut pipe: PipeReader, into: &Mutex<Vec<u8>>) -> io::Result<()> {
    let mut buf = [0u8; 8192];
    let mut pending = Vec::new();
    loop {
        let n = pipe.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        pending.extend_from_slice(&buf[..n]);
        let mut log = into.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = pending.windows(mark.len()).position(|window| window == mark) {
            log.extend_from_slice(&pending[..at]);
            return Ok(());
        }
        // The mark can straddle two reads: keep what could be its start.
        let keep = mark.len() - 1;
        if pending.len() > keep {
            let flush = pending.len() - keep;
            log.extend_from_slice(&pending[..flush]);
            pending.drain(..flush);
        }
    }
}

fn in_order(checks: &[Check]) -> anyhow::Result<u8> {
    let mut failed = Vec::new();
    for (i, check) in checks.iter().enumerate() {
        // Not in a group of its own: the terminal signals it with us.
        let mut started = Started::start(check, i, false)?;
        started.status = Some(started.child.wait()?);
        started.elapsed = started.start.elapsed();
        report(&mut started)?;
        if !started.status.is_some_and(|status| status.success()) {
            failed.push(started.name.clone());
        }
    }
    Ok(finish(&failed))
}

fn at_once(checks: &[Check]) -> anyhow::Result<u8> {
    let mut started: Vec<Started> =
        (0..checks.len()).zip(checks).map(|(i, check)| Started::start(check, i, true)).collect::<anyhow::Result<_>>()?;

    let mut signals = Signals::new([SIGINT, SIGTERM]).context("can't listen for signals")?;
    let stop = Arc::new(AtomicI32::new(0));
    let seen = Arc::clone(&stop);
    std::thread::spawn(move || {
        for signal in signals.forever() {
            seen.store(signal, Ordering::SeqCst);
        }
    });

    let mut reported = 0;
    let mut failed = Vec::new();
    loop {
        let signal = stop.load(Ordering::SeqCst);
        if signal != 0 {
            return stopped(&mut started, reported, signal);
        }
        for entry in &mut started {
            let _ = entry.reaped()?;
        }
        while let Some(entry) = started.get_mut(reported).filter(|entry| entry.status.is_some()) {
            report(entry)?;
            if !entry.status.is_some_and(|status| status.success()) {
                failed.push(entry.name.clone());
            }
            reported += 1;
        }
        if reported == started.len() {
            return Ok(finish(&failed));
        }
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

/// The exit code of a run of checks: 1, naming those that failed, or 0.
fn finish(failed: &[String]) -> u8 {
    if failed.is_empty() {
        return 0;
    }
    eprintln!("failed: {}", failed.join(" "));
    1
}

fn report(entry: &mut Started) -> anyhow::Result<()> {
    let status = entry.status;
    let passed = status.is_some_and(|status| status.success());
    let result = if passed {
        "ok".to_owned()
    } else {
        let code = status.and_then(|status| status.code());
        format!("failed, exit {}", code.map_or_else(|| "signal".to_owned(), |code| code.to_string()))
    };
    let title = format!("{}: {result} ({} s)", entry.name, entry.elapsed.as_secs());
    let text = entry.text()?;
    if actions() && passed {
        out(&format!("::group::{title}"));
        show(&text);
        out("::endgroup::");
    } else {
        out(&format!("== {title}"));
        show(&text);
    }
    if actions() && !passed {
        out(&format!("::error title={}::{} failed", entry.name, entry.name));
    }
    Ok(())
}

fn actions() -> bool {
    std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
}

/// A line, and nobody reading it doesn't change the answer.
fn out(line: &str) {
    drop(writeln!(std::io::stdout(), "{line}"));
}

/// Text, and a newline after it if it doesn't end in one, so that a workflow command after it starts a line.
fn show(text: &str) {
    let mut stdout = std::io::stdout().lock();
    drop(stdout.write_all(text.as_bytes()));
    if !text.ends_with('\n') {
        drop(stdout.write_all(b"\n"));
    }
    drop(stdout.flush());
}

/// Stops every check that is still running and reports those that hadn't finished yet, with their output so far.
fn stopped(started: &mut [Started], reported: usize, signal: i32) -> anyhow::Result<u8> {
    let sig = if signal == SIGINT { "INT" } else { "TERM" };
    let unfinished: Vec<usize> =
        (reported..started.len()).filter(|i| started.get(*i).is_some_and(|entry| entry.status.is_none())).collect();
    for entry in started.iter().filter(|entry| entry.status.is_none()) {
        proc::signal_group(&entry.child, Signal::TERM);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let mut left = false;
        for entry in &mut *started {
            left |= !entry.reaped()?;
        }
        if !left {
            break;
        }
        std::thread::park_timeout(Duration::from_millis(50));
    }
    for entry in started.iter_mut().filter(|entry| entry.status.is_none()) {
        proc::signal_group(&entry.child, Signal::KILL);
        entry.status = entry.child.wait().ok();
        entry.elapsed = entry.start.elapsed();
    }
    for i in unfinished {
        let Some(entry) = started.get_mut(i) else { continue };
        out(&format!("== {}: stopped by {sig}, still running", entry.name));
        let text = entry.text()?;
        show(&text);
        if actions() {
            out(&format!("::error title={}::{} stopped by {sig}, still running", entry.name, entry.name));
        }
    }
    eprintln!("stopped by {sig}");
    Ok(if signal == SIGINT { 130 } else { 143 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_are_named_pairs() {
        let args = |args: &[&str]| parse(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>());
        let checks = args(&["lint=cargo clippy", "test=cargo test"]).unwrap();
        let read: Vec<_> = checks.iter().map(|check| (check.name.as_str(), check.command.as_str())).collect();
        assert_eq!(read, [("lint", "cargo clippy"), ("test", "cargo test")]);
        // Only the first `=` splits, so a command can have one.
        let checks = args(&["a=b=c"]).unwrap();
        assert_eq!((checks[0].name.as_str(), checks[0].command.as_str()), ("a", "b=c"));
        for bad in ["", "lint", "=cargo", "lint="] {
            assert!(args(&[bad]).is_err(), "{bad:?}");
        }
    }
}
