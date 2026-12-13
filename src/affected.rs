//! Which crates a change touches, from the workspace's shape and the changed paths. No I/O.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// A workspace member and the members it depends on.
pub(crate) struct Member {
    pub(crate) name: String,
    pub(crate) dir: PathBuf,
    pub(crate) deps: Vec<Dep>,
}

pub(crate) struct Dep {
    pub(crate) name: String,
    /// A dev-dependency: the member's tests use it, its users don't.
    pub(crate) dev: bool,
}

/// What a change touches. Each list is sorted and has no duplicates.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) changed: Vec<String>,
    /// Members that use a changed one, and are not changed themselves.
    pub(crate) dependents: Vec<String>,
    /// Files at the workspace root that can break any member.
    pub(crate) workspace_wide: Vec<PathBuf>,
    /// Files in no member.
    pub(crate) outside: Vec<PathBuf>,
}

/// Files that configure the whole workspace, by their name at its root. `.cargo/` is the other.
const WORKSPACE_WIDE: [&str; 6] = ["Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml", "clippy.toml", ".clippy.toml"];

/// `root` and every path are absolute and canonical on their directories.
pub(crate) fn plan(root: &Path, members: &[Member], changed: &[PathBuf]) -> Plan {
    let mut changed_crates = BTreeSet::new();
    let mut outside = BTreeSet::new();
    let mut wide = BTreeSet::new();
    for path in changed {
        // A root package owns these too: in a repository of one crate, that is every crate.
        let is_wide = is_workspace_wide(root, path);
        if is_wide {
            wide.insert(path.clone());
        }
        if let Some(owner) = members.iter().filter(|m| path.starts_with(&m.dir)).max_by_key(|m| m.dir.components().count()) {
            changed_crates.insert(owner.name.as_str());
        } else if !is_wide {
            outside.insert(path.clone());
        }
    }

    // Users of a changed crate, and of those. A dev edge adds the user but is not followed.
    let mut expanded = changed_crates.clone();
    let mut queue: Vec<&str> = changed_crates.iter().copied().collect();
    let mut dependents = BTreeSet::new();
    while let Some(used) = queue.pop() {
        for user in members.iter().filter(|m| !changed_crates.contains(m.name.as_str())) {
            for dep in user.deps.iter().filter(|d| d.name == used) {
                dependents.insert(user.name.as_str());
                if !dep.dev && expanded.insert(user.name.as_str()) {
                    queue.push(user.name.as_str());
                }
            }
        }
    }

    Plan {
        changed: changed_crates.into_iter().map(str::to_owned).collect(),
        dependents: dependents.into_iter().map(str::to_owned).collect(),
        workspace_wide: wide.into_iter().collect(),
        outside: outside.into_iter().collect(),
    }
}

fn is_workspace_wide(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else { return false };
    let mut parts = rel.components();
    match (parts.next(), parts.next()) {
        (Some(first), None) => WORKSPACE_WIDE.iter().any(|name| first.as_os_str() == *name),
        (Some(first), Some(_)) => first.as_os_str() == ".cargo",
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(name: &str, dir: &str, deps: &[(&str, bool)]) -> Member {
        let deps = deps.iter().map(|&(name, dev)| Dep { name: name.into(), dev }).collect();
        Member { name: name.into(), dir: Path::new("/w").join(dir), deps }
    }

    fn plan_of(members: &[Member], files: &[&str]) -> Plan {
        let files: Vec<PathBuf> = files.iter().map(|f| Path::new("/w").join(f)).collect();
        plan(Path::new("/w"), members, &files)
    }

    fn names(plan: &Plan) -> (Vec<&str>, Vec<&str>) {
        (strs(&plan.changed), strs(&plan.dependents))
    }

    fn strs(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }

    #[test]
    fn the_deepest_directory_wins() {
        let members =
            [member("root", "", &[]), member("nested", "crates/nested", &[]), member("a", "crates/a", &[]), member("ab", "crates/ab", &[])];
        let p = plan_of(&members, &["src/main.rs", "crates/nested/src/lib.rs", "crates/ab/src/lib.rs", "crates/a/x.rs"]);
        assert_eq!(names(&p).0, ["a", "ab", "nested", "root"]);
        let p = plan_of(&members, &["crates/ab/src/lib.rs"]);
        assert_eq!(names(&p).0, ["ab"], "`crates/a` is not a parent of `crates/ab`");
    }

    #[test]
    fn dependents_are_transitive_and_never_also_changed() {
        let members = [
            member("core", "core", &[]),
            member("mid", "mid", &[("core", false)]),
            member("app", "app", &[("mid", false)]),
            member("lone", "lone", &[]),
        ];
        let p = plan_of(&members, &["core/src/lib.rs"]);
        assert_eq!(names(&p), (vec!["core"], vec!["app", "mid"]));
        let p = plan_of(&members, &["core/src/lib.rs", "mid/src/lib.rs"]);
        assert_eq!(names(&p), (vec!["core", "mid"], vec!["app"]));
    }

    #[test]
    fn a_dev_edge_adds_its_crate_and_stops() {
        let members = [member("core", "core", &[]), member("mid", "mid", &[("core", true)]), member("app", "app", &[("mid", false)])];
        let p = plan_of(&members, &["core/src/lib.rs"]);
        assert_eq!(names(&p), (vec!["core"], vec!["mid"]));
        // Reached by a normal edge as well, it goes on.
        let members = [
            member("core", "core", &[]),
            member("x", "x", &[("core", false)]),
            member("mid", "mid", &[("core", true), ("x", false)]),
            member("app", "app", &[("mid", false)]),
        ];
        assert_eq!(names(&plan_of(&members, &["core/x"])).1, ["app", "mid", "x"]);
    }

    #[test]
    fn a_dev_cycle_ends() {
        let members = [
            member("a", "a", &[("b", false)]),
            member("b", "b", &[("a", true)]),
            member("c", "c", &[("c2", false)]),
            member("c2", "c2", &[("c", false)]),
        ];
        assert_eq!(names(&plan_of(&members, &["a/x"])), (vec!["a"], vec!["b"]));
        assert_eq!(names(&plan_of(&members, &["c/x"])), (vec!["c"], vec!["c2"]));
    }

    #[test]
    fn root_cargo_toml_is_workspace_wide_and_a_members_own_is_only_theirs() {
        let members = [member("a", "a", &[])];
        let p = plan_of(
            &members,
            &["Cargo.toml", "Cargo.lock", ".cargo/config.toml", "rust-toolchain.toml", "clippy.toml", "a/Cargo.toml", "a/clippy.toml"],
        );
        assert_eq!(names(&p).0, ["a"]);
        assert_eq!(p.workspace_wide.len(), 5);
        assert!(p.workspace_wide.iter().all(|f| f.parent() == Some(Path::new("/w")) || f.starts_with("/w/.cargo")));
        assert_eq!(p.outside.len(), 0);
        let p = plan_of(&members, &["a/Cargo.toml"]);
        assert_eq!(p.workspace_wide.len(), 0);
    }

    #[test]
    fn a_root_package_also_owns_the_workspace_wide_files() {
        let p = plan_of(&[member("root", "", &[]), member("a", "a", &[])], &["Cargo.lock"]);
        assert_eq!(names(&p).0, ["root"]);
        assert_eq!(p.workspace_wide, [Path::new("/w/Cargo.lock")]);
    }

    #[test]
    fn files_in_no_member_are_listed_and_sorted_once() {
        let members = [member("a", "a", &[])];
        let p = plan_of(&members, &["README.md", "docs/x.md", "README.md", "../elsewhere"]);
        assert_eq!(p.changed.len(), 0);
        let outside: Vec<_> = p.outside.iter().map(|f| f.to_str().unwrap()).collect();
        assert_eq!(outside, ["/w/../elsewhere", "/w/README.md", "/w/docs/x.md"]);
    }
}
