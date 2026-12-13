//! Runs a list of tests: one process for each unit, several at the same time, and one answer.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::process::Output;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::Context;

use crate::unit::{Tally, Tests, Unit, Verdict};
use crate::{say, show, stream, test_command};

/// What one unit came to.
struct Ran {
    verdict: Verdict,
    /// What there is to say of single tests.
    notes: Vec<String>,
    /// What wasn't passed through yet.
    output: Vec<Output>,
}

/// One unit's output is passed through as it comes. With several, each unit's is printed whole when it ends, and what they
/// came to at the end.
pub(crate) fn run(tests: &Tests, extra: &[OsString], jobs: Option<NonZeroUsize>) -> anyhow::Result<(Verdict, String)> {
    let units = Vec::from_iter(tests);
    if let [(unit, names)] = units[..] {
        let ran = run_unit(unit, names, extra, true)?;
        show(&ran.output);
        for note in &ran.notes {
            say(note);
        }
        return Ok((ran.verdict, title(unit, names)));
    }

    let next = AtomicUsize::new(0);
    let reports: Vec<OnceLock<(Verdict, Vec<String>)>> = units.iter().map(|_| OnceLock::new()).collect();
    std::thread::scope(|scope| {
        for _ in 0..jobs.map_or_else(room, NonZeroUsize::get).min(units.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((unit, names)) = units.get(i) else { break };
                    let start = Instant::now();
                    let ran = run_unit(unit, names, extra, false).unwrap_or_else(|e| Ran {
                        verdict: Verdict::Unknown("it didn't run"),
                        notes: vec![format!("{unit}: {e:#}")],
                        output: Vec::new(),
                    });
                    show(&ran.output);
                    let mut lines = ran.notes;
                    lines.push(format!("{}: {} ({:.2} s)", ran.verdict, title(unit, names), start.elapsed().as_secs_f64()));
                    drop(reports[i].set((ran.verdict, lines)));
                }
            });
        }
    });

    let (mut failed, mut unknown) = (0, 0);
    for (verdict, lines) in reports.into_iter().filter_map(OnceLock::into_inner) {
        for line in &lines {
            say(line);
        }
        match verdict {
            Verdict::Passed => {}
            Verdict::Failed => failed += 1,
            Verdict::NoTest | Verdict::Unknown(_) => unknown += 1,
        }
    }
    let total = format!("{} tests in {} units", tests.values().map(BTreeSet::len).sum::<usize>(), units.len());
    Ok(match (failed, unknown) {
        (0, 0) => (Verdict::Passed, total),
        (0, n) => (Verdict::Unknown("not every test ran"), format!("{total}; units that can't tell: {n}")),
        (n, 0) => (Verdict::Failed, format!("{total}; units that failed: {n}")),
        (n, m) => (Verdict::Failed, format!("{total}; units that failed: {n}, that can't tell: {m}")),
    })
}

/// One test is named, several are counted.
pub(crate) fn title(unit: &Unit, names: &BTreeSet<String>) -> String {
    match names.first() {
        Some(name) if names.len() == 1 => format!("{unit} {name}"),
        _ => format!("{unit}, {} tests", names.len()),
    }
}

/// How many units to run at the same time: one for each core, and for each 512 MB of free memory where the system says how
/// much that is.
fn room() -> usize {
    let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    // Linux only.
    let memory = std::fs::read_to_string("/proc/meminfo").ok().and_then(|meminfo| memory_for(&meminfo));
    memory.map_or(cores, |n| cores.min(n)).max(1)
}

fn memory_for(meminfo: &str) -> Option<usize> {
    let free = meminfo.lines().find_map(|line| line.strip_prefix("MemAvailable:")?.strip_suffix("kB"))?;
    Some(free.trim().parse::<usize>().ok()? / (512 * 1024))
}

fn run_unit(unit: &Unit, names: &BTreeSet<String>, extra: &[OsString], live: bool) -> anyhow::Result<Ran> {
    let mut cmd = test_command(unit, names, extra);
    let (tally, cargo_ok, output) = if live {
        let (tally, cargo_ok) = stream(cmd)?;
        (tally, cargo_ok, Vec::new())
    } else {
        let out = cmd.output().context("start cargo")?;
        (Tally::of(&out.stdout), out.status.success(), vec![out])
    };
    let mut ran = Ran { verdict: tally.verdict(cargo_ok, names.len()), notes: Vec::new(), output };
    if names.len() > 1 && tally.started() {
        match ran.verdict {
            Verdict::Passed => {}
            Verdict::Failed => {
                // Not being able to look again doesn't undo the failure.
                if let Err(e) = alone(unit, names, extra, &tally, &mut ran) {
                    ran.notes.push(format!("{unit}: can't run its tests again: {e:#}"));
                }
            }
            Verdict::NoTest | Verdict::Unknown(_) => ran.notes = not_run(unit, names, extra, &tally)?,
        }
    }
    Ok(ran)
}

/// After a failure: runs each test that isn't known to have passed again, in a process of its own. It is still a failure
/// when all of them pass there. Only the output of one that fails again is shown.
fn alone(unit: &Unit, names: &BTreeSet<String>, extra: &[OsString], tally: &Tally, ran: &mut Ran) -> anyhow::Result<()> {
    let (mut again, mut lost) = (0, 0);
    for name in names.iter().filter(|name| tally.end(name) != Some("ok")) {
        again += 1;
        let out = test_command(unit, &BTreeSet::from([name.clone()]), extra).output().context("start cargo")?;
        let says = match Tally::of(&out.stdout).verdict(out.status.success(), 1) {
            Verdict::Passed if tally.end(name) == Some("FAILED") => "only fails together with others".into(),
            Verdict::Passed => {
                lost += 1;
                continue;
            }
            Verdict::Failed => {
                ran.output.push(out);
                "fails alone too".into()
            }
            verdict => verdict.to_string(),
        };
        ran.notes.push(format!("{unit} {name}: {says}"));
    }
    let died = if tally.finished() { "" } else { "the process died; " };
    if lost > 0 {
        ran.notes.push(format!("{unit}: {died}{lost} of {} tests had no result there and pass alone", names.len()));
    } else if again == 0 {
        ran.notes.push(format!("{unit}: every test passed, and then the process failed"));
    }
    Ok(())
}

/// Names the tests that the harness doesn't have or ignored.
fn not_run(unit: &Unit, names: &BTreeSet<String>, extra: &[OsString], tally: &Tally) -> anyhow::Result<Vec<String>> {
    let list = test_command(unit, names, extra).arg("--list").output().context("start cargo")?;
    if !list.status.success() {
        return Ok(vec![format!("{unit}: can't list its tests")]);
    }
    let list = String::from_utf8_lossy(&list.stdout);
    let has: BTreeSet<&str> = list.lines().filter_map(|line| line.strip_suffix(": test")).collect();
    let why = |name: &String| {
        if !has.contains(name.as_str()) {
            Some(Verdict::NoTest)
        } else if tally.end(name).is_some_and(|end| end.starts_with("ignored")) {
            Some(Verdict::Unknown("the test is ignored"))
        } else {
            None
        }
    };
    Ok(names.iter().filter_map(|name| Some(format!("{unit} {name}: {}", why(name)?))).collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn free_memory_limits_the_units_at_once() {
        let meminfo = |kb: u32| format!("MemTotal:       16374572 kB\nMemFree:          161324 kB\nMemAvailable:    {kb} kB\n");
        assert_eq!(super::memory_for(&meminfo(4 * 512 * 1024 + 1)), Some(4));
        assert_eq!(super::memory_for(&meminfo(1000)), Some(0), "`room` still runs one");
        assert_eq!(super::memory_for("MemTotal: 1 kB\n"), None);
    }
}
