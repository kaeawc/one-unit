//! Processes in groups of their own: started, signaled, waited for, and found again after they end.

use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process_group};

/// Starts `cmd` as the leader of a process group of its own, so that one signal reaches everything it starts, and
/// without stdin. Its group id is its pid.
pub(crate) fn spawn(cmd: &mut Command) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;
    cmd.stdin(std::process::Stdio::null()).process_group(0).spawn()
}

/// Sends `signal` to everything in the child's group. The group can be gone already: that is not an error here.
pub(crate) fn signal_group(child: &Child, signal: Signal) {
    if let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
        let _ = kill_process_group(pid, signal);
    }
}

/// Waits for the child until `limit` has passed: its status, or `None` if it is still running.
pub(crate) fn wait_within(child: &mut Child, limit: Duration) -> std::io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

/// Runs the child to its end, or stops it and everything in its group after `limit`. Whether it passed.
pub(crate) fn run_within(child: &mut Child, limit: Duration) -> std::io::Result<bool> {
    if let Some(status) = wait_within(child, limit)? {
        return Ok(status.success());
    }
    signal_group(child, Signal::TERM);
    if wait_within(child, Duration::from_secs(5))?.is_none() {
        signal_group(child, Signal::KILL);
        let _ = child.wait();
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::Duration;

    use rustix::process::Signal;

    /// The pids still in `pgid`, zombies left out.
    #[expect(clippy::similar_names, reason = "pg, stat and pid are ps's own column names")]
    fn members(pgid: u32) -> Vec<String> {
        let out = Command::new("ps").args(["-e", "-o", "pgid=,stat=,pid="]).output().unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                let (pg, stat, pid) = (words.next()?, words.next()?, words.next()?);
                (pg.parse::<u32>().ok() == Some(pgid) && !stat.starts_with('Z')).then(|| pid.to_owned())
            })
            .collect()
    }

    #[test]
    fn a_group_is_started_separately_and_can_be_signaled() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & exit 0"]);
        let mut child = super::spawn(&mut cmd).unwrap();
        // Its own group, led by it.
        let group = Command::new("ps").args(["-o", "pgid=", "-p", &child.id().to_string()]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&group.stdout).trim(), child.id().to_string());
        // The sleep it left is still in the group, and one signal reaches it.
        assert!(super::wait_within(&mut child, Duration::from_secs(10)).unwrap().is_some());
        let left = members(child.id());
        assert_eq!(left.len(), 1, "{left:?}");
        super::signal_group(&child, Signal::KILL);
        for _ in 0..100 {
            if members(child.id()).is_empty() {
                return;
            }
            std::thread::park_timeout(Duration::from_millis(20));
        }
        panic!("still there: {:?}", members(child.id()));
    }

    #[test]
    fn a_child_that_takes_too_long_is_stopped_with_its_group() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30"]);
        let mut child = super::spawn(&mut cmd).unwrap();
        let started = std::time::Instant::now();
        assert!(!super::run_within(&mut child, Duration::from_millis(100)).unwrap());
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(members(child.id()).is_empty(), "{:?}", members(child.id()));
    }
}
