//! The git and cargo facts `affected` and `--range` start from, the worktree `--range` runs in, and the copy that `affected`
//! reads the features before the change from. Nothing else here writes, except what cargo itself writes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, TryLockError};
use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher, RandomState};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Context;

use crate::affected::{Dep, Krate, Narrowed, Node};
use crate::depinfo::{self, Artifact};
use crate::deps::Features;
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

/// A checkout as it was at the merge base, in the temporary directory and gone when this is dropped: what the change touched
/// is put back, and all else is a link to the checkout. So making it takes as long as the change is big.
struct Before {
    dir: PathBuf,
    /// In `dir`, and stands for `/`: what the manifests name outside the repository has to be where they say.
    disk: PathBuf,
    /// Held as long as this is used.
    _lock: File,
}

impl Before {
    fn new(top: &Path, merge_base: &str, root: &Path, changed: &[PathBuf]) -> anyhow::Result<Self> {
        #[expect(clippy::disallowed_methods, reason = "below the repository, cargo would take it for a part of it")]
        let temp = std::env::temp_dir().canonicalize().context("no temporary directory")?;
        for entry in fs::read_dir(&temp).into_iter().flatten().flatten() {
            // Nobody holds the lock of one that an interrupted run left.
            let ours = entry.file_name().to_string_lossy().starts_with("one-unit-before-");
            let lock = entry.path().join("lock");
            // Others can write here too, and opening a pipe waits for its other end.
            let is_file = || fs::symlink_metadata(&lock).is_ok_and(|lock| lock.is_file());
            if ours && is_file() && File::open(&lock).is_ok_and(|lock| lock.try_lock().is_ok()) {
                drop(fs::remove_dir_all(entry.path()));
            }
        }
        let id = format!("{:016x}", RandomState::new().build_hasher().finish());
        let [new, dir] = ["new", "before"].map(|kind| temp.join(format!("one-unit-{kind}-{id}")));
        fs::create_dir(&new).with_context(|| format!("create {}", new.display()))?;
        let lock = File::create(new.join("lock"))?;
        lock.lock()?;
        // Only now another run can take it for one that was left.
        fs::rename(&new, &dir)?;
        let before = Self { disk: dir.join("disk"), dir, _lock: lock };

        let root_lock = root.join("Cargo.lock");
        let put_back: BTreeSet<&Path> = changed.iter().map(PathBuf::as_path).chain([root_lock.as_path()]).collect();
        let parts: BTreeSet<&Path> = put_back.iter().flat_map(|p| p.ancestors().skip(1)).collect();
        let in_git = put_back.union(&parts).copied().filter(|p| p.starts_with(top)).collect();
        let old = objects(top, merge_base, in_git, &before.dir.join("names"))?;
        let was = |path: &Path, kind: &str| old.get(path).filter(|(is, _)| is == kind).map(|(_, content)| content);
        // Everything is made new, so nothing is written through a link to the checkout. One can be in the way where `A` and `a`
        // are the same file.
        // Cargo doesn't load a directory that `crates/*` matches and that has no manifest, so one that is new is left out.
        let made: Vec<&Path> = parts.iter().copied().filter(|part| !part.starts_with(top) || was(part, "tree").is_some()).collect();
        for part in &made {
            fs::create_dir(before.at(part))?;
            // One that the change removed has no entries.
            for entry in fs::read_dir(part).into_iter().flatten() {
                let entry = entry?;
                let path = entry.path();
                // Git names a repository in this one, and not the files in it.
                if !parts.contains(&*path) && (entry.file_type()?.is_dir() || !put_back.contains(&*path)) {
                    link(&path, &before.at(&path))?;
                }
            }
        }
        for path in &put_back {
            let Some(content) = was(path, "blob") else { continue };
            // A directory lists each entry as `<mode> <name>\0<id>`, and this is the mode of a link.
            let entry = format!("120000 {}\0", path.file_name().unwrap_or_default().display());
            let is_link = path.parent().and_then(|dir| was(dir, "tree")).is_some_and(|tree| holds(tree, entry.as_bytes()));
            if is_link {
                link(Path::new(str::from_utf8(content)?), &before.at(path))?;
            } else {
                File::create_new(before.at(path))?.write_all(content)?;
            }
        }
        // It can have been a link to another directory of the checkout, and the lockfile would be written there.
        anyhow::ensure!(made.contains(&root), "{} was no directory", root.display());
        if was(&root_lock, "blob").is_none() {
            // Git doesn't know the lockfile: what the manifests say is compared with the same versions then.
            // Cargo has just read or written it.
            let text = fs::read(&root_lock).with_context(|| format!("cargo keeps the lockfile somewhere else than {}", root.display()))?;
            File::create_new(before.at(&root_lock))?.write_all(&text)?;
        }
        // Cargo writes the lockfile when it is out of date, and the workspace can have had its root in any directory above. So
        // none of them stays a link. Not in a directory that isn't made here: that can be the checkout's own.
        for part in made {
            let lock = before.at(part).join("Cargo.lock");
            if fs::symlink_metadata(&lock).is_ok_and(|lock| lock.is_symlink()) {
                let text = fs::read(&lock);
                fs::remove_file(&lock)?;
                // One that leads nowhere is as good as none.
                if let Ok(text) = text {
                    File::create_new(&lock)?.write_all(&text)?;
                }
            }
        }
        Ok(before)
    }

    fn at(&self, path: &Path) -> PathBuf {
        self.disk.join(path.strip_prefix("/").unwrap_or(path))
    }
}

impl Drop for Before {
    fn drop(&mut self) {
        // Doesn't follow the links.
        if let Err(e) = remove_all(&self.dir) {
            say(&format!("{e:#}"));
        }
    }
}

fn holds(bytes: &[u8], part: &[u8]) -> bool {
    bytes.windows(part.len()).any(|window| window == part)
}

#[cfg(unix)]
fn link(to: &Path, at: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(to, at)
}

#[cfg(not(unix))]
fn link(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(ErrorKind::Unsupported.into())
}

/// What each path is at this commit, `blob` or `tree`, with the content. Those it doesn't have are left out. `names` is a
/// file to ask git with.
fn objects<'a>(top: &Path, commit: &str, paths: BTreeSet<&'a Path>, names: &Path) -> anyhow::Result<BTreeMap<&'a Path, (String, Vec<u8>)>> {
    let ask: Vec<_> = paths.iter().map(|f| format!("{commit}:{}", f.strip_prefix(top).unwrap_or(f).display())).collect();
    anyhow::ensure!(!ask.iter().any(|name| name.contains('\n')), "a file's name has a line end in it");
    fs::write(names, ask.join("\n"))?;
    let out =
        Command::new("git").arg("-C").arg(top).args(["cat-file", "--batch"]).stdin(File::open(names)?).output().context("start git")?;
    anyhow::ensure!(out.status.success(), "`git cat-file` said: {}", String::from_utf8_lossy(&out.stderr).trim());
    // `<id> <type> <size>` and the content, or only a line that says the name, or the id of a submodule, and why not.
    let mut rest = &out.stdout[..];
    let mut next = || {
        let (header, after) = rest.split_at_checked(rest.iter().position(|b| *b == b'\n')?)?;
        rest = &after[1..];
        let header = String::from_utf8_lossy(header);
        let [id, kind, size] = header.split(' ').collect::<Vec<_>>()[..] else { return Some(None) };
        let Some(size) = size.parse().ok().filter(|_| !id.contains(':')) else { return Some(None) };
        let (text, after) = rest.split_at_checked(size)?;
        rest = after.get(1..)?;
        Some(Some((kind.to_owned(), text.to_vec())))
    };
    let mut found = BTreeMap::new();
    for path in paths {
        found.extend(next().context("`git cat-file` printed something else")?.map(|object| (path, object)));
    }
    Ok(found)
}

/// The workspace as cargo resolves it for this platform, with default or all features.
pub(crate) struct Workspace {
    pub(crate) root: PathBuf,
    /// Every package, with what it uses.
    pub(crate) nodes: Vec<Node>,
    host: String,
    pub(crate) all_features: bool,
}

impl Workspace {
    /// The features each package has when cargo builds these crates together, or the whole workspace. Not from `cargo
    /// metadata`: what it says includes features that only another platform's build has, or only a build script's.
    pub(crate) fn features(&self, crates: Option<&BTreeSet<Krate>>) -> anyhow::Result<Features> {
        self.tree(None, crates, Some("--offline"))
    }

    /// The features each package of the whole workspace had at the merge base.
    pub(crate) fn features_before(&self, top: &Path, merge_base: &str, changed: &[PathBuf]) -> anyhow::Result<Features> {
        let before = Before::new(top, merge_base, &self.root, changed)?;
        let manifest = before.at(&self.root).join("Cargo.toml");
        if !fs::read_to_string(&manifest).unwrap_or_default().lines().any(|line| line.starts_with("[workspace")) {
            // Its `package.workspace` can lead to the checkout, where cargo would write the lockfile.
            let args = ["locate-project", "--workspace", "--message-format", "plain", "--manifest-path"];
            let out = cargo().args(args).arg(&manifest).stdin(Stdio::null()).output().context("start cargo")?;
            let root = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim_end());
            let dir = root.parent().and_then(|dir| dir.canonicalize().ok());
            anyhow::ensure!(dir.is_some_and(|dir| dir.starts_with(&before.dir)), "the workspace had its root somewhere else");
        }
        self.tree(Some(&before), None, Some("--offline")).or_else(|_| {
            // The change replaced a version that this machine never had, as it does after a bump on a clean one.
            say("can't read the features before the change offline, trying again with the network");
            self.tree(Some(&before), None, None)
        })
    }

    /// Runs where we were started, for the toolchain and the configuration of the checkout.
    fn tree(&self, before: Option<&Before>, crates: Option<&BTreeSet<Krate>>, offline: Option<&str>) -> anyhow::Result<Features> {
        let root = before.map_or_else(|| self.root.clone(), |before| before.at(&self.root));
        let prefix = &before.map_or_default(|before| before.disk.to_string_lossy());
        let mut tree = cargo();
        if before.is_some() {
            // The configuration can name a lockfile of the checkout, and this goes before it.
            tree.env("CARGO_RESOLVER_LOCKFILE_PATH", root.join("Cargo.lock"));
        }
        tree.arg("tree").args(offline);
        tree.args(["--color", "never", "--charset", "utf8", "--format", deps::TREE, "--target", &self.host]);
        tree.arg("--manifest-path").arg(root.join("Cargo.toml")).args(self.all_features.then_some("--all-features"));
        match crates {
            Some(crates) => tree.args(crates.iter().flat_map(|k| ["-p", &k.id])),
            None => tree.arg("--workspace"),
        };
        let out = tree.stdin(Stdio::null()).output().context("start cargo")?;
        if !out.status.success() {
            // In one line, without what came before the error, the advice after it and the directory of the copy.
            let said = String::from_utf8_lossy(&out.stderr).replace(&**prefix, "");
            let error = said.lines().map(str::trim).skip_while(|l| !l.starts_with("error")).take_while(|l| !l.starts_with("note:"));
            anyhow::bail!("{}", error.filter(|l| !l.is_empty() && *l != "Caused by:").collect::<Vec<_>>().join(": "));
        }
        let features = deps::features(&String::from_utf8(out.stdout).context("`cargo tree` printed something else")?, prefix);
        anyhow::ensure!(!features.is_empty(), "`cargo tree` printed something else");
        Ok(features)
    }
}

pub(crate) fn workspace(all_features: bool) -> anyhow::Result<Workspace> {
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
    Ok(Workspace { root, nodes, host: host.to_owned(), all_features })
}
