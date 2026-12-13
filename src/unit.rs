//! What to run, and what the test harness said about it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

/// One test binary, written the way nextest writes it in its output.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Unit {
    package: String,
    target: Target,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Target {
    Lib,
    Test(String),
    /// `bin`, `example` or `bench`, and its name.
    Other(&'static str, String),
}

impl Unit {
    pub(crate) fn cargo_args(&self) -> Vec<String> {
        let mut args = vec!["-p".to_owned(), self.package.clone()];
        match &self.target {
            Target::Lib => args.push("--lib".into()),
            Target::Test(name) => args.extend(["--test".into(), name.clone()]),
            Target::Other(kind, name) => args.extend([format!("--{kind}"), name.clone()]),
        }
        args
    }
}

impl FromStr for Unit {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let (package, target) = match s.split_once("::") {
            None => (s, Target::Lib),
            Some((package, rest)) => match rest.split_once('/') {
                None => (package, Target::Test(rest.into())),
                Some(("bin", name)) => (package, Target::Other("bin", name.into())),
                Some(("example", name)) => (package, Target::Other("example", name.into())),
                Some(("bench", name)) => (package, Target::Other("bench", name.into())),
                Some((kind, _)) => return Err(format!("unknown kind `{kind}`: use bin, example or bench")),
            },
        };
        let ok = |name: &str| !name.is_empty() && !name.starts_with('-') && !name.contains(char::is_whitespace) && !name.contains("::");
        let target_ok = match &target {
            Target::Lib => true,
            Target::Test(name) | Target::Other(_, name) => ok(name),
        };
        if !ok(package) || !target_ok {
            return Err("want `crate`, `crate::test_target` or `crate::bin/name`".into());
        }
        Ok(Self { package: package.into(), target })
    }
}

impl fmt::Display for Unit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.target {
            Target::Lib => write!(f, "{}", self.package),
            Target::Test(name) => write!(f, "{}::{name}", self.package),
            Target::Other(kind, name) => write!(f, "{}::{kind}/{name}", self.package),
        }
    }
}

/// The tests to run in each unit's process, each once.
pub(crate) type Tests = BTreeMap<Unit, BTreeSet<String>>;

/// Reads a list of tests, one a line, as `cargo nextest list -T oneline` prints them: `unit name`.
pub(crate) fn read_list(list: &str) -> Result<Tests, String> {
    let mut tests = Tests::new();
    for (i, line) in list.lines().enumerate().filter(|(_, line)| !line.trim().is_empty()) {
        let wrong = |why: &str| format!("line {}, `{line}`: {why}", i + 1);
        let words: Vec<&str> = line.split_whitespace().collect();
        let [unit, name] = words[..] else { return Err(wrong("want `unit name`")) };
        if name.starts_with('-') {
            // The harness would read it as a flag.
            return Err(wrong("no test's name starts with `-`"));
        }
        tests.entry(unit.parse().map_err(|e: String| wrong(&e))?).or_default().insert(name.into());
    }
    Ok(tests)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Passed,
    Failed,
    /// It built, and has no test of that name.
    NoTest,
    /// Nothing ran, so there is no answer; why.
    Unknown(&'static str),
}

impl Verdict {
    pub(crate) fn code(&self) -> u8 {
        match self {
            Self::Passed => 0,
            Self::Failed => 1,
            Self::NoTest | Self::Unknown(_) => 125,
        }
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Passed => write!(f, "passed"),
            Self::Failed => write!(f, "FAILED"),
            Self::NoTest => write!(f, "can't tell, no test has that exact name"),
            Self::Unknown(why) => write!(f, "can't tell, {why}"),
        }
    }
}

/// What libtest printed: `running N test(s)`, then `test result: ...`.
#[derive(Default)]
pub(crate) struct Tally {
    started: Option<u32>,
    result: Option<(u32, u32)>,
    /// The end of each `test <name> ... <end>` line. It tells which test to look at again and what to say of it, and
    /// is never the verdict: a test can print such a line, or print something in the middle of one.
    ends: BTreeMap<String, String>,
}

impl Tally {
    pub(crate) fn of(stdout: &[u8]) -> Self {
        let mut tally = Self::default();
        stdout.split(|b| *b == b'\n').for_each(|line| tally.read(&String::from_utf8_lossy(line)));
        tally
    }

    pub(crate) fn read(&mut self, line: &str) {
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix("running ") {
            let count = rest.strip_suffix(" tests").or_else(|| rest.strip_suffix(" test"));
            // Only the harness's first line: a test may print anything after it.
            if let (None, Some(Ok(n))) = (self.started, count.map(str::parse)) {
                self.started = Some(n);
            }
        } else if let Some(rest) = line.strip_prefix("test result: ") {
            let count = |what: &str| {
                let (before, _) = rest.split_once(what)?;
                before.rsplit([' ', '.']).find(|s| !s.is_empty())?.parse().ok()
            };
            if let (Some(passed), Some(failed)) = (count(" passed;"), count(" failed;")) {
                self.result = Some((passed, failed));
            }
        } else if let Some((name, end)) = line.strip_prefix("test ").and_then(|rest| rest.split_once(" ... ")) {
            let name = name.strip_suffix(" - should panic").unwrap_or(name);
            self.ends.insert(name.into(), end.into());
        }
    }

    /// What it said of one test: `ok`, `FAILED`, or `ignored` and perhaps why.
    pub(crate) fn end(&self, name: &str) -> Option<&str> {
        self.ends.get(name).map(String::as_str)
    }

    pub(crate) fn started(&self) -> bool {
        self.started.is_some()
    }

    /// It got to its last line.
    pub(crate) fn finished(&self) -> bool {
        self.result.is_some()
    }

    /// The answer for `asked` different names in one process.
    pub(crate) fn verdict(&self, cargo_ok: bool, asked: usize) -> Verdict {
        let all = |n: u32| usize::try_from(n) == Ok(asked);
        match (self.started, self.result) {
            (Some(started), Some((passed, 0))) if asked > 1 && cargo_ok && !(all(started) && all(passed)) => {
                Verdict::Unknown("not every test ran")
            }
            (None, _) => Verdict::Unknown("the test didn't build or its target doesn't exist"),
            (Some(0), _) => Verdict::NoTest,
            (Some(_), Some((0, 0))) if asked == 1 => Verdict::Unknown("the test is ignored"),
            (Some(_), Some((_, 0))) if cargo_ok => Verdict::Passed,
            // A failure, or the process died before it could report one.
            (Some(_), _) => Verdict::Failed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.parse::<Unit>().unwrap().cargo_args()
    }

    fn verdict(output: &str, cargo_ok: bool) -> Verdict {
        Tally::of(output.as_bytes()).verdict(cargo_ok, 1)
    }

    #[test]
    fn units_read_as_nextest_prints_them() {
        assert_eq!(args("rb-core"), ["-p", "rb-core", "--lib"]);
        assert_eq!(args("rb::e2e"), ["-p", "rb", "--test", "e2e"]);
        assert_eq!(args("rb::bin/rb"), ["-p", "rb", "--bin", "rb"]);
        for s in ["rb-core", "rb::e2e", "rb::bin/rb", "rb::example/x"] {
            assert_eq!(s.parse::<Unit>().unwrap().to_string(), s);
        }
    }

    #[test]
    fn a_unit_that_could_be_a_flag_or_a_path_is_refused() {
        for s in ["", "::e2e", "rb::", "--all", "rb::--nocapture", "rb::bin/", "rb::lib/x", "a b", "rb::e2e::name"] {
            assert!(s.parse::<Unit>().is_err(), "{s:?}");
        }
    }

    #[test]
    fn one_test_that_ran_decides() {
        let ok = "running 1 test\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 36 filtered out; finished in 0.00s";
        assert_eq!(verdict(ok, true), Verdict::Passed);
        let bad = "running 1 test\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 36 filtered out";
        assert_eq!(verdict(bad, false), Verdict::Failed);
    }

    #[test]
    fn nothing_ran_is_never_a_pass() {
        let none = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 37 filtered out";
        assert_eq!(verdict(none, true), Verdict::NoTest);
        assert_eq!(Verdict::NoTest.code(), 125);
        let ignored = "running 1 test\n\ntest result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 36 filtered out";
        assert!(matches!(verdict(ignored, true), Verdict::Unknown(_)));
        assert!(matches!(verdict("", false), Verdict::Unknown(_)), "a build error");
        assert!(matches!(verdict("", true), Verdict::Unknown(_)), "a target without the standard harness");
    }

    #[test]
    fn a_crash_after_the_start_is_a_failure() {
        assert_eq!(verdict("running 1 test", false), Verdict::Failed);
        let passed_then_crashed = "running 1 test\ntest result: ok. 1 passed; 0 failed; 0 ignored";
        assert_eq!(verdict(passed_then_crashed, false), Verdict::Failed);
    }

    #[test]
    fn several_pass_only_when_each_of_them_started_and_passed() {
        let verdict = |started: u32, passed: u32, failed: u32, cargo_ok: bool| {
            let out = format!("running {started} tests\ntest result: ok. {passed} passed; {failed} failed; 0 ignored");
            Tally::of(out.as_bytes()).verdict(cargo_ok, 3)
        };
        assert_eq!(verdict(3, 3, 0, true), Verdict::Passed);
        for (started, passed) in [(2, 2), (0, 0), (3, 2), (3, 0), (4, 4), (4, 3)] {
            assert_eq!(verdict(started, passed, 0, true).code(), 125, "{started} started, {passed} passed");
        }
        assert_eq!(verdict(3, 2, 1, false), Verdict::Failed);
        assert_eq!(verdict(2, 1, 1, false), Verdict::Failed, "a failure beats a name that matched nothing");
        assert_eq!(verdict(3, 3, 0, false), Verdict::Failed, "it died after its last test");
        assert_eq!(Tally::of(b"running 3 tests\ntest a ... ok").verdict(true, 3), Verdict::Failed, "it left early");
        assert_eq!(Tally::of(b"").verdict(false, 3).code(), 125);
    }

    #[test]
    fn a_tests_own_line_says_how_it_ended() {
        let tally = Tally::of(b"test a::b ... ok\ntest c - should panic ... FAILED\ntest d ... ignored, slow\ntest e has been running");
        assert_eq!(["a::b", "c", "d", "e"].map(|name| tally.end(name)), [Some("ok"), Some("FAILED"), Some("ignored, slow"), None]);
    }

    #[test]
    fn a_list_names_each_test_once() {
        let list = "rb::e2e serves\n\n  rb-core a::b \r\nrb-core a::b\nrb-core c\n";
        let tests = read_list(list).unwrap();
        let read: Vec<_> = tests.iter().map(|(unit, names)| (unit.to_string(), names.iter().map(String::as_str).collect())).collect();
        assert_eq!(read, [("rb::e2e".into(), vec!["serves"]), ("rb-core".into(), vec!["a::b", "c"])]);
        assert!(read_list(" \n\n").unwrap().is_empty());
        for line in ["rb-core", "rb-core a b", "--all a", "rb-core --ignored"] {
            let err = read_list(&format!("rb-core a\n\n{line}\n")).unwrap_err();
            assert!(err.starts_with(&format!("line 3, `{line}`: ")), "{err}");
        }
    }
}
