//! Which commits `--range` is about, and what their verdicts come down to. No I/O.

use std::str::FromStr;

use crate::unit::Verdict;

/// `good..bad`, as the user wrote it; `good..` ends at `HEAD`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub(crate) good: String,
    pub(crate) bad: String,
}

impl FromStr for Range {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let want = || "want `good..bad`, or `good..` for up to HEAD".to_owned();
        let (good, bad) = s.split_once("..").ok_or_else(want)?;
        // `a...b` leaves `.b`; no revision starts with a dot.
        if good.is_empty() || bad.starts_with('.') || bad.contains("..") || [good, bad].iter().any(|side| side.starts_with('-')) {
            return Err(want());
        }
        Ok(Self { good: good.into(), bad: if bad.is_empty() { "HEAD" } else { bad }.into() })
    }
}

pub(crate) struct Commit {
    pub(crate) sha: String,
    pub(crate) short: String,
    pub(crate) subject: String,
}

/// The answer from what each commit said, oldest first, up to the first that failed.
pub(crate) fn summary(test: &str, seen: &[(String, Verdict)]) -> anyhow::Result<(Verdict, String)> {
    let Some(((last, verdict), before)) = seen.split_last() else { anyhow::bail!("can't tell, no commits") };
    let passed = before.iter().rposition(|(_, v)| *v == Verdict::Passed);
    let unknown = before.iter().filter(|(_, v)| *v != Verdict::Passed).count();
    match verdict {
        Verdict::Failed => {
            let Some((previous, _)) = before.last() else {
                anyhow::bail!("can't tell, {test} already fails at {last}: nothing in the range broke it");
            };
            let cause = if let Some(i) = passed {
                match before.len() - 1 - i {
                    0 => format!(", passed at {previous}"),
                    n => format!(", last passed at {}; {n} between can't tell, and the cause may be there", before[i].0),
                }
            } else if before.iter().all(|(_, v)| *v == Verdict::NoTest) {
                format!(", and the test is new there: {previous} doesn't have it")
            } else {
                format!("; none before it passed, {unknown} can't tell, and the cause may be there")
            };
            Ok((Verdict::Failed, format!("{test}: first at {last}{cause}")))
        }
        Verdict::Passed if unknown == 0 => Ok((Verdict::Passed, format!("{test}: at every commit up to {last}"))),
        Verdict::Passed => Ok((Verdict::Passed, format!("{test}: at {last}, and no commit before it fails; {unknown} can't tell"))),
        Verdict::NoTest | Verdict::Unknown(_) => anyhow::bail!("can't tell, {test} has no answer at {last}, and no commit before it fails"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNBUILT: Verdict = Verdict::Unknown("it didn't build");

    /// The answer for commits `a`, `b`, `c`...
    fn says(verdicts: Vec<Verdict>) -> String {
        let seen: Vec<_> = ('a'..).map(String::from).zip(verdicts).collect();
        match summary("t", &seen) {
            Ok((verdict, what)) => format!("{verdict}: {what}"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn a_range_has_a_good_end_and_two_dots() {
        let range = |s: &str| s.parse::<Range>().map(|r| (r.good, r.bad));
        assert_eq!(range("v1.2..main"), Ok(("v1.2".into(), "main".into())));
        assert_eq!(range("v1.2.."), Ok(("v1.2".into(), "HEAD".into())));
        for s in ["", "..", "..bad", "good", "a...b", "a...", "a..b..c", "-a..b", "a..-b"] {
            assert!(range(s).is_err(), "{s:?}");
        }
    }

    #[test]
    fn a_failure_names_the_commit_before_it() {
        use Verdict::{Failed, NoTest, Passed};
        assert_eq!(says(vec![Passed, Passed, Failed]), "FAILED: t: first at c, passed at b");
        assert_eq!(says(vec![NoTest, Passed, Failed]), "FAILED: t: first at c, passed at b");
        assert_eq!(says(vec![NoTest, NoTest, Failed]), "FAILED: t: first at c, and the test is new there: b doesn't have it");
    }

    #[test]
    fn a_failure_after_a_gap_says_how_wide_the_gap_is() {
        use Verdict::{Failed, NoTest, Passed};
        let gap = "FAILED: t: first at d, last passed at a; 2 between can't tell, and the cause may be there";
        assert_eq!(says(vec![Passed, UNBUILT, UNBUILT, Failed]), gap);
        assert_eq!(says(vec![Passed, NoTest, NoTest, Failed]), gap);
        let none = "FAILED: t: first at c; none before it passed, 2 can't tell, and the cause may be there";
        assert_eq!(says(vec![UNBUILT, NoTest, Failed]), none);
    }

    #[test]
    fn no_failure_is_a_pass_only_when_the_last_commit_passed() {
        use Verdict::{Failed, NoTest, Passed};
        assert_eq!(says(vec![Passed, Passed]), "passed: t: at every commit up to b");
        assert_eq!(says(vec![Passed, NoTest, Passed]), "passed: t: at c, and no commit before it fails; 1 can't tell");
        for last in [NoTest, UNBUILT] {
            assert_eq!(says(vec![Passed, last]), "can't tell, t has no answer at b, and no commit before it fails");
        }
        assert_eq!(says(vec![Failed]), "can't tell, t already fails at a: nothing in the range broke it");
    }
}
