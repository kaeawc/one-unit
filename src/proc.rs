//! Processes in groups of their own: started and signaled.

use std::process::{Child, Command};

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

#[cfg(test)]
mod tests {
    use std::process::Command;

    use rustix::process::Signal;

    #[test]
    fn a_group_is_started_separately_and_can_be_signaled() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & wait"]);
        let mut child = super::spawn(&mut cmd).unwrap();
        // Its own group, led by it.
        let group = Command::new("ps").args(["-o", "pgid=", "-p", &child.id().to_string()]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&group.stdout).trim(), child.id().to_string());
        super::signal_group(&child, Signal::KILL);
        assert!(!child.wait().unwrap().success());
    }
}
