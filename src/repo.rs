//! The git and cargo facts `affected` and `--range` start from, and the worktree `--range` runs in. Nothing else
//! here writes, except what cargo itself writes.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File, TryLockError};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Context;

use crate::affected::{Dep, Krate, Narrowed, Node};
use crate::depinfo::{self, Artifact};
use crate::range::{Commit, Range};
use crate::{cargo, deps, say};

/// Runs git in `dir` and returns its output, or what it said on failure.
pub(crate) fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = output(Command::new("git").arg("-C").arg(dir), args)?;
    String::from_utf8(out).context("can't tell, git printed a path that isn't UTF-8")
}

fn output(git: &mut Command, args: &[&str]) -> anyhow::Result<Vec<u8>> {
    let out = git.args(args).stdin(Stdio::null()).output().context("start git")?;
    anyhow::ensure!(out.status.success(), "`git {}` said: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    Ok(out.stdout)
}

/// What git sets for a hook. With these, git in the worktree of `--range` would act on the user's checkout.
pub(crate) const GIT_ENV: [&str; 4] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"];

/// Git for `--range`: on the repository `dir` is in, whatever the environment says, and without the user's hooks.
fn git_alone(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let mut git = Command::new("git");
    for var in GIT_ENV {
        git.env_remove(var);
    }
    let out = output(git.arg("-C").arg(dir).args(["-c", "core.hooksPath=/dev/null"]), args)?;
    // Lossy: a commit's subject can be in any encoding.
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The good commit, then every first-parent commit after it up to the bad one.
pub(crate) fn commits(range: &Range) -> anyhow::Result<Vec<Commit>> {
    let here = Path::new(".");
    let resolve = |rev: &str| {
        git_alone(here, &["rev-parse", "--verify", "--end-of-options", &format!("{rev}^{{commit}}")])
            .map(|sha| sha.trim().to_owned())
            .with_context(|| format!("can't tell, no such commit: {rev}"))
    };
    let (good, bad) = (resolve(&range.good)?, resolve(&range.bad)?);
    anyhow::ensure!(good != bad, "can't tell, {} and {} are the same commit", range.good, range.bad);

    let list = |args: &[&str]| -> anyhow::Result<Vec<Commit>> {
        let out = git_alone(here, &[&["rev-list", "--first-parent", "--reverse", "--format=%H%x00%h%x00%s"], args].concat())?;
        // Git puts a line `commit <sha>` before each.
        let commits = out.lines().skip(1).step_by(2).map(|line| {
            let mut parts = line.splitn(3, '\0').map(str::to_owned);
            Some(Commit { sha: parts.next()?, short: parts.next()?, subject: parts.next()? })
        });
        commits.collect::<Option<_>>().context("can't tell, git rev-list printed something else")
    };
    let mut commits = list(&["--max-count=1", &good])?;
    commits.extend(list(&[&format!("{good}..{bad}")])?);
    // Also when the good one was merged in: the commit after it in the list is then not the one that follows it.
    let parent = commits.get(1).and_then(|next| git_alone(here, &["rev-parse", "--verify", &format!("{}^1", next.sha)]).ok());
    anyhow::ensure!(
        parent.is_some_and(|sha| sha.trim() == good),
        "can't tell, {} isn't a first-parent ancestor of {}",
        range.good,
        range.bad
    );
    Ok(commits)
}

/// Where one-unit was started, from the git top level.
pub(crate) fn prefix() -> anyhow::Result<String> {
    Ok(git_alone(Path::new("."), &["rev-parse", "--show-prefix"])?.trim_end_matches('\n').to_owned())
}

/// The folder cargo builds into here.
pub(crate) fn target_dir() -> anyhow::Result<PathBuf> {
    let out = cargo()
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("start cargo")?;
    anyhow::ensure!(out.status.success(), "can't tell, the workspace doesn't load");
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).context("can't tell, cargo metadata printed something else")?;
    Ok(meta["target_directory"].as_str().context("can't tell, cargo metadata lacks a field")?.into())
}

/// The worktree `--range` runs in: away from the user's checkout, and gone when this is dropped.
pub(crate) struct Worktree {
    pub(crate) dir: PathBuf,
    /// The folder cargo builds into from there.
    pub(crate) build: PathBuf,
    /// Held until the worktree is gone.
    _locks: [File; 2],
}

impl Worktree {
    /// Takes a path that is always the same for this repository and `build`, so that cargo can reuse what it built.
    pub(crate) fn new(build: &Path) -> anyhow::Result<Self> {
        fs::create_dir_all(build).with_context(|| format!("can't tell, can't create {}", build.display()))?;
        let build = build.canonicalize()?;
        let repository =
            PathBuf::from(git_alone(Path::new("."), &["rev-parse", "--git-common-dir"])?.trim_end_matches('\n')).canonicalize()?;
        let mut hash = DefaultHasher::new();
        // The build folder too: another checkout of this repository can be running.
        (repository, &build).hash(&mut hash);
        // Canonical, as git lists it.
        #[expect(clippy::disallowed_methods, reason = "below the repository, cargo would read the checkout's own configuration")]
        let temp = std::env::temp_dir().canonicalize().context("can't tell, no temporary directory")?;
        let dir = temp.join(format!("one-unit-{:016x}", hash.finish()));

        let lock = |path: PathBuf| {
            let file = File::options().write(true).create(true).truncate(false).open(&path);
            let file = file.with_context(|| format!("can't tell, can't open {}", path.display()))?;
            match file.try_lock() {
                Ok(()) => Ok(file),
                Err(TryLockError::WouldBlock) => anyhow::bail!("can't tell, another --range run has {}", path.display()),
                Err(TryLockError::Error(e)) => Err(e).with_context(|| format!("can't tell, can't lock {}", path.display())),
            }
        };
        // The second, because `cargo clean` removes the first. The first, because two repositories, or two runs with
        // another TMPDIR, can share a build folder.
        let locks = [lock(build.join("one-unit.lock"))?, lock(dir.with_extension("lock"))?];
        Ok(Self { dir, build, _locks: locks })
    }

    /// Makes the worktree again, for this commit. Every file is then new, so cargo builds the workspace again: it goes by
    /// the times of the files it knows, and a deleted file, a repointed symlink or one that a macro read would get
    /// this commit the binary of the one before. And nothing a test wrote there stays, or in `CARGO_TARGET_TMPDIR`.
    pub(crate) fn check_out(&self, commit: &str) -> anyhow::Result<()> {
        // With the locks held, one that git lists is ours: the last commit's, or left from a run that was killed.
        remove(&self.dir)?;
        anyhow::ensure!(
            self.dir.symlink_metadata().is_err(),
            "can't tell, {} is in the way, and isn't a worktree of ours",
            self.dir.display()
        );
        let path = self.dir.to_str().context("can't tell, the temporary directory isn't UTF-8")?;
        git_alone(Path::new("."), &["worktree", "add", "--detach", path, commit])?;

        // With a target triple, cargo puts it in the triple's folder. It makes it again when it builds the test.
        let mut tmp = vec![self.build.join("tmp")];
        for entry in fs::read_dir(&self.build)? {
            tmp.push(entry?.path().join("tmp"));
        }
        for dir in tmp.iter().filter(|dir| dir.is_dir()) {
            remove_all(dir)?;
        }
        Ok(())
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        if let Err(e) = remove(&self.dir) {
            say(&format!("{e:#}"));
        }
    }
}

/// Removes a worktree, also one that is half gone. Leaves a directory that git doesn't list alone.
fn remove(dir: &Path) -> anyhow::Result<()> {
    let list = git_alone(Path::new("."), &["worktree", "list", "--porcelain"])?;
    if !list.lines().any(|l| l.strip_prefix("worktree ").is_some_and(|path| Path::new(path) == dir)) {
        return Ok(());
    }
    remove_all(dir)?;
    // Twice: git locks a worktree while it adds it.
    git_alone(Path::new("."), &["worktree", "remove", "--force", "--force", &dir.to_string_lossy()])?;
    Ok(())
}

fn remove_all(dir: &Path) -> anyhow::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e).with_context(|| format!("can't tell, can't remove {}", dir.display())),
        _ => Ok(()),
    }
}

/// The commit the change starts from: the merge base of `base` and `HEAD`.
pub(crate) fn merge_base(top: &Path, base: &str) -> anyhow::Result<String> {
    let commit = format!("{base}^{{commit}}");
    let sha =
        git(top, &["rev-parse", "--verify", "--end-of-options", &commit]).with_context(|| format!("can't tell, no such base: {base}"))?;
    let commit = git(top, &["merge-base", sha.trim(), "HEAD"]).with_context(|| format!("can't tell, no merge base with {base}"))?;
    Ok(commit.trim().to_owned())
}

/// Every path that differs from `merge_base`, in the working tree or not tracked yet, joined to `top` and
/// sorted. A deleted file has no real path to canonicalize.
pub(crate) fn changed_files(top: &Path, merge_base: &str) -> anyhow::Result<Vec<PathBuf>> {
    let tracked = git(
        top,
        &["diff", "--name-only", "-z", "--no-renames", "--ignore-submodules=none", "--no-relative", "--no-ext-diff", merge_base, "--"],
    )?;
    let untracked = git(top, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut files: Vec<PathBuf> = tracked.split('\0').chain(untracked.split('\0')).filter(|p| !p.is_empty()).map(|p| top.join(p)).collect();
    files.sort();
    files.dedup();
    Ok(files)
}

/// What the changes to `Cargo.lock` and the root `Cargo.toml` come down to. One that can't be read, or has no old
/// text, stays what it is without this: a file that can break any crate.
pub(crate) fn narrow(top: &Path, merge_base: &str, root: &Path, nodes: &[Node], changed: &[PathBuf]) -> Narrowed {
    let old = |path: &Path| git(top, &["show", &format!("{merge_base}:{}", path.strip_prefix(top).ok()?.display())]).ok();
    let texts = |path: &Path| {
        changed.iter().find(|c| *c == path)?;
        Some((old(path)?, fs::read_to_string(path).ok()?))
    };
    let (lock, manifest) = (root.join("Cargo.lock"), root.join("Cargo.toml"));
    let packages = texts(&lock).and_then(|(old, new)| deps::changed_packages(&old, &new));
    let keys = texts(&manifest)
        // One dependency can move another, and only a lockfile that git knows shows that.
        .filter(|_| old(&lock).is_some())
        .and_then(|(old, new)| deps::changed_workspace_deps(&old, &new));
    let mut narrowed = Narrowed::default();
    narrowed.lock(nodes, lock, packages.as_deref());
    narrowed.manifest(nodes, manifest, keys.as_ref());
    narrowed
}

/// The directories from `top` down to a changed path that hold a `Cargo.toml`, or did until this change.
pub(crate) fn manifest_dirs(top: &Path, changed: &[PathBuf]) -> Vec<PathBuf> {
    let above: BTreeSet<&Path> = changed.iter().flat_map(|p| p.ancestors().take_while(|a| a.starts_with(top))).collect();
    let has_one = |dir: &Path| {
        let manifest = dir.join("Cargo.toml");
        manifest.is_file() || changed.binary_search(&manifest).is_ok()
    };
    above.into_iter().filter(|dir| has_one(dir)).map(Path::to_owned).collect()
}

/// Those of `sources` that rustc didn't read for any of `artifacts`. One that is gone has nothing left to compile.
/// An artifact whose dep-info can't be found or read counts as having read nothing.
pub(crate) fn unread(root: &Path, sources: &[PathBuf], artifacts: &[&Artifact]) -> BTreeSet<PathBuf> {
    let mut unread: BTreeSet<PathBuf> = sources.iter().filter(|s| !matches!(s.try_exists(), Ok(false))).cloned().collect();
    if unread.is_empty() {
        return unread;
    }
    let dep_infos = artifacts.iter().flat_map(|a| &a.files).flat_map(|f| depinfo::paths(f));
    let read: BTreeSet<_> = dep_infos.flat_map(|d| depinfo::sources(&fs::read_to_string(d).unwrap_or_default(), root)).collect();
    unread.retain(|s| !read.contains(s));
    if !unread.is_empty() {
        // `src/../x.rs`, or a symlink: rustc read both the link and what it leads to.
        let link = |r: &PathBuf| Some(r.parent()?.canonicalize().ok()?.join(r.file_name()?));
        let resolved: BTreeSet<_> = read.iter().flat_map(|r| [link(r), r.canonicalize().ok()]).flatten().collect();
        unread.retain(|s| !resolved.contains(s));
    }
    unread
}

/// The workspace root and cargo's resolved graph for this platform, with default or all features: every package,
/// with what it uses.
pub(crate) fn workspace(all_features: bool) -> anyhow::Result<(PathBuf, Vec<Node>)> {
    let rustc = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into())).arg("-vV").stdin(Stdio::null()).output();
    let rustc = rustc.context("start rustc")?;
    let version = String::from_utf8_lossy(&rustc.stdout);
    let host = version.lines().find_map(|l| l.strip_prefix("host: ")).context("can't tell, rustc didn't name its host")?;

    // Resolving can write `Cargo.lock`, so this runs before the changed files are listed.
    let out = cargo()
        .args(["metadata", "--format-version", "1", "--filter-platform", host])
        .args(all_features.then_some("--all-features"))
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("start cargo")?;
    anyhow::ensure!(out.status.success(), "can't tell, the workspace doesn't load");
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).context("can't tell, cargo metadata printed something else")?;
    let lacks = || "can't tell, cargo metadata lacks a field";
    let text = |v: &serde_json::Value, key: &str| v[key].as_str().map(str::to_owned).with_context(lacks);

    let root = PathBuf::from(text(&meta, "workspace_root")?);
    let root = root.canonicalize().with_context(|| format!("can't tell, no such directory: {}", root.display()))?;
    let members: Vec<&str> = meta["workspace_members"].as_array().with_context(lacks)?.iter().filter_map(|m| m.as_str()).collect();
    let mut nodes = Vec::new();
    let mut index = HashMap::new();
    for package in meta["packages"].as_array().with_context(lacks)? {
        let id = text(package, "id")?;
        // Only a package by path has files of ours.
        let dir = if package["source"].is_null() {
            let manifest = PathBuf::from(text(package, "manifest_path")?);
            let dir = manifest.parent().with_context(lacks)?;
            Some(dir.canonicalize().with_context(|| format!("can't tell, no such directory: {}", dir.display()))?)
        } else {
            None
        };
        index.insert(id.clone(), nodes.len());
        let member = members.contains(&id.as_str());
        let mut lists = Vec::new();
        if dir.is_some() {
            for dep in package["dependencies"].as_array().with_context(lacks)? {
                let name = text(dep, "name")?;
                lists.push((dep["rename"].as_str().unwrap_or(&name).to_owned(), name));
            }
        }
        nodes.push(Node {
            krate: Krate { name: text(package, "name")?, id },
            version: text(package, "version")?,
            source: package["source"].as_str().map(str::to_owned),
            dir,
            member,
            deps: Vec::new(),
            lists,
        });
    }
    for node in meta["resolve"]["nodes"].as_array().with_context(|| "can't tell, cargo metadata has no resolved graph")? {
        let Some(&from) = node["id"].as_str().and_then(|id| index.get(id)) else { continue };
        for dep in node["deps"].as_array().into_iter().flatten() {
            let Some(&to) = dep["pkg"].as_str().and_then(|id| index.get(id)) else { continue };
            let kinds = dep["dep_kinds"].as_array().map_or(&[][..], Vec::as_slice);
            let dev = !kinds.is_empty() && kinds.iter().all(|k| k["kind"].as_str() == Some("dev"));
            nodes[from].deps.push(Dep { to, dev });
        }
    }
    Ok((root, nodes))
}
