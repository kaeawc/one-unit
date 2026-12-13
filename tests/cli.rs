//! Runs the built binary on `tests/fixture`.

use std::process::Command;

/// The exit code, and the last line the tool wrote.
fn one_unit(args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_one-unit"))
        .args(args)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixture"))
        .env("CARGO_TARGET_DIR", concat!(env!("CARGO_TARGET_TMPDIR"), "/fixture"))
        .output()
        .expect("run one-unit");
    let stderr = String::from_utf8_lossy(&out.stderr);
    (out.status.code(), stderr.lines().last().unwrap_or_default().to_owned())
}

#[test]
fn test_tells_passed_failed_and_never_ran_apart() {
    for (unit, name, code, says) in [
        ("fixture", "tests::passes", 0, "passed"),
        ("fixture::other", "counts_for_itself", 0, "passed"),
        ("fixture::other", "fails", 1, "FAILED"),
        ("fixture::other", "aborts", 1, "FAILED"),
        ("fixture::other", "ignored", 125, "the test is ignored"),
        ("fixture::other", "no_such_test", 125, "no test has that exact name"),
        ("fixture::no_such_target", "fails", 125, "target doesn't exist"),
        ("no-such-crate", "fails", 125, "target doesn't exist"),
    ] {
        let (got, line) = one_unit(&["test", unit, name]);
        assert_eq!(got, Some(code), "{unit} {name}: {line}");
        assert!(line.contains(says), "{unit} {name}: {line}");
    }
}

#[test]
fn checks_fail_on_the_crate_and_not_on_its_absence() {
    assert_eq!(one_unit(&["clippy", "fixture"]).0, Some(0));
    assert_eq!(one_unit(&["doc", "fixture"]).0, Some(0));
    assert_eq!(one_unit(&["feature", "fixture", "broken"]).0, Some(1));
    assert_eq!(one_unit(&["clippy", "fixture", "--", "--features", "broken"]).0, Some(1));
    assert_eq!(one_unit(&["clippy", "no-such-crate"]).0, Some(125));
}

#[test]
fn bad_usage_is_not_a_verdict() {
    assert_eq!(one_unit(&["test", "rb::what/ever", "x"]).0, Some(2));
}
