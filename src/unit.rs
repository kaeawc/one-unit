//! What to run, and what the test harness said about it.

use std::fmt;
use std::str::FromStr;

/// One test binary, written the way nextest writes it in its output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unit {
    package: String,
    target: Target,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
}

impl Tally {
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
        }
    }

    pub(crate) fn verdict(&self, cargo_ok: bool) -> Verdict {
        match (self.started, self.result) {
            (None, _) => Verdict::Unknown("the test didn't build or its target doesn't exist"),
            (Some(0), _) => Verdict::NoTest,
            (Some(_), Some((0, 0))) => Verdict::Unknown("the test is ignored"),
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
        let mut tally = Tally::default();
        output.lines().for_each(|l| tally.read(l));
        tally.verdict(cargo_ok)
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
}
