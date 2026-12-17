//! The local gate: the steps a change needs, from one path table, run fastest first.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::Context;
use ci_verdict::Config;

use crate::unit::Verdict;
use crate::{output, quoted, repo, say};

/// Which steps: those a change plans, the quick ones, or every one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Normal,
    Quick,
    All,
}

/// One command of the gate.
struct Step {
    name: String,
    run: String,
    /// The ci-verdict checks that plan it. None: any change.
    checks: Vec<String>,
    quick: bool,
    /// An exit code other than 0, 1 or 2 is "can't tell": say why and go on.
    soft: bool,
    /// Steps that need not run after this one passes.
    skips: Vec<String>,
    /// A command that says whether the step can run here. If it fails, the step is skipped.
    missing: Option<String>,
    /// Why it can't run, when `missing` fails.
    why: Option<String>,
}

/// The steps and where they get their paths, from `[workspace.metadata.one-unit.prepush]`.
pub(crate) struct Prepush {
    base: String,
    verdict: PathBuf,
    steps: Vec<Step>,
}

const STEP_KEYS: [&str; 8] = ["name", "run", "checks", "quick", "soft", "skips", "missing", "why"];

impl Prepush {
    /// The settings in `[workspace.metadata.one-unit.prepush]` of `root`'s manifest, or none if there are no steps.
    pub(crate) fn read(metadata: &serde_json::Value, root: &Path) -> anyhow::Result<Option<Self>> {
        let manifest = root.join("Cargo.toml").display().to_string();
        let ours = &metadata["one-unit"];
        let Some(table) = ours.get("prepush") else {
            return Ok(None);
        };
        let table = table.as_object().with_context(|| format!("can't tell, `prepush` below `one-unit` in {manifest} isn't a table"))?;
        if let Some(key) = table.keys().find(|key| !["base", "verdict", "step"].contains(&key.as_str())) {
            anyhow::bail!("can't tell, `{key}` below `one-unit.prepush` in {manifest} means nothing");
        }
        let text = |key: &str| -> anyhow::Result<Option<String>> {
            match table.get(key) {
                None => Ok(None),
                Some(value) => value
                    .as_str()
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
                    .map(Some)
                    .with_context(|| format!("can't tell, `{key}` below `one-unit.prepush` in {manifest} isn't a name")),
            }
        };
        let entries = table
            .get("step")
            .and_then(serde_json::Value::as_array)
            .with_context(|| format!("can't tell, `prepush` below `one-unit` in {manifest} has no `step` list"))?;
        anyhow::ensure!(!entries.is_empty(), "can't tell, `prepush` below `one-unit` in {manifest} has no step");
        let steps: Vec<Step> = entries.iter().enumerate().map(|(i, entry)| step(entry, i, &manifest)).collect::<anyhow::Result<_>>()?;
        let mut seen = BTreeSet::new();
        for one in &steps {
            anyhow::ensure!(seen.insert(one.name.as_str()), "can't tell, two steps in {manifest} are named `{}`", one.name);
        }
        for one in &steps {
            for skip in &one.skips {
                anyhow::ensure!(seen.contains(skip.as_str()), "can't tell, step `{}` skips `{skip}`, which isn't a step", one.name);
            }
        }
        Ok(Some(Self {
            base: text("base")?.unwrap_or_else(|| "origin/main".into()),
            verdict: PathBuf::from(text("verdict")?.unwrap_or_else(|| "ci-verdict.toml".into())),
            steps,
        }))
    }

    /// The steps to run, in order. `changed` is from the git top level, or `None` when there is no merge base.
    fn plan(&self, mode: Mode, changed: Option<&[String]>) -> Vec<&Step> {
        let mut steps: Vec<&Step> = self.steps.iter().filter(|step| mode != Mode::Quick || step.quick).collect();
        if mode == Mode::All {
            return steps;
        }
        let Some(changed) = changed else {
            say("no merge base, so every step runs");
            return steps;
        };
        if changed.is_empty() {
            return Vec::new();
        }
        let checks = match self.checks(changed) {
            Ok(checks) => checks,
            Err(e) => {
                say(&format!("{e:#}"));
                say("so every step runs");
                return steps;
            }
        };
        steps.retain(|step| step.checks.is_empty() || step.checks.iter().any(|check| checks.get(check) == Some(&true)));
        steps
    }

    /// Which checks the change needs, from the path table.
    fn checks(&self, changed: &[String]) -> anyhow::Result<BTreeMap<String, bool>> {
        let text = fs::read_to_string(&self.verdict).with_context(|| format!("can't read {}", self.verdict.display()))?;
        let config = Config::parse(&text).map_err(|e| anyhow::anyhow!("{} doesn't load: {e}", self.verdict.display()))?;
        Ok(config.plan(changed).checks.into_iter().map(|(name, check)| (name, check.run)).collect())
    }

    /// Plans for the change since `base` (or the configured one) and runs the steps, or prints them with `plan_only`.
    pub(crate) fn gate(&self, mode: Mode, base: Option<&str>, plan_only: bool) -> anyhow::Result<(Verdict, String)> {
        let base = base.map_or_else(|| self.base.clone(), str::to_owned);
        let top = PathBuf::from(repo::git(Path::new("."), &["rev-parse", "--show-toplevel"])?.trim_end());
        let changed = if let Ok(merge_base) = repo::merge_base(&top, &base) {
            Some(relative(&top, &repo::changed_files(&top, &merge_base)?))
        } else {
            say(&format!("no merge base with {base}: checking everything"));
            None
        };
        let steps = self.plan(mode, changed.as_deref());
        if plan_only {
            for step in &steps {
                println!("{}", step.name);
            }
            return Ok((Verdict::Passed, format!("{} steps planned", steps.len())));
        }
        if steps.is_empty() {
            return Ok((Verdict::Passed, "nothing to check (no file this gate covers changed)".into()));
        }
        let mut skipped: BTreeMap<&str, &str> = BTreeMap::new();
        let mut passed = Vec::new();
        for step in steps {
            if let Some(by) = skipped.get(step.name.as_str()) {
                say(&format!("{} skipped ({by} passed)", step.name));
                continue;
            }
            if let Some(missing) = &step.missing {
                let can = Command::new("sh")
                    .args(["-c", missing])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success());
                if !can {
                    say(&format!("{} skipped ({})", step.name, step.why.as_deref().unwrap_or("it can't run here")));
                    continue;
                }
            }
            let run = step.run.replace("{base}", &base);
            say(&format!("{} ... start", step.name));
            let began = Instant::now();
            let mut cmd = Command::new("sh");
            cmd.args(["-c", &run]);
            let out = output(cmd, false)?;
            let took = seconds(began.elapsed());
            if out.status.success() {
                say(&format!("{} ok {took}", step.name));
                for skip in &step.skips {
                    skipped.insert(skip, &step.name);
                }
                passed.push(step.name.as_str());
                continue;
            }
            let code = out.status.code();
            if step.soft && code.is_some_and(|code| code != 1 && code != 2) {
                for line in reasons(&out.stdout, &out.stderr) {
                    line_out(&line);
                }
                say(&format!("{} can't tell (exit {}) {took}", step.name, code.unwrap_or(0)));
                continue;
            }
            crate::show(&[out]);
            say(&format!("{} FAILED {took}", step.name));
            say(&format!("rerun: {run}"));
            return Ok((Verdict::Failed, format!("{} failed", step.name)));
        }
        Ok((Verdict::Passed, format!("{} steps: {}", passed.len(), passed.join(", "))))
    }
}

fn step(value: &serde_json::Value, i: usize, manifest: &str) -> anyhow::Result<Step> {
    let table =
        value.as_object().with_context(|| format!("can't tell, step {} below `one-unit.prepush` in {manifest} isn't a table", i + 1))?;
    if let Some(key) = table.keys().find(|key| !STEP_KEYS.contains(&key.as_str())) {
        anyhow::bail!("can't tell, `{key}` in step {} of {manifest} means nothing", i + 1);
    }
    let text = |key: &str| -> anyhow::Result<Option<String>> {
        match table.get(key) {
            None => Ok(None),
            Some(value) => value
                .as_str()
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
                .map(Some)
                .with_context(|| format!("can't tell, `{key}` in step {} of {manifest} isn't a non-empty string", i + 1)),
        }
    };
    let list = |key: &str| -> anyhow::Result<Vec<String>> {
        let Some(value) = table.get(key) else { return Ok(Vec::new()) };
        let list = value.as_array().with_context(|| format!("can't tell, `{key}` in step {} of {manifest} isn't a list", i + 1))?;
        list.iter()
            .map(|item| {
                item.as_str()
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
                    .with_context(|| format!("can't tell, `{key}` in step {} of {manifest} has something that isn't a name", i + 1))
            })
            .collect()
    };
    let flag = |key: &str| -> anyhow::Result<bool> {
        match table.get(key) {
            None => Ok(false),
            Some(value) => {
                value.as_bool().with_context(|| format!("can't tell, `{key}` in step {} of {manifest} isn't true or false", i + 1))
            }
        }
    };
    let name = text("name")?.with_context(|| format!("can't tell, step {} of {manifest} has no `name`", i + 1))?;
    let run = text("run")?.with_context(|| format!("can't tell, step `{name}` of {manifest} has no `run`"))?;
    Ok(Step {
        name,
        run,
        checks: list("checks")?,
        quick: flag("quick")?,
        soft: flag("soft")?,
        skips: list("skips")?,
        missing: text("missing")?,
        why: text("why")?,
    })
}

/// The changed files, from the git top level, as the path table wants them.
fn relative(top: &Path, files: &[PathBuf]) -> Vec<String> {
    files.iter().map(|file| file.strip_prefix(top).unwrap_or(file).to_string_lossy().into_owned()).collect()
}

/// What a step that can't tell said, to show in its place: its own lines, or the end of its output.
fn reasons(stdout: &[u8], stderr: &[u8]) -> Vec<String> {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let mut lines: Vec<String> = [text(stderr), text(stdout)].iter().flat_map(|text| text.lines().map(str::to_owned)).collect();
    let own: Vec<String> = lines.iter().filter(|line| line.starts_with("one-unit: ")).cloned().collect();
    if !own.is_empty() {
        let skip = own.len().saturating_sub(20);
        return own.into_iter().skip(skip).collect();
    }
    lines.drain(..lines.len().saturating_sub(20));
    lines
}

/// Nobody reading it doesn't change the answer.
fn line_out(line: &str) {
    drop(writeln!(std::io::stderr(), "{line}"));
}

/// 1234 ms as `1.2s`, 125000 as `2m05s`: as prepush.sh said it.
fn seconds(elapsed: Duration) -> String {
    let ms = elapsed.as_millis();
    if ms >= 60_000 { format!("{}m{:02}s", ms / 60_000, ms % 60_000 / 1000) } else { format!("{}.{}s", ms / 1000, ms % 1000 / 100) }
}

/// Points git at `.githooks/` and puts the one-line hook there, running `binary prepush`.
pub(crate) fn hook_install(force: bool, binary: Option<&str>) -> anyhow::Result<(Verdict, String)> {
    let top = PathBuf::from(repo::git(Path::new("."), &["rev-parse", "--show-toplevel"])?.trim_end());
    let hooks = top.join(".githooks");
    fs::create_dir_all(&hooks).with_context(|| format!("can't create {}", hooks.display()))?;
    let binary = binary.unwrap_or("one-unit");
    let hook = hooks.join("pre-push");
    let text = format!(
        "#!/bin/sh\n# Runs the change-aware gate before every push (`{binary} prepush`).\n# Installed by `one-unit hook install`; skip it once with `git push --no-verify`.\nexec {} prepush\n",
        quoted(binary)
    );
    let there = fs::read_to_string(&hook).ok();
    if there.as_deref() != Some(&text) {
        anyhow::ensure!(there.is_none() || force, "can't tell, {} is there and different: --force replaces it", hook.display());
        fs::write(&hook, &text).with_context(|| format!("can't write {}", hook.display()))?;
        {
            use std::os::unix::fs::PermissionsExt;
            // The hook runs: git refuses one it can't execute.
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
        }
    }
    repo::git(&top, &["config", "core.hooksPath", ".githooks"])?;
    Ok((Verdict::Passed, format!("hooks: core.hooksPath = .githooks (pre-push runs {binary} prepush)")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_needs_a_name_and_a_command() {
        let manifest = "Cargo.toml";
        let ok = serde_json::json!({"name": "fmt", "run": "cargo fmt --check", "checks": ["rust"], "quick": true});
        let read = step(&ok, 0, manifest).unwrap();
        assert_eq!((read.name.as_str(), read.run.as_str()), ("fmt", "cargo fmt --check"));
        assert_eq!(read.checks, ["rust"]);
        assert!(read.quick && !read.soft && read.skips.is_empty());
        for bad in [
            serde_json::json!({}),
            serde_json::json!({"name": "fmt"}),
            serde_json::json!({"run": "true"}),
            serde_json::json!({"name": "", "run": "true"}),
            serde_json::json!({"name": "a", "run": "true", "what": 1}),
            serde_json::json!({"name": "a", "run": "true", "checks": "rust"}),
            serde_json::json!({"name": "a", "run": "true", "quick": "yes"}),
        ] {
            assert!(step(&bad, 0, manifest).is_err(), "{bad}");
        }
    }

    #[test]
    fn durations_read_as_prepush_said_them() {
        assert_eq!(seconds(Duration::from_millis(0)), "0.0s");
        assert_eq!(seconds(Duration::from_millis(1234)), "1.2s");
        assert_eq!(seconds(Duration::from_millis(59_999)), "59.9s");
        assert_eq!(seconds(Duration::from_secs(125)), "2m05s");
    }
}
