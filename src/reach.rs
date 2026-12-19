//! Which crates of a workspace a change reaches, from the change's paths, `Cargo.lock` and where each package by path
//! is. No I/O: for a caller that reads a repository through an API and has no checkout, no cargo and no git.
//!
//! It answers from less than `one-unit affected`, which asks cargo for the resolved graph, so it answers wider, never
//! narrower:
//!
//! - `Cargo.lock` doesn't say which edges are dev-dependencies, so every edge is followed: a crate that uses a changed
//!   crate only in its tests is a dependent, and so are its users.
//! - It doesn't read the root `Cargo.toml`: a change to it reaches every crate.
//! - Nor a package's own `Cargo.toml`, which can turn on a feature of a dependency that others share: cargo builds that
//!   dependency once for the workspace, with the features of all its users, so the others change too. A change to one
//!   reaches every crate. (`affected` compares the features cargo resolves before and after, which needs cargo.)
//! - A changed path that no package by path holds, or a file that configures cargo, rustup or clippy for more than one
//!   crate, reaches every crate. A caller that knows a path can't affect a crate (documentation) leaves it out.
//!
//! [`Reach::Everything`] is `affected`'s exit 125: "can't tell", which is every crate, never none.

use std::collections::{BTreeMap, BTreeSet};

use crate::deps;

/// A package by path: its name in `Cargo.lock`, and its directory relative to the repository's root, with `/` between
/// the parts and no `/` at either end (`""` for a package at the root).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Package<'a> {
    pub name: &'a str,
    pub dir: &'a str,
}

/// What a change reaches.
#[derive(Debug, PartialEq, Eq)]
pub enum Reach {
    /// Packages by path, by name, each list sorted and without duplicates.
    Crates {
        /// Those with a changed file, or a changed locked package.
        changed: Vec<String>,
        /// Those that use a changed one, directly or not, and aren't changed themselves.
        dependents: Vec<String>,
    },
    /// Every crate, and why: the first thing that can't be narrowed.
    Everything(String),
}

/// Files that configure cargo, rustup or clippy for the directory they are in and all below it.
const CONFIG: [&str; 4] = ["rust-toolchain", "rust-toolchain.toml", "clippy.toml", ".clippy.toml"];

/// Which crates the change to `changed` (paths relative to the root, as [`Package::dir`]) reaches. `lock` is the root
/// `Cargo.lock` after the change, and `old_lock` before it, when the change edits it: then only the packages that it
/// makes new or different are changed.
pub fn reach(lock: &str, old_lock: Option<&str>, packages: &[Package<'_>], changed: &[&str]) -> Reach {
    let everything = |why: String| Reach::Everything(why);
    let Some(graph) = deps::graph(lock) else { return everything("Cargo.lock can't be read".into()) };
    let by_path: Vec<usize> = (0..graph.len()).filter(|&i| graph[i].package.source.is_none()).collect();
    let mut dirs = BTreeMap::new();
    for &i in &by_path {
        let name = graph[i].package.name.as_str();
        let mut placed = packages.iter().filter(|p| p.name == name);
        match (placed.next(), placed.next()) {
            (Some(package), None) => dirs.insert(i, package.dir),
            (None, _) => return everything(format!("no directory for the package `{name}`")),
            (Some(_), Some(_)) => return everything(format!("two directories for the package `{name}`")),
        };
    }

    let mut touched = BTreeSet::new();
    for &path in changed {
        if path == "Cargo.toml" {
            return everything("the root Cargo.toml changed".into());
        }
        if path.strip_suffix("Cargo.toml").is_some_and(|dir| dirs.values().any(|d| *d == dir.trim_end_matches('/'))) {
            return everything(format!("{path} changed, and features unify across the workspace"));
        }
        if path == "Cargo.lock" {
            let narrowed = old_lock.and_then(|old| deps::changed_packages(old, lock));
            let Some(packages) = narrowed else { return everything("Cargo.lock changed in a way that can't be narrowed".into()) };
            for package in packages {
                let same = |u: &deps::Uses| u.package == package;
                let Some(i) = graph.iter().position(same) else { return everything(format!("`{}` isn't in Cargo.lock", package.name)) };
                touched.insert(i);
            }
            continue;
        }
        let owner = owner(&dirs, path);
        if let Some(dir) = config_dir(path)
            && !owner.is_some_and(|o| dirs.iter().all(|(&i, d)| i == o || !within(d, dir)) && within(dir, dirs[&o]))
        {
            return everything(format!("{path} configures more than one crate"));
        }
        // A directory, such as a submodule, holds every package below it.
        let below: Vec<usize> = dirs.iter().filter(|(_, d)| within(d, path) && **d != path).map(|(&i, _)| i).collect();
        match owner {
            Some(o) => touched.insert(o),
            None if below.is_empty() => return everything(format!("{path} is in no crate")),
            None => false,
        };
        touched.extend(below);
    }

    let users = users_of(&graph, &touched);
    let names = |set: &BTreeSet<usize>| -> Vec<String> {
        let names: BTreeSet<&str> = set.iter().filter(|i| dirs.contains_key(i)).map(|&i| graph[i].package.name.as_str()).collect();
        names.into_iter().map(str::to_owned).collect()
    };
    let changed = names(&touched);
    let dependents: Vec<String> = names(&users).into_iter().filter(|name| !changed.contains(name)).collect();
    Reach::Crates { changed, dependents }
}

/// Whether `path` is `dir` or below it.
fn within(path: &str, dir: &str) -> bool {
    dir.is_empty() || path == dir || path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))
}

/// The package by path whose directory is the deepest one that holds `path`.
fn owner(dirs: &BTreeMap<usize, &str>, path: &str) -> Option<usize> {
    dirs.iter().filter(|(_, d)| within(path, d)).max_by_key(|(_, d)| if d.is_empty() { 0 } else { d.split('/').count() }).map(|(&i, _)| i)
}

/// The directory a configuration file applies to, if `path` is one: `.cargo/` anywhere, or one of [`CONFIG`].
fn config_dir(path: &str) -> Option<&str> {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    if CONFIG.contains(&name) {
        return Some(dir);
    }
    if path.starts_with(".cargo/") {
        return Some("");
    }
    path.find("/.cargo/").map(|at| &path[..at])
}

/// The packages that use one of `used`, directly or not.
fn users_of(graph: &[deps::Uses], used: &BTreeSet<usize>) -> BTreeSet<usize> {
    let mut users = vec![Vec::new(); graph.len()];
    for (user, uses) in graph.iter().enumerate() {
        for dependency in &uses.dependencies {
            for to in resolve(graph, dependency) {
                users[to].push(user);
            }
        }
    }
    let mut found = BTreeSet::new();
    let mut queue: Vec<usize> = used.iter().copied().collect();
    while let Some(at) = queue.pop() {
        for &user in &users[at] {
            if found.insert(user) {
                queue.push(user);
            }
        }
    }
    found
}

/// The packages a dependency entry can name. Cargo writes the version and source only when the name alone is ambiguous;
/// an entry it can't tell apart names every package that fits, which only widens the answer.
pub(crate) fn resolve<'a>(graph: &'a [deps::Uses], entry: &'a str) -> impl Iterator<Item = usize> + 'a {
    let mut parts = entry.splitn(3, ' ');
    let (name, version) = (parts.next().unwrap_or_default(), parts.next());
    (0..graph.len()).filter(move |&i| graph[i].package.name == name && version.is_none_or(|v| graph[i].package.version == v))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A workspace: `core` at `crates/core`, `db` and `web` use it, `app` uses `web`, `tool` uses nothing; `serde` from
    /// the registry is used by `core`.
    const LOCK: &str = r#"# This file is automatically @generated by Cargo.
# It is not intended for manual editing.
version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "web",
]

[[package]]
name = "core"
version = "0.1.0"
dependencies = [
 "serde",
]

[[package]]
name = "db"
version = "0.1.0"
dependencies = [
 "core",
]

[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aa"

[[package]]
name = "tool"
version = "0.1.0"

[[package]]
name = "web"
version = "0.1.0"
dependencies = [
 "core",
 "serde",
]
"#;

    const PACKAGES: [Package<'static>; 5] = [
        Package { name: "app", dir: "apps/app" },
        Package { name: "core", dir: "crates/core" },
        Package { name: "db", dir: "crates/db" },
        Package { name: "tool", dir: "tools/tool" },
        Package { name: "web", dir: "crates/web" },
    ];

    fn crates(changed: &[&str], dependents: &[&str]) -> Reach {
        let owned = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect();
        Reach::Crates { changed: owned(changed), dependents: owned(dependents) }
    }

    fn everything(reach: &Reach) -> bool {
        matches!(reach, Reach::Everything(_))
    }

    #[test]
    fn a_change_reaches_its_crate_and_every_user_of_it() {
        assert_eq!(reach(LOCK, None, &PACKAGES, &["crates/core/src/lib.rs"]), crates(&["core"], &["app", "db", "web"]));
        assert_eq!(reach(LOCK, None, &PACKAGES, &["crates/web/src/lib.rs"]), crates(&["web"], &["app"]));
        assert_eq!(reach(LOCK, None, &PACKAGES, &["apps/app/src/main.rs", "tools/tool/x"]), crates(&["app", "tool"], &[]));
        assert_eq!(reach(LOCK, None, &PACKAGES, &["crates/core/a", "crates/web/b"]), crates(&["core", "web"], &["app", "db"]));
        assert_eq!(reach(LOCK, None, &PACKAGES, &[]), crates(&[], &[]));
    }

    #[test]
    fn a_name_that_starts_like_a_directory_is_not_in_it() {
        assert!(everything(&reach(LOCK, None, &PACKAGES, &["crates/core2/src/lib.rs"])));
        assert!(everything(&reach(LOCK, None, &PACKAGES, &["crates/corefile"])));
    }

    #[test]
    fn a_directory_that_holds_packages_reaches_them() {
        assert_eq!(reach(LOCK, None, &PACKAGES, &["crates"]), crates(&["core", "db", "web"], &["app"]));
    }

    #[test]
    fn what_cant_be_told_is_every_crate() {
        // A package's manifest can turn on features of a dependency `app` shares: that changes how `app` builds.
        for path in [
            "Cargo.toml",
            "Cargo.lock",
            "README.md",
            ".cargo/config.toml",
            "rust-toolchain.toml",
            "crates/clippy.toml",
            "tools/tool/Cargo.toml",
        ] {
            assert!(everything(&reach(LOCK, None, &PACKAGES, &[path])), "{path}");
        }
        assert!(everything(&reach("not a lockfile", None, &PACKAGES, &["crates/core/a"])));
        assert!(everything(&reach(LOCK, None, &PACKAGES[1..], &["crates/core/a"])), "app has no directory");
        let twice = [PACKAGES.as_slice(), &[Package { name: "core", dir: "else" }]].concat();
        assert!(everything(&reach(LOCK, None, &twice, &["crates/core/a"])));
    }

    #[test]
    fn configuration_of_one_crate_is_that_crates() {
        assert_eq!(reach(LOCK, None, &PACKAGES, &["crates/web/clippy.toml"]), crates(&["web"], &["app"]));
        assert_eq!(reach(LOCK, None, &PACKAGES, &["tools/tool/.cargo/config.toml"]), crates(&["tool"], &[]));
    }

    #[test]
    fn a_narrowed_lockfile_reaches_the_users_of_what_it_changed() {
        let new = LOCK.replace("version = \"1.0.0\"", "version = \"1.0.1\"").replace("checksum = \"aa\"", "checksum = \"bb\"");
        assert_eq!(reach(&new, Some(LOCK), &PACKAGES, &["Cargo.lock"]), crates(&[], &["app", "core", "db", "web"]));
        let added = format!("{LOCK}\n[[package]]\nname = \"extra\"\nversion = \"0.1.0\"\n");
        assert!(everything(&reach(&added, Some(LOCK), &PACKAGES, &["Cargo.lock"])), "a new package by path has no directory");
    }

    #[test]
    fn an_entry_with_a_version_names_only_that_version() {
        let two = LOCK.replace(" \"serde\",", " \"serde 1.0.0\",")
            + "\n[[package]]\nname = \"serde\"\nversion = \"2.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"cc\"\n";
        let graph = deps::graph(&two).expect("a lockfile");
        let serde2 = graph.iter().position(|u| u.package.version == "2.0.0").expect("serde 2");
        assert!(users_of(&graph, &BTreeSet::from([serde2])).is_empty(), "core and web name serde 1.0.0");
    }
}
