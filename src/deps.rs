//! What a change to `Cargo.lock` or the root `Cargo.toml` is about, from its old and new text, and the features of each
//! package, from what `cargo tree` prints. No I/O.
//!
//! `None` means it can't be narrowed. These are line scanners for the forms cargo and people write, not TOML parsers:
//! what they don't recognize could affect any crate.

use std::collections::{BTreeMap, BTreeSet};

/// Lines that belong together, without the blank ones and the comments.
type Lines<'a> = Vec<&'a str>;

/// A package as `Cargo.lock` names it.
#[derive(Debug, PartialEq, Eq)]
pub struct Locked {
    pub name: String,
    pub version: String,
    /// A package by path has none.
    pub source: Option<String>,
}

/// The packages that are new or different in the new lockfile. One that is only gone is not listed: whatever used it
/// is different too.
pub fn changed_packages(old: &str, new: &str) -> Option<Vec<Locked>> {
    let ((old_rest, old), (new_rest, new)) = (packages(old)?, packages(new)?);
    let known = new_rest.contains(&"version = 3") || new_rest.contains(&"version = 4");
    if !known || old_rest != new_rest {
        return None;
    }
    Some(new.into_iter().filter(|(block, _)| !old.contains_key(block)).map(|(_, package)| package).collect())
}

/// The lines outside every `[[package]]`, and each package by its lines.
fn packages(text: &str) -> Option<(Lines<'_>, BTreeMap<Lines<'_>, Locked>)> {
    let mut sections = vec![Vec::new()];
    for line in lines(text)? {
        if line.starts_with('[') {
            sections.push(Vec::new());
        }
        sections.last_mut()?.push(line);
    }
    let (blocks, rest): (Vec<_>, Vec<_>) = sections.into_iter().partition(|s| s.first() == Some(&"[[package]]"));
    let mut packages = BTreeMap::new();
    for block in blocks {
        let package = locked(&block)?;
        if packages.insert(block, package).is_some() {
            return None;
        }
    }
    Some((rest.concat(), packages))
}

fn locked(block: &[&str]) -> Option<Locked> {
    let mut fields = BTreeMap::new();
    let mut in_list = false;
    for line in block.iter().skip(1) {
        if in_list {
            in_list = *line != "]";
            if in_list {
                string(line.trim_start().strip_suffix(',')?)?;
            }
            continue;
        }
        match line.split_once(" = ")? {
            ("dependencies", "[") => in_list = true,
            (key @ ("name" | "version" | "source" | "checksum"), value) => {
                if fields.insert(key, string(value)?).is_some() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    let package = Locked { name: fields.remove("name")?, version: fields.remove("version")?, source: fields.remove("source") };
    (!in_list).then_some(package)
}

/// A package of `Cargo.lock` and what it uses, each as the lockfile names it: `name`, `name version` or
/// `name version (source)`.
#[derive(Debug, PartialEq, Eq)]
pub struct Uses {
    pub package: Locked,
    pub dependencies: Vec<String>,
}

/// Every package of `Cargo.lock` with what it uses, in the order of the file. `None` when it isn't a lockfile of
/// version 3 or 4 that these scanners read.
pub fn graph(text: &str) -> Option<Vec<Uses>> {
    let (rest, packages) = packages(text)?;
    if !rest.contains(&"version = 3") && !rest.contains(&"version = 4") {
        return None;
    }
    let mut all = Vec::new();
    for (block, package) in packages {
        // Cargo writes the list one entry per line. Any other form would read as no dependencies, which answers
        // narrower than the truth, so it isn't read at all.
        if block.iter().any(|line| line.starts_with("dependencies") && *line != "dependencies = [") {
            return None;
        }
        let list = block.iter().skip_while(|line| **line != "dependencies = [").skip(1).take_while(|line| **line != "]");
        let dependencies = list.map(|line| string(line.trim_start().strip_suffix(',')?)).collect::<Option<_>>()?;
        all.push(Uses { package, dependencies });
    }
    Some(all)
}

fn string(value: &str) -> Option<String> {
    let inner = value.strip_prefix('"')?.strip_suffix('"')?;
    (!inner.contains(['"', '\\'])).then(|| inner.to_owned())
}

/// What `features` reads: `cargo tree --charset utf8 --format` with this.
pub const TREE: &str = "{p}\t{f}";

/// The features of each package that cargo builds. One that is built for the host as well, for a build script or a macro, is
/// there twice, as its features can be others. A package by path goes by its name and directory, because a change can give it
/// another version, and the others by name, version and source.
pub type Features = BTreeMap<String, String>;

/// From `cargo tree`, with `prefix` taken off every directory.
pub fn features(tree: &str, prefix: &str) -> Features {
    let mut all = Features::new();
    // Of the packages that a line is below: whether it is built for the host, and whether what it uses is.
    let mut above = Vec::<(bool, bool)>::new();
    for line in tree.lines() {
        let text = line.trim_start_matches(['│', '├', '└', '─', ' ']);
        let depth = (line.chars().count() - text.chars().count()) / 4;
        let Some((package, features)) = text.split_once('\t') else {
            // `[build-dependencies]` or `[dev-dependencies]`, as far in as the package they are of.
            if let Some((host, uses)) = above.get_mut(depth) {
                *uses = *host || text == "[build-dependencies]";
            }
            continue;
        };
        let host = package.contains(" (proc-macro)") || depth.checked_sub(1).and_then(|user| above.get(user)).is_some_and(|user| user.1);
        above.truncate(depth);
        above.push((host, host));
        let package = package.replacen(" (proc-macro)", "", 1);
        let mut key = match (package.split_once(' '), package.split_once(" (/")) {
            (Some((name, _)), Some((_, dir))) => {
                let dir = format!("/{dir}");
                format!("{name} ({}", dir.strip_prefix(prefix).unwrap_or(&dir))
            }
            _ => package,
        };
        if host {
            key.push_str(" [host]");
        }
        // Cargo marks a package whose own dependencies it printed before.
        all.insert(key, features.trim_end_matches(" (*)").to_owned());
    }
    all
}

/// Whether a key of `Features` is this package.
pub fn is_key(key: &str, name: &str, version: &str, by_path: bool) -> bool {
    let Some(rest) = key.strip_prefix(name) else { return false };
    if by_path {
        return rest.starts_with(" (");
    }
    rest.strip_prefix(" v").and_then(|r| r.strip_prefix(version)).is_some_and(|r| r.is_empty() || r.starts_with(' '))
}

/// The keys of `[workspace.dependencies]` whose entries are new, different or gone, if that is all that changed in the
/// root manifest.
pub fn changed_workspace_deps(old: &str, new: &str) -> Option<BTreeSet<String>> {
    let ((old_rest, old), (new_rest, new)) = (workspace_deps(old)?, workspace_deps(new)?);
    if old_rest != new_rest {
        return None;
    }
    Some(old.keys().chain(new.keys()).filter(|key| old.get(*key) != new.get(*key)).map(|key| (*key).to_owned()).collect())
}

/// Whether the table `[<of>.metadata.one-unit]` is there in both and the same. Written in another form, it counts as different.
pub fn same_lists(old: &str, new: &str, of: &str) -> bool {
    let header = format!("[{of}.metadata.one-unit]");
    let table = |text| -> Option<Lines<'_>> {
        let mut lines = plain_lines(text)?.skip_while(|line| line.trim() != header);
        lines.next()?;
        Some(lines.take_while(|line| !line.trim_start().starts_with('[')).collect())
    };
    table(old).is_some_and(|old| Some(old) == table(new))
}

/// The lines of every other section, and the lines of each workspace dependency by its key.
fn workspace_deps(text: &str) -> Option<(Lines<'_>, BTreeMap<&str, Lines<'_>>)> {
    let (mut rest, mut entries, mut headers) = (Vec::new(), BTreeMap::<_, Lines>::new(), BTreeSet::new());
    let mut in_table = false;
    let mut key = None;
    let mut depth = 0;
    for line in plain_lines(text)? {
        let bare = line.trim();
        let continues = depth > 0;
        depth = nesting(line, depth)?;
        if !continues && bare.starts_with('[') {
            in_table = bare == "[workspace.dependencies]";
            key = match bare.strip_prefix("[workspace.dependencies.") {
                Some(sub) => Some(name(sub.strip_suffix(']')?)?),
                None => None,
            };
            if depth > 0 || ((in_table || key.is_some()) && !headers.insert((in_table, key))) {
                return None;
            }
            if in_table {
                continue;
            }
        } else if !continues && in_table {
            let (before, after) = bare.split_at(bare.find(['=', '.', ' ', '\t'])?);
            if !after.trim_start().starts_with(['=', '.']) {
                return None;
            }
            key = Some(name(before)?);
        }
        match key {
            Some(key) => entries.entry(key).or_default().push(line),
            None => rest.push(line),
        }
    }
    (depth == 0).then_some((rest, entries))
}

/// A bare or quoted key with nothing in it but what a crate's name has.
fn name(key: &str) -> Option<&str> {
    let quoted = |q: char| key.strip_prefix(q).and_then(|k| k.strip_suffix(q));
    let key = quoted('"').or_else(|| quoted('\'')).unwrap_or(key);
    (!key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')).then_some(key)
}

/// How many brackets are open after this line, when `depth` were before it.
fn nesting(line: &str, mut depth: usize) -> Option<usize> {
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '#' => break,
            '[' | '{' => depth += 1,
            ']' | '}' => depth = depth.checked_sub(1)?,
            '"' | '\'' => loop {
                match chars.next()? {
                    '\\' if c == '"' => drop(chars.next()?),
                    end if end == c => break,
                    _ => {}
                }
            },
            _ => {}
        }
    }
    Some(depth)
}

/// `None` if there is a multi-line string, which can hold anything, a header too.
fn plain_lines(text: &str) -> Option<impl Iterator<Item = &str>> {
    (!text.contains("\"\"\"") && !text.contains("'''")).then(|| lines(text))?
}

/// Every line but the blank ones and the comments. `None` for line ends that aren't `\n`.
fn lines(text: &str) -> Option<impl Iterator<Item = &str>> {
    let says_something = |line: &&str| !line.trim().is_empty() && !line.trim_start().starts_with('#');
    (!text.contains('\r')).then(|| text.lines().filter(says_something))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_reads_only_the_lists_cargo_writes() {
        let lock = |deps: &str| {
            format!(
                "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"0.1.0\"\n{deps}\n[[package]]\nname = \"b\"\nversion = \"0.1.0\"\n"
            )
        };
        let read = graph(&lock("dependencies = [\n \"b\",\n]\n")).expect("cargo's form");
        assert_eq!(read[0].dependencies, ["b"]);
        assert_eq!(graph(&lock("dependencies = [\"b\"]\n")), None, "one line would read as no dependencies");
        assert_eq!(graph(&lock("dependencies=[\n \"b\",\n]\n")), None);
    }

    const LOCK: &str = r#"# This file is automatically @generated by Cargo.
version = 4

[[package]]
name = "app"
version = "0.0.0"
dependencies = [
 "log",
 "rand 0.8.5",
]

[[package]]
name = "log"
version = "0.4.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aa"

[[package]]
name = "rand"
version = "0.8.5"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "bb"

[[package]]
name = "rand"
version = "0.9.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "cc"
"#;

    /// `name version` of each changed package when `from` becomes `to` in `LOCK`.
    fn relocked(from: &str, to: &str) -> Option<Vec<String>> {
        assert!(LOCK.contains(from), "{from}");
        Some(changed_packages(LOCK, &LOCK.replace(from, to))?.into_iter().map(|p| format!("{} {}", p.name, p.version)).collect())
    }

    #[test]
    fn a_lockfile_narrows_to_the_packages_that_are_new_or_different() {
        assert_eq!(changed_packages(LOCK, LOCK), Some(vec![]));
        let registry = Some("registry+https://github.com/rust-lang/crates.io-index".to_owned());
        let log = Locked { name: "log".into(), version: "0.4.2".into(), source: registry };
        assert_eq!(changed_packages(LOCK, &LOCK.replace("0.4.1", "0.4.2")), Some(vec![log]));
        // One version of two.
        assert_eq!(relocked("0.9.0", "0.9.1").unwrap(), ["rand 0.9.1"]);
        // The same package from elsewhere.
        assert_eq!(relocked("checksum = \"aa\"", "checksum = \"ab\"").unwrap(), ["log 0.4.1"]);
        // Only the edge changed: the user is the changed one, and has no source.
        assert_eq!(relocked("rand 0.8.5", "rand 0.9.0").unwrap(), ["app 0.0.0"]);

        let with_new = format!("{LOCK}\n[[package]]\nname = \"zed\"\nversion = \"1.0.0\"\n");
        let zed = Locked { name: "zed".into(), version: "1.0.0".into(), source: None };
        assert_eq!(changed_packages(LOCK, &with_new), Some(vec![zed]));
        assert_eq!(changed_packages(&with_new, LOCK), Some(vec![]), "what used it changed as well");
        assert_eq!(relocked("# This file is automatically @generated by Cargo.\n", "\n# x\n").unwrap().len(), 0);
    }

    #[test]
    fn a_lockfile_with_anything_else_in_it_does_not_narrow() {
        for (from, to) in [
            ("version = 4", "version = 3"),
            ("version = 4\n", "version = 4\nx = 1\n"),
            ("checksum = \"cc\"\n", "checksum = \"cc\"\n\n[[patch.unused]]\nname = \"x\"\nversion = \"1.0.0\"\n"),
            ("checksum = \"cc\"\n", "checksum = \"cc\"\n\n[metadata]\nx = \"y\"\n"),
            ("checksum = \"cc\"", "replace = \"cc\""),
            ("checksum = \"cc\"", "version = \"cc\""),
            ("checksum = \"cc\"", "<<<<<<< HEAD"),
            ("checksum = \"cc\"", "checksum = \"cc"),
            ("checksum = \"cc\"", "dependencies = [\n \"log\","),
            (" \"log\",\n", " log\n"),
            ("version = \"0.9.0\"\n", ""),
            // The same package twice.
            ("checksum = \"cc\"\n", &"\n[[package]]\nname = \"zed\"\nversion = \"1.0.0\"\n".repeat(2)),
            ("\n", "\r\n"),
        ] {
            assert_eq!(relocked(from, to), None, "{from:?} -> {to:?}");
        }
        // The same in both, but not a version these scanners know.
        for version in ["", "version = 5"] {
            let lock = LOCK.replace("version = 4", version);
            assert_eq!(changed_packages(&lock, &lock), None);
        }
        assert_eq!(changed_packages("", LOCK), None);
    }

    const MANIFEST: &str = r#"[workspace]
members = [
  "crates/*", # [workspace.dependencies]
  "apps/rb",
]
[workspace.package]
version = "0.1.0"

# Shared.
[workspace.dependencies]
log = "0.4"
serde = { version = "1", features = ["derive"] }
tokio = { version = "1", features = [
  "rt", # ] "
  "net",
] }
http.version = "1"
http.default-features = false
"quoted" = '1'

[workspace.dependencies.rand]
version = "0.8"
features = [
  "std",
]

[profile.dev]
debug = 1

[patch.crates-io]
log = { path = "log" }
"#;

    /// The changed keys when `from` becomes `to` in `MANIFEST`.
    fn edited(from: &str, to: &str) -> Option<Vec<String>> {
        assert!(MANIFEST.contains(from), "{from}");
        Some(changed_workspace_deps(MANIFEST, &MANIFEST.replacen(from, to, 1))?.into_iter().collect())
    }

    #[test]
    fn a_manifest_narrows_to_the_workspace_dependencies_that_differ() {
        assert_eq!(changed_workspace_deps(MANIFEST, MANIFEST), Some(BTreeSet::new()));
        for (from, to, keys) in [
            ("log = \"0.4\"", "log = \"0.5\"", &["log"][..]),
            ("log = \"0.4\"\n", "", &["log"]),
            ("log = \"0.4\"\n", "log = \"0.4\"\nnew = \"1\"\n", &["new"]),
            ("log = \"0.4\"", "logger = \"0.4\"", &["log", "logger"]),
            ("\"derive\"", "\"derive\", \"rc\"", &["serde"]),
            ("  \"net\",\n", "", &["tokio"]),
            ("  \"net\",\n", "  \"net\",\n  \"time\",\n", &["tokio"]),
            ("http.version = \"1\"", "http.version = \"2\"", &["http"]),
            ("http.default-features = false\n", "", &["http"]),
            ("'1'", "'2'", &["quoted"]),
            ("  \"std\",\n", "", &["rand"]),
            ("version = \"0.8\"", "version = \"0.9\"", &["rand"]),
            ("[workspace.dependencies.rand]", "[workspace.dependencies.'rand_core']", &["rand", "rand_core"]),
            ("# Shared.", "# Shared by all.\n", &[]),
            ("  \"std\",\n", "  # Needed.\n\n  \"std\",\n", &[]),
        ] {
            assert_eq!(
                edited(from, to).as_deref(),
                Some(&keys.iter().map(|&k| k.to_owned()).collect::<Vec<_>>()[..]),
                "{from:?} -> {to:?}"
            );
        }
    }

    #[test]
    fn a_manifest_that_differs_elsewhere_or_reads_oddly_does_not_narrow() {
        for (from, to) in [
            ("version = \"0.1.0\"", "version = \"0.2.0\""),
            ("debug = 1", "debug = 0"),
            ("  \"apps/rb\",\n", ""),
            ("{ path = \"log\" }", "{ path = \"log2\" }"),
            ("[profile.dev]\ndebug = 1\n", ""),
            ("[profile.dev]", "[profile.release]"),
            // Not the table, by a name these scanners don't take for it.
            ("[workspace.dependencies]\nlog", "[ workspace.dependencies ]\nlog"),
            ("[workspace.dependencies]\nlog", "[workspace.dependencies] # x\nlog"),
            ("[workspace.dependencies.rand]", "[workspace.dependencies.rand.x]"),
            ("[workspace.dependencies.rand]", "[workspace.dependencies.rand] # x"),
            ("[profile.dev]", "[workspace.dependencies.rand]\nx = 1\n[profile.dev]"),
            ("[profile.dev]", "[workspace.dependencies]\nx = 1\n[profile.dev]"),
            // No one key, or no end.
            ("log = \"0.4\"", "\"l.og\" = \"0.4\""),
            ("log = \"0.4\"", "log \"0.4\""),
            ("log = \"0.4\"", "log"),
            ("log = \"0.4\"", "log = \"0.4"),
            ("log = \"0.4\"", "log = [\"0.4\""),
            ("log = \"0.4\"", "log = \"0.4\"]"),
            ("log = \"0.4\"", "log = \"\"\"0.4\"\"\""),
            ("log = \"0.4\"", "log = '''0.4'''"),
            ("log = \"0.4\"\n", "log = \"0.4\"\r\n"),
        ] {
            assert_eq!(edited(from, to), None, "{from:?} -> {to:?}");
        }
    }

    #[test]
    fn a_list_is_the_same_only_if_all_of_its_table_is() {
        const LIST: &str = "[package]\nname = \"a\"\n[package.metadata.one-unit]\nreads = [\n \"../x\",\n]\n[lints]\nworkspace = true\n";
        for (from, to, same) in [
            ("\"a\"", "\"b\"", true),
            ("[lints]\n", "\n# x\n[features]\nx = []\n[lints]\n", true),
            (" \"../x\",\n", " \"../x\",\n \"../y\",\n", false),
            ("../x", "..", false),
            // Forms that aren't read here.
            ("[package.metadata.one-unit]\n", "[package.metadata]\none-unit.", false),
            ("\"a\"", "\"a\"\ndescription = '''a'''", false),
        ] {
            assert!(LIST.contains(from), "{from}");
            let other = LIST.replace(from, to);
            assert_eq!((same_lists(LIST, &other, "package"), same_lists(&other, LIST, "package")), (same, same), "{from:?} -> {to:?}");
        }
        assert!(!same_lists(LIST, LIST, "workspace"));
    }

    #[test]
    fn a_package_has_the_features_of_each_build_of_it() {
        let tree = "\
app v0.1.0 (/tmp/x/w/app)\t
├── mac v1.0.0 (proc-macro)\tdefault
│   └── serde v1.0.2\t
├── serde v1.0.2\tderive,std
│   └── log v0.4.1 (https://example.com/log#0123abcd)\tstd
[build-dependencies]
└── cc v1.0.0\t
    └── log v0.4.1 (https://example.com/log#0123abcd)\t
[dev-dependencies]
└── rand v0.9.0\t
    [build-dependencies]
    └── serde v1.0.2\t (*)

tool v0.2.0 (proc-macro) (/tmp/x/w/tool)\t
[dev-dependencies]
└── rand v0.9.0\tstd
";
        let all = features(tree, "/tmp/x");
        assert_eq!(
            all.iter().map(|(key, f)| (key.as_str(), f.as_str())).collect::<Vec<_>>(),
            [
                ("app (/w/app)", ""),
                ("cc v1.0.0 [host]", ""),
                ("log v0.4.1 (https://example.com/log#0123abcd)", "std"),
                ("log v0.4.1 (https://example.com/log#0123abcd) [host]", ""),
                ("mac v1.0.0 [host]", "default"),
                ("rand v0.9.0", ""),
                ("rand v0.9.0 [host]", "std"),
                ("serde v1.0.2", "derive,std"),
                ("serde v1.0.2 [host]", ""),
                ("tool (/w/tool) [host]", ""),
            ]
        );
    }

    #[test]
    fn a_key_is_the_package_of_its_name_and_version() {
        assert!(is_key("serde v1.0.2", "serde", "1.0.2", false));
        assert!(is_key("serde v1.0.2 [host]", "serde", "1.0.2", false));
        assert!(is_key("log v0.4.1 (https://example.com/log#0123abcd)", "log", "0.4.1", false));
        assert!(is_key("app (/w/app)", "app", "0.1.0", true));
        for (key, name, version, by_path) in [
            ("serde v1.0.21", "serde", "1.0.2", false),
            ("serde v1.0.2", "serde", "1.0.3", false),
            ("serde_json v1.0.2", "serde", "1.0.2", false),
            ("serde v1.0.2", "serde", "1.0.2", true),
            ("app (/w/app)", "app", "0.1.0", false),
        ] {
            assert!(!is_key(key, name, version, by_path), "{key}");
        }
    }
}
