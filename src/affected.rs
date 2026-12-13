//! Which crates a change touches, from the resolved graph and the changed paths. No I/O.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::deps::{self, Features, Locked};

/// What to call a package, and what to call it to cargo: two packages in one graph can share a name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Krate {
    pub(crate) name: String,
    pub(crate) id: String,
}

/// A package in cargo's resolved graph.
pub(crate) struct Node {
    pub(crate) krate: Krate,
    pub(crate) version: String,
    /// The registry or repository it comes from. A package by path has none.
    pub(crate) source: Option<String>,
    /// Where its files are. Only packages by path have one: members, and path crates outside the workspace.
    pub(crate) dir: Option<PathBuf>,
    pub(crate) member: bool,
    /// What it uses.
    pub(crate) deps: Vec<Dep>,
    /// Every dependency in its manifest, used here or not: the key, and the package's name. Only for packages by path.
    pub(crate) lists: Vec<(String, String)>,
}

pub(crate) struct Dep {
    /// Index of the node it uses.
    pub(crate) to: usize,
    /// Only the package's tests use it, so its users don't.
    pub(crate) dev: bool,
}

/// What changes to `Cargo.lock` and the root `Cargo.toml` come down to.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Narrowed {
    /// Those of the two whose whole effect is in `seeds`.
    pub(crate) files: Vec<PathBuf>,
    /// Nodes that are different although no file of ours in them changed. By index.
    pub(crate) seeds: BTreeSet<usize>,
    /// Nodes that the whole workspace builds with other features than before the change. By index.
    pub(crate) features: BTreeSet<usize>,
}

impl Narrowed {
    /// `Cargo.lock` at `path` differs by these packages, or by something that can't be told.
    pub(crate) fn lock(&mut self, nodes: &[Node], path: PathBuf, packages: Option<&[Locked]>) {
        let Some(packages) = packages else { return };
        let same = |n: &Node, p: &Locked| n.krate.name == p.name && n.version == p.version && n.source == p.source;
        let found: Vec<_> = packages.iter().filter_map(|p| nodes.iter().position(|n| same(n, p))).collect();
        // One that isn't in the graph is for another platform or a feature that is off: nothing here checks it.
        if found.len() == packages.len() {
            self.files.push(path);
        }
        self.seeds.extend(found);
    }

    /// The root `Cargo.toml` at `path` differs by these workspace dependencies, or by something that can't be told.
    pub(crate) fn manifest(&mut self, nodes: &[Node], path: PathBuf, keys: Option<&BTreeSet<String>>) {
        let Some(keys) = keys else { return };
        let (mut listed, mut used_here) = (BTreeSet::new(), BTreeSet::new());
        for (i, node) in nodes.iter().enumerate() {
            for (key, name) in node.lists.iter().filter(|(key, _)| keys.contains(key)) {
                listed.insert(key);
                if node.deps.iter().any(|dep| nodes[dep.to].krate.name == *name) {
                    used_here.insert(key);
                }
                self.seeds.insert(i);
                self.seeds.extend((0..nodes.len()).filter(|&used| nodes[used].krate.name == *name));
            }
        }
        // As in `lock`: nothing here checks one that nobody who lists it uses in the graph.
        if listed == used_here {
            self.files.push(path);
        }
    }
}

/// What a change touches. Each list is sorted and has no duplicates.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Members with a changed file, or that use a package a narrowed file changed: nothing else tests it.
    pub(crate) changed: Vec<Krate>,
    /// Those of `changed` that are there only for a package whose features changed.
    pub(crate) found: Vec<Krate>,
    /// Members that use a changed package, and are not changed themselves.
    pub(crate) dependents: Vec<Krate>,
    /// Configuration that can break members it isn't in.
    pub(crate) workspace_wide: Vec<PathBuf>,
    /// Changed paths in a path crate that is not a member: nothing runs its tests.
    pub(crate) path_crates: Vec<PathBuf>,
    /// Changed paths in a crate cargo didn't load (excluded, or a dependency that is off), and not ignored.
    pub(crate) unloaded: Vec<PathBuf>,
    /// Files in no crate, and not ignored.
    pub(crate) outside: Vec<PathBuf>,
    /// Changed `.rs` files of members, not ignored: clippy covers one only by compiling it.
    pub(crate) sources: Vec<PathBuf>,
    pub(crate) members: usize,
}

impl Plan {
    /// What a passing run still doesn't vouch for.
    pub(crate) fn unchecked(&self) -> Vec<&Path> {
        let mut files: BTreeSet<&Path> = self.path_crates.iter().chain(&self.unloaded).chain(&self.outside).map(PathBuf::as_path).collect();
        // Checking every member would make the work grow with the repository.
        if self.members > self.changed.len() {
            files.extend(self.workspace_wide.iter().map(PathBuf::as_path));
        }
        files.into_iter().collect()
    }
}

/// Files that configure cargo, rustup or clippy for the directory they are in.
const CONFIG: [&str; 4] = ["rust-toolchain", "rust-toolchain.toml", "clippy.toml", ".clippy.toml"];

/// `root`, and every path in `changed` and `ignore`, is absolute and canonical on its directories.
/// A path that is a directory (a submodule, an embedded repository) touches every package below it.
/// `manifests` are the directories above a changed path that hold a `Cargo.toml`.
pub(crate) fn plan(
    root: &Path,
    nodes: &[Node],
    changed: &[PathBuf],
    narrowed: &Narrowed,
    manifests: &[PathBuf],
    ignore: &[PathBuf],
) -> Plan {
    let mut touched = BTreeSet::new();
    let (mut wide, mut path_crates, mut outside) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let (mut unloaded, mut sources) = (BTreeSet::new(), BTreeSet::new());
    for path in changed {
        // A root package owns these too: in a repository of one crate, that is every crate.
        let is_wide = config_dir(root, path).is_some_and(|dir| !in_one_member(nodes, &dir));
        if is_wide && !narrowed.files.contains(path) {
            wide.insert(path.clone());
        }
        let mut hit: Vec<usize> = (0..nodes.len()).filter(|&i| nodes[i].dir.as_ref().is_some_and(|d| d.starts_with(path))).collect();
        let ignored = ignore.iter().any(|i| path.starts_with(i));
        if let Some(o) = owner(nodes, path) {
            hit.push(o);
            // The owner's tests may use such a crate, as a fixture, but no step compiles it.
            let inner = |m: &PathBuf| path.starts_with(m) && nodes[o].dir.as_ref().is_some_and(|d| m != d && m.starts_with(d));
            if !ignored && manifests.iter().any(inner) {
                unloaded.insert(path.clone());
            } else if !ignored && nodes[o].member && path.extension().is_some_and(|e| e == "rs") {
                sources.insert(path.clone());
            }
        }
        for &i in &hit {
            touched.insert(i);
            if !nodes[i].member {
                path_crates.insert(path.clone());
            }
        }
        if hit.is_empty() && !is_wide && !ignored {
            outside.insert(path.clone());
        }
    }

    let reached = |seeds: &BTreeSet<usize>| (seeds | &users_of(nodes, seeds)).into_iter().filter(|&i| nodes[i].member);
    touched.extend(reached(&narrowed.seeds));
    let found = &reached(&narrowed.features).collect() - &touched;
    touched.extend(&found);
    let dependents = &users_of(nodes, &touched) - &touched;

    Plan {
        changed: members(nodes, touched).into_iter().collect(),
        found: members(nodes, found).into_iter().collect(),
        dependents: members(nodes, dependents).into_iter().collect(),
        workspace_wide: wide.into_iter().collect(),
        path_crates: path_crates.into_iter().collect(),
        unloaded: unloaded.into_iter().collect(),
        outside: outside.into_iter().collect(),
        sources: sources.into_iter().collect(),
        members: nodes.iter().filter(|n| n.member).count(),
    }
}

/// Users of these packages, and of those. A dev edge adds the user but is not followed.
fn users_of(nodes: &[Node], used: &BTreeSet<usize>) -> BTreeSet<usize> {
    let mut users = vec![Vec::new(); nodes.len()];
    for (user, node) in nodes.iter().enumerate() {
        for dep in &node.deps {
            users[dep.to].push((user, dep.dev));
        }
    }
    let mut expanded = used.clone();
    let mut queue: Vec<usize> = used.iter().copied().collect();
    let mut found = BTreeSet::new();
    while let Some(used) = queue.pop() {
        for &(user, dev) in &users[used] {
            found.insert(user);
            if !dev && expanded.insert(user) {
                queue.push(user);
            }
        }
    }
    found
}

fn members(nodes: &[Node], set: BTreeSet<usize>) -> BTreeSet<Krate> {
    set.into_iter().filter(|&i| nodes[i].member).map(|i| nodes[i].krate.clone()).collect()
}

/// The packages that are in both and have other features in one. By index.
pub(crate) fn refeatured(nodes: &[Node], one: &Features, other: &Features) -> BTreeSet<usize> {
    let keys: Vec<_> = one.iter().filter(|(key, features)| other.get(*key).is_some_and(|f| f != *features)).map(|(key, _)| key).collect();
    let is = |n: &Node| keys.iter().any(|key| deps::is_key(key, &n.krate.name, &n.version, n.dir.is_some()));
    (0..nodes.len()).filter(|&i| is(&nodes[i])).collect()
}

/// The members that decide the features of a package that `step` doesn't build as `whole`, the whole workspace, does: all
/// that use it, and itself. Whoever asks for a feature of a package uses it.
pub(crate) fn askers(nodes: &[Node], step: &Features, whole: &Features) -> BTreeSet<Krate> {
    let short = refeatured(nodes, step, whole);
    members(nodes, &short | &users_of(nodes, &short))
}

/// The package whose directory is the deepest one containing `path`.
fn owner(nodes: &[Node], path: &Path) -> Option<usize> {
    (0..nodes.len())
        .filter(|&i| nodes[i].dir.as_ref().is_some_and(|d| path.starts_with(d)))
        .max_by_key(|&i| nodes[i].dir.as_ref().map_or(0, |d| d.components().count()))
}

/// The directory a configuration file applies to: cargo reads `.cargo/` in it, and `Cargo.toml` and
/// `Cargo.lock` are the workspace's only at the root.
fn config_dir(root: &Path, path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?;
    let dir = path.parent()?;
    if CONFIG.iter().any(|c| name == *c) || (dir == root && (name == "Cargo.toml" || name == "Cargo.lock")) {
        return Some(dir.to_owned());
    }
    let parts: Vec<_> = path.components().collect();
    let cargo = parts[..parts.len() - 1].iter().position(|c| c.as_os_str() == ".cargo")?;
    Some(parts[..cargo].iter().collect())
}

/// `dir` is in a member, and no other package is at or below it: a file there is that member's own.
fn in_one_member(nodes: &[Node], dir: &Path) -> bool {
    owner(nodes, dir).is_some_and(|o| {
        nodes[o].member && nodes.iter().enumerate().all(|(i, n)| i == o || n.dir.as_ref().is_none_or(|d| !d.starts_with(dir)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(name, dir, member, [(used, dev)])`; a dir of `None` is a package with no directory of ours.
    type Spec<'a> = (&'a str, Option<&'a str>, bool, &'a [(&'a str, bool)]);

    fn graph(specs: &[Spec]) -> Vec<Node> {
        let index = |name: &str| specs.iter().position(|s| s.0 == name).unwrap();
        specs
            .iter()
            .map(|&(name, dir, member, deps)| Node {
                krate: Krate { name: name.into(), id: format!("{name}@0") },
                version: "0.0.0".into(),
                source: dir.is_none().then(|| "registry".into()),
                dir: dir.map(|d| Path::new("/w").join(d)),
                member,
                deps: deps.iter().map(|&(used, dev)| Dep { to: index(used), dev }).collect(),
                lists: deps.iter().filter(|_| dir.is_some()).map(|&(used, _)| (format!("{used}-key"), used.into())).collect(),
            })
            .collect()
    }

    /// Members with these names, in a directory of the same name, using what is listed.
    fn members(specs: &[(&str, &[(&str, bool)])]) -> Vec<Node> {
        graph(&specs.iter().map(|&(name, deps)| (name, Some(name), true, deps)).collect::<Vec<_>>())
    }

    fn plan_of(nodes: &[Node], files: &[&str]) -> Plan {
        plan_ignoring(nodes, files, &[])
    }

    fn plan_ignoring(nodes: &[Node], files: &[&str], ignore: &[&str]) -> Plan {
        let abs = |f: &&str| Path::new("/w").join(f);
        let all = |paths: &[&str]| paths.iter().map(abs).collect::<Vec<_>>();
        // Every package by path has a manifest, and so does `fuzz`, which is no node.
        let mut manifests: Vec<PathBuf> = nodes.iter().filter_map(|n| n.dir.clone()).collect();
        manifests.push(Path::new("/w/fuzz").into());
        plan(Path::new("/w"), nodes, &all(files), &Narrowed::default(), &manifests, &all(ignore))
    }

    /// The plan when `Cargo.lock` is the only changed file and differs by these packages.
    fn plan_of_lock(nodes: &[Node], packages: &[(&str, &str)]) -> Plan {
        let source = |name: &str| nodes.iter().find(|n| n.krate.name == name).and_then(|n| n.source.clone());
        let locked = |&(name, version): &(&str, &str)| Locked { name: name.into(), version: version.into(), source: source(name) };
        let path = PathBuf::from("/w/Cargo.lock");
        let mut narrowed = Narrowed::default();
        narrowed.lock(nodes, path.clone(), Some(&packages.iter().map(locked).collect::<Vec<_>>()));
        plan(Path::new("/w"), nodes, &[path], &narrowed, &[], &[])
    }

    fn names(plan: &Plan) -> (Vec<&str>, Vec<&str>) {
        (strs(&plan.changed), strs(&plan.dependents))
    }

    fn strs(v: &[Krate]) -> Vec<&str> {
        v.iter().map(|k| k.name.as_str()).collect()
    }

    fn files(v: &[PathBuf]) -> Vec<&str> {
        v.iter().map(|f| f.strip_prefix("/w").unwrap_or(f).to_str().unwrap()).collect()
    }

    #[test]
    fn the_deepest_directory_wins() {
        let nodes = graph(&[
            ("root", Some(""), true, &[]),
            ("nested", Some("crates/nested"), true, &[]),
            ("a", Some("crates/a"), true, &[]),
            ("ab", Some("crates/ab"), true, &[]),
        ]);
        let p = plan_of(&nodes, &["src/main.rs", "crates/nested/src/lib.rs", "crates/ab/src/lib.rs", "crates/a/x.rs"]);
        assert_eq!(names(&p).0, ["a", "ab", "nested", "root"]);
        let p = plan_of(&nodes, &["crates/ab/src/lib.rs"]);
        assert_eq!(names(&p).0, ["ab"], "`crates/a` is not a parent of `crates/ab`");
    }

    #[test]
    fn dependents_are_transitive_and_never_also_changed() {
        let nodes = members(&[("core", &[]), ("mid", &[("core", false)]), ("app", &[("mid", false)]), ("lone", &[])]);
        let p = plan_of(&nodes, &["core/src/lib.rs"]);
        assert_eq!(names(&p), (vec!["core"], vec!["app", "mid"]));
        let p = plan_of(&nodes, &["core/src/lib.rs", "mid/src/lib.rs"]);
        assert_eq!(names(&p), (vec!["core", "mid"], vec!["app"]));
    }

    #[test]
    fn a_dev_edge_adds_its_crate_and_stops() {
        let nodes = members(&[("core", &[]), ("mid", &[("core", true)]), ("app", &[("mid", false)])]);
        let p = plan_of(&nodes, &["core/src/lib.rs"]);
        assert_eq!(names(&p), (vec!["core"], vec!["mid"]));
        // Reached by a normal edge as well, it goes on.
        let nodes =
            members(&[("core", &[]), ("x", &[("core", false)]), ("mid", &[("core", true), ("x", false)]), ("app", &[("mid", false)])]);
        assert_eq!(names(&plan_of(&nodes, &["core/x"])).1, ["app", "mid", "x"]);
    }

    #[test]
    fn a_dev_cycle_ends() {
        let nodes = members(&[("a", &[("b", false)]), ("b", &[("a", true)]), ("c", &[("c2", false)]), ("c2", &[("c", false)])]);
        assert_eq!(names(&plan_of(&nodes, &["a/x"])), (vec!["a"], vec!["b"]));
        assert_eq!(names(&plan_of(&nodes, &["c/x"])), (vec!["c"], vec!["c2"]));
    }

    #[test]
    fn users_are_found_through_packages_that_are_not_members() {
        // `app` -> a registry crate (patched to `base`, so the same node) and `app` -> `mid` -> `base`.
        let nodes = graph(&[
            ("base", Some("base"), true, &[]),
            ("mid", Some("vendor/mid"), false, &[("base", false)]),
            ("registry", None, false, &[("base", false)]),
            ("app", Some("app"), true, &[("mid", false)]),
            ("other", Some("other"), true, &[("registry", false)]),
            ("lone", Some("lone"), true, &[]),
        ]);
        let p = plan_of(&nodes, &["base/src/lib.rs"]);
        assert_eq!(names(&p), (vec!["base"], vec!["app", "other"]));
        assert_eq!(p.members, 4);
        assert_eq!(p.path_crates.len(), 0);
    }

    #[test]
    fn a_changed_path_crate_outside_the_workspace_is_a_node_and_unchecked() {
        let nodes = graph(&[
            ("mid", Some("vendor/mid"), false, &[]),
            ("app", Some("app"), true, &[("mid", false)]),
            ("lone", Some("lone"), true, &[]),
        ]);
        let p = plan_of(&nodes, &["vendor/mid/src/lib.rs", "lone/x"]);
        assert_eq!(names(&p), (vec!["lone"], vec!["app"]));
        assert_eq!(files(&p.path_crates), ["vendor/mid/src/lib.rs"]);
        assert_eq!(p.outside.len(), 0);
        assert_eq!(p.unchecked(), [Path::new("/w/vendor/mid/src/lib.rs")]);
        // Not ignorable.
        let p = plan_ignoring(&nodes, &["vendor/mid/src/lib.rs"], &["vendor"]);
        assert_eq!(p.unchecked().len(), 1);
    }

    #[test]
    fn a_crate_cargo_did_not_load_is_unchecked_until_ignored() {
        let nodes = graph(&[("root", Some(""), true, &[]), ("a", Some("a"), true, &[])]);
        let p = plan_of(&nodes, &["fuzz/src/lib.rs", "src/lib.rs", "a/x"]);
        assert_eq!(names(&p).0, ["a", "root"], "the crate around it may test with it");
        assert_eq!(p.unchecked(), [Path::new("/w/fuzz/src/lib.rs")]);
        assert_eq!(plan_ignoring(&nodes, &["fuzz/src/lib.rs"], &["fuzz"]).unchecked().len(), 0);
    }

    #[test]
    fn a_source_file_of_a_member_has_to_be_compiled_unless_ignored() {
        let nodes = graph(&[("root", Some(""), true, &[]), ("a", Some("a"), true, &[]), ("mid", Some("vendor/mid"), false, &[])]);
        // The other three have a reason of their own, or are no source.
        let all = ["a/src/x.rs", "build.rs", "fuzz/src/lib.rs", "vendor/mid/src/lib.rs", "a/README.md"];
        assert_eq!(files(&plan_of(&nodes, &all).sources), ["a/src/x.rs", "build.rs"]);
        let p = plan_ignoring(&nodes, &all, &["a/src"]);
        assert_eq!(files(&p.sources), ["build.rs"]);
        assert_eq!(names(&p).0, ["a", "root"], "its crate is still checked");
        assert_eq!(plan_of(&nodes[1..], &["x.rs"]).sources.len(), 0, "in no crate");
    }

    #[test]
    fn a_directory_touches_every_package_below_it() {
        let nodes = graph(&[
            ("in", Some("sub/crates/in"), true, &[]),
            ("deep", Some("sub/vendor/deep"), false, &[]),
            ("app", Some("app"), true, &[("in", false)]),
            ("sub", Some("subway"), true, &[]),
        ]);
        for dir in ["sub", "sub/"] {
            let p = plan_of(&nodes, &[dir]);
            assert_eq!(names(&p), (vec!["in"], vec!["app"]), "{dir}");
            assert_eq!(p.path_crates.len(), 1, "{dir}");
            assert!(p.outside.is_empty(), "{dir}");
        }
    }

    #[test]
    fn configuration_is_wide_unless_it_is_inside_exactly_one_member() {
        let nodes = members(&[("a", &[]), ("b", &[])]);
        let wide = |file: &str| !plan_of(&nodes, &[file]).workspace_wide.is_empty();
        for file in [
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain",
            "rust-toolchain.toml",
            "clippy.toml",
            ".clippy.toml",
            ".cargo/config.toml",
            ".cargo/deep/x",
            "scripts/clippy.toml",
            "scripts/.cargo/config.toml",
            "../rust-toolchain.toml",
            "../.cargo/config.toml",
        ] {
            assert!(wide(file), "{file}");
        }
        for file in ["a/clippy.toml", "a/.cargo/config.toml", "a/src/.clippy.toml", "a/rust-toolchain", "a/Cargo.toml", "a/src/.cargo/x"] {
            assert!(!wide(file), "{file}");
            assert_eq!(names(&plan_of(&nodes, &[file])).0, ["a"], "{file}");
        }
        // Not configuration.
        assert!(!wide("scripts/Cargo.toml") && !wide("a/Cargo.lock") && !wide(".cargo") && !wide("x/.cargo-ish/y"));
        // Another member below the directory, or a path crate: it is wide.
        let nodes = graph(&[("a", Some("a"), true, &[]), ("b", Some("a/b"), true, &[])]);
        assert_eq!(plan_of(&nodes, &["a/b/clippy.toml"]).workspace_wide.len(), 0);
        assert_ne!(plan_of(&nodes, &["a/clippy.toml"]).workspace_wide.len(), 0);
        let nodes = graph(&[("a", Some("a"), true, &[]), ("v", Some("a/v"), false, &[])]);
        assert_ne!(plan_of(&nodes, &["a/clippy.toml"]).workspace_wide.len(), 0);
    }

    #[test]
    fn a_root_package_also_owns_the_workspace_wide_files() {
        let nodes = graph(&[("root", Some(""), true, &[]), ("a", Some("a"), true, &[])]);
        let p = plan_of(&nodes, &["Cargo.lock"]);
        assert_eq!(names(&p).0, ["root"]);
        assert_eq!(p.workspace_wide, [Path::new("/w/Cargo.lock")]);
        // One crate and nothing else: nothing is left unchecked.
        let p = plan_of(&graph(&[("root", Some(""), true, &[])]), &["Cargo.lock"]);
        assert_eq!(p.unchecked().len(), 0);
        // A member that wasn't changed is.
        assert_eq!(plan_of(&nodes, &["Cargo.lock"]).unchecked(), [Path::new("/w/Cargo.lock")]);
        assert_eq!(plan_of(&nodes, &["Cargo.lock", "a/x"]).unchecked().len(), 0);
        // Narrowed, it is still the root package's file.
        let nodes = graph(&[("root", Some(""), true, &[]), ("a", Some("a"), true, &[]), ("b", Some("b"), true, &[])]);
        let p = plan_of_lock(&nodes, &[("a", "0.0.0")]);
        assert_eq!((names(&p).0, p.unchecked().len()), (vec!["a", "root"], 0));
    }

    #[test]
    fn whoever_reaches_a_package_the_lockfile_changed_is_changed() {
        let nodes = graph(&[
            ("deep", None, false, &[]),
            ("registry", None, false, &[("deep", false)]),
            ("mid", Some("vendor/mid"), false, &[("registry", false)]),
            ("a", Some("a"), true, &[("mid", false)]),
            ("uses-a", Some("uses-a"), true, &[("a", false)]),
            ("tests-a", Some("tests-a"), true, &[("a", true)]),
            ("uses-tests-a", Some("uses-tests-a"), true, &[("tests-a", false)]),
            ("uses-that", Some("uses-that"), true, &[("uses-tests-a", false)]),
            ("lone", Some("lone"), true, &[]),
        ]);
        let p = plan_of_lock(&nodes, &[("deep", "0.0.0")]);
        // The dev edge is reached and not passed; its crate is then one that changed, with dependents.
        assert_eq!(names(&p), (vec!["a", "tests-a", "uses-a"], vec!["uses-tests-a", "uses-that"]));
        assert_eq!(p.unchecked().len(), 0, "no file of `mid` changed");

        let p = plan_of_lock(&nodes, &[("lone", "0.0.0")]);
        assert_eq!(names(&p), (vec!["lone"], vec![]));

        // Another version isn't in the graph: what is there is still checked.
        let p = plan_of_lock(&nodes, &[("lone", "0.0.0"), ("deep", "0.0.1")]);
        assert_eq!(names(&p).0, ["lone"]);
        assert_eq!(p.unchecked(), [Path::new("/w/Cargo.lock")]);
        // Nor is the same one from another source.
        let fork = Locked { name: "deep".into(), version: "0.0.0".into(), source: Some("fork".into()) };
        let mut narrowed = Narrowed::default();
        narrowed.lock(&nodes, "/w/Cargo.lock".into(), Some(&[fork]));
        assert_eq!(narrowed, Narrowed::default());

        narrowed.lock(&nodes, "/w/Cargo.lock".into(), None);
        narrowed.manifest(&nodes, "/w/Cargo.toml".into(), None);
        assert_eq!(narrowed, Narrowed::default());
    }

    #[test]
    fn a_workspace_dependency_seeds_who_lists_it_and_every_package_of_its_name() {
        let mut nodes = graph(&[
            ("dep", None, false, &[]),
            ("registry", None, false, &[("dep", false)]),
            ("lists", Some("lists"), true, &[("dep", true)]),
            ("through", Some("through"), true, &[("registry", false)]),
            ("off", Some("off"), true, &[]),
            ("lone", Some("lone"), true, &[]),
        ]);
        // Optional, or for another platform: not in the graph, as `gone` is for everyone. `dep` is, but not by `dep-2`.
        nodes[4].lists.extend([("dep-key", "dep"), ("gone-key", "gone"), ("dep-2", "dep")].map(|(k, n)| (k.into(), n.into())));
        let seeds = |key: &str| {
            let mut narrowed = Narrowed::default();
            narrowed.manifest(&nodes, "/w/Cargo.toml".into(), Some(&BTreeSet::from([key.to_owned()])));
            narrowed
        };
        let p = plan(Path::new("/w"), &nodes, &["/w/Cargo.toml".into()], &seeds("dep-key"), &[], &[]);
        assert_eq!(names(&p), (vec!["lists", "off", "through"], vec![]));
        assert_eq!(p.unchecked().len(), 0);
        // By its key, not its name.
        assert_eq!(seeds("dep").seeds.len(), 0);

        for (key, changed) in [("gone-key", &["off"][..]), ("dep-2", &["lists", "off", "through"])] {
            let p = plan(Path::new("/w"), &nodes, &["/w/Cargo.toml".into()], &seeds(key), &[], &[]);
            assert_eq!(names(&p).0, changed, "{key}");
            assert_eq!(p.unchecked(), [Path::new("/w/Cargo.toml")], "{key}");
        }
    }

    #[test]
    fn files_in_no_crate_are_listed_sorted_once_and_ignored_by_whole_components() {
        let nodes = members(&[("a", &[])]);
        let p = plan_of(&nodes, &["README.md", "docs/x.md", "README.md", "../elsewhere"]);
        assert_eq!(p.changed.len(), 0);
        assert_eq!(files(&p.outside), ["../elsewhere", "README.md", "docs/x.md"]);

        let all = ["README.md", "docs/x.md", "docs/sub/y.md", "docsy.md", "a/docs/z.md"];
        let p = plan_ignoring(&nodes, &all, &["docs", "README.md"]);
        assert_eq!(files(&p.outside), ["docsy.md"]);
        assert_eq!(names(&p).0, ["a"], "a crate's file is its own");
        let p = plan_ignoring(&nodes, &all, &["a", "docs/"]);
        assert_eq!(files(&p.outside), ["README.md", "docsy.md"]);
        let p = plan_ignoring(&nodes, &["Cargo.toml"], &["Cargo.toml"]);
        assert_eq!(p.unchecked().len(), 1, "a workspace-wide file is not ignorable");
    }

    /// What `cargo tree` says: each package with its features.
    fn features(of: &[(&str, &str)]) -> Features {
        of.iter().map(|&(name, features)| (format!("{name} v0.0.0"), BTreeSet::from([features.to_owned()]))).collect()
    }

    #[test]
    fn who_uses_a_package_whose_features_changed_is_found() {
        let nodes = graph(&[
            ("serde", None, false, &[]),
            ("log", None, false, &[]),
            ("a", Some("a"), true, &[("serde", false)]),
            ("b", Some("b"), true, &[("serde", false)]),
            ("user", Some("user"), true, &[("b", false)]),
            ("lone", Some("lone"), true, &[("log", false)]),
        ]);
        let now = features(&[("serde", "std"), ("log", ""), ("new", "x")]);
        let refeatured = refeatured(&nodes, &now, &features(&[("serde", "derive,std"), ("log", ""), ("gone", "x")]));
        assert_eq!(refeatured, BTreeSet::from([0]));
        let narrowed = Narrowed { features: refeatured, ..Narrowed::default() };
        let p = plan(Path::new("/w"), &nodes, &[PathBuf::from("/w/a/Cargo.toml")], &narrowed, &[], &[]);
        assert_eq!((names(&p), strs(&p.found)), ((vec!["a", "b", "user"], vec![]), vec!["b", "user"]));
    }

    #[test]
    fn who_uses_what_a_step_builds_with_other_features_is_asked() {
        let nodes = graph(&[
            ("serde", None, false, &[]),
            ("log", None, false, &[]),
            ("b", Some("b"), true, &[("serde", false), ("log", false)]),
            ("c", Some("c"), true, &[("log", true)]),
            ("lone", Some("lone"), true, &[("serde", false)]),
        ]);
        let whole = features(&[("serde", ""), ("log", "std")]);
        let names = |step| askers(&nodes, &step, &whole).into_iter().map(|k| k.name).collect::<Vec<_>>();
        assert_eq!(names(features(&[("serde", ""), ("log", "")])), ["b", "c"]);
        assert_eq!(names(features(&[("serde", ""), ("log", "std")])), [""; 0]);
    }
}
