//! Which crates of a workspace can behave differently on one target than on another, and why. No I/O: the caller
//! hands over `Cargo.lock`, the crates' manifests, the repository's paths and a way to read a file ([`Source::read`],
//! whose answer depends on the file's text alone, so a caller may keep it by blob id and read only what changed).
//!
//! A crate is in when, on the target `on` compared with `against`:
//!
//! - a Rust file of its own that isn't surely left out on `on` has an item, a file or a module under a `cfg` that can
//!   hold on `on` and not on `against` (`#[cfg]`, `#![cfg]`), or a `cfg!` or a `cfg_attr` (other than one that only
//!   sets lint levels) whose predicate can differ between them;
//! - its `Cargo.toml` has a target section that can apply on `on` and not on `against`, or names a triple other than
//!   `against`'s;
//! - its build script reads the target (`CARGO_CFG_TARGET_*`, `TARGET`);
//! - it carries Objective-C or Swift, or C or C++ that tests a platform macro (`__APPLE__`, `__linux__`, `_WIN32`, ...);
//! - or it builds on `on` and uses a crate that is in, as `Cargo.lock` records it (normal, build and dev dependencies).
//!
//! It is a token scan, not a Rust parser, and answers wider, never narrower, than one that compiles:
//!
//! - A file is left out only when the module tree from the crate's roots (`src/lib.rs`, `src/main.rs`, `src/bin/`,
//!   `tests/`, `examples/`, `benches/`, `build.rs`) reaches it only through a `mod` or a `#![cfg]` that is surely off
//!   on `on`. A file no `mod` names, or one a macro declares, is scanned.
//! - A gated `use` or `extern crate` doesn't count by itself; every other gated item does.
//! - A cfg a build script sets is unknown: the same choice on both targets. The build script that sets it reads the
//!   target, which puts its crate in.
//! - A cfg it can't read, or a file it can't read, puts the crate in.

use std::collections::{BTreeMap, BTreeSet};

use crate::cfg::{self, Cfg, Target};
use crate::deps;

/// A workspace crate: its package name, its directory relative to the repository's root (as
/// [`crate::reach::Package::dir`]), and its `Cargo.toml`.
#[derive(Clone, Copy, Debug)]
pub struct Crate<'a> {
    pub name: &'a str,
    pub dir: &'a str,
    pub manifest: &'a str,
}

/// The answer.
#[derive(Debug, PartialEq, Eq)]
pub enum Platforms {
    /// The crates that can behave differently, by name, each with its reasons (at least one).
    Crates(BTreeMap<String, Vec<String>>),
    /// `Cargo.lock` can't be read, so what uses what is unknown: every crate.
    Everything(String),
}

/// The macros C and C++ test for a platform.
const PLATFORM_MACROS: [&str; 6] = ["__APPLE__", "__MACH__", "TARGET_OS_", "__linux__", "_WIN32", "__ANDROID__"];

/// Which of `crates` can behave differently on `on` than on `against`. `paths` is every file of the repository, with
/// `/` between the parts; `source` gives [`Source::read`] of a file, `None` when it can't be read. It is asked for the
/// crates' Rust, C and C++ files only.
pub fn platforms(
    lock: &str,
    crates: &[Crate<'_>],
    paths: &[&str],
    source: &mut dyn FnMut(&str) -> Option<Source>,
    on: &Target<'_>,
    against: &Target<'_>,
) -> Platforms {
    let Some(graph) = deps::graph(lock) else { return Platforms::Everything("Cargo.lock can't be read".to_owned()) };

    // Each path belongs to the crate whose directory is the deepest manifest directory that holds it.
    let manifest_dirs: BTreeSet<&str> =
        paths.iter().filter_map(|p| p.strip_suffix("Cargo.toml")).map(|d| d.trim_end_matches('/')).collect();
    let by_dir: BTreeMap<&str, usize> = crates.iter().enumerate().map(|(i, c)| (c.dir, i)).collect();
    let mut files: Vec<Vec<&str>> = vec![Vec::new(); crates.len()];
    for &path in paths {
        let mut dir = path;
        let owner = loop {
            dir = dir.rsplit_once('/').map_or("", |(d, _)| d);
            if manifest_dirs.contains(dir) || by_dir.contains_key(dir) {
                break by_dir.get(dir);
            }
            if dir.is_empty() {
                break None;
            }
        };
        if let Some(&i) = owner {
            files[i].push(path);
        }
    }

    let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut builds = vec![true; crates.len()];
    for (i, krate) in crates.iter().enumerate() {
        let (reasons, built) = own_reasons(krate, &files[i], source, on, against);
        builds[i] = built;
        if !reasons.is_empty() {
            found.insert(krate.name.to_owned(), reasons);
        }
    }

    // What uses what, among the crates, from the lockfile.
    let index: BTreeMap<&str, usize> = crates.iter().enumerate().map(|(i, c)| (c.name, i)).collect();
    let mut uses: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); crates.len()];
    for user in graph.iter().filter(|u| u.package.source.is_none()) {
        let Some(&from) = index.get(user.package.name.as_str()) else { continue };
        for dependency in &user.dependencies {
            for to in crate::reach::resolve(&graph, dependency) {
                if graph[to].package.source.is_none()
                    && let Some(&to) = index.get(graph[to].package.name.as_str())
                    && to != from
                {
                    uses[from].insert(to);
                }
            }
        }
    }
    loop {
        let mut grew = false;
        for (i, krate) in crates.iter().enumerate() {
            if !builds[i] || found.contains_key(krate.name) {
                continue;
            }
            let via: Vec<&str> = uses[i].iter().map(|&d| crates[d].name).filter(|name| found.contains_key(*name)).collect();
            if !via.is_empty() {
                found.insert(krate.name.to_owned(), vec![format!("uses {}", via.join(", "))]);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    Platforms::Crates(found)
}

/// The reasons of a crate's own, and whether it builds on `on` at all.
fn own_reasons(
    krate: &Crate<'_>,
    files: &[&str],
    source: &mut dyn FnMut(&str) -> Option<Source>,
    on: &Target<'_>,
    against: &Target<'_>,
) -> (Vec<String>, bool) {
    let mut reasons = manifest_reasons(krate, on, against);
    let rel = |path: &str| -> String { if krate.dir.is_empty() { path.to_owned() } else { path[krate.dir.len() + 1..].to_owned() } };

    let mut scans: BTreeMap<String, (String, Source)> = BTreeMap::new();
    for &path in files {
        let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
        match ext {
            "rs" | "c" | "h" | "cc" | "cpp" | "hpp" => match source(path) {
                Some(found) if ext != "rs" => {
                    if found.platform_macro {
                        reasons.push(format!("{path} tests a platform macro"));
                    }
                }
                Some(found) => {
                    scans.insert(rel(path), (path.to_owned(), found));
                }
                None => reasons.push(format!("{path} can't be read")),
            },
            "m" | "mm" | "swift" => reasons.push(format!("{path} is Objective-C or Swift")),
            _ => {}
        }
    }

    let roots = roots(krate, &scans);
    let mut seen: BTreeMap<String, bool> = BTreeMap::new();
    let mut builds = roots.iter().all(|(_, kind)| *kind == Kind::Build);
    for (root, kind) in &roots {
        let root_on = visit(&scans, root, true, true, on, &mut seen);
        if *kind != Kind::Build && root_on {
            builds = true;
        }
    }
    for (relative, (path, scan)) in &scans {
        if seen.get(relative) == Some(&false) {
            continue;
        }
        if let Some(reason) = scan.reason(on, against) {
            reasons.push(format!("{path}{reason}"));
        }
        if roots.iter().any(|(root, kind)| root == relative && *kind == Kind::Build) && scan.reads_target {
            reasons.push(format!("{path} is a build script that reads the target"));
        }
    }
    if !builds {
        reasons.clear();
    }
    (reasons, builds)
}

/// The target sections of a manifest that can apply on `on` and not on `against`.
fn manifest_reasons(krate: &Crate<'_>, on: &Target<'_>, against: &Target<'_>) -> Vec<String> {
    let mut reasons = Vec::new();
    let manifest = if krate.dir.is_empty() { "Cargo.toml".to_owned() } else { format!("{}/Cargo.toml", krate.dir) };
    for line in krate.manifest.lines() {
        let Some(rest) = line.trim().strip_prefix("[target.") else { continue };
        let key = match rest.as_bytes().first() {
            Some(&quote @ (b'\'' | b'"')) => rest[1..].split(char::from(quote)).next(),
            _ => rest.split(['.', ']']).next(),
        };
        let counts = match key {
            Some(key) => match key.trim().strip_prefix("cfg(").and_then(|k| k.strip_suffix(')')) {
                Some(predicate) => cfg::parse(predicate).is_none_or(|c| c.only_on(on, against)),
                None => key.trim() != against.triple,
            },
            None => true,
        };
        if counts {
            reasons.push(format!("{manifest} [target.{}", rest.trim_end()));
        }
    }
    reasons
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Code,
    Build,
}

/// The crate's roots, relative to its directory: the ones cargo finds by convention and the `path`s its manifest names.
fn roots(krate: &Crate<'_>, scans: &BTreeMap<String, (String, Source)>) -> Vec<(String, Kind)> {
    let mut out = Vec::new();
    for path in scans.keys() {
        let kind = match path.split('/').collect::<Vec<_>>().as_slice() {
            ["build.rs"] => Kind::Build,
            ["src", "lib.rs" | "main.rs"] | ["src", "bin", _, "main.rs"] | ["tests" | "examples" | "benches", _, "main.rs"] => Kind::Code,
            ["src", "bin", file] | ["tests" | "examples" | "benches", file] if file.rsplit_once('.').is_some_and(|(_, e)| e == "rs") => {
                Kind::Code
            }
            _ => continue,
        };
        out.push((path.clone(), kind));
    }
    let mut section = "";
    for line in krate.manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            section = line;
            continue;
        }
        let named = |key: &str| line.strip_prefix(key).map(str::trim_start).and_then(|r| r.strip_prefix('=')).map(str::trim);
        let value = if section == "[package]" { named("build").map(|v| (v, Kind::Build)) } else { named("path").map(|v| (v, Kind::Code)) };
        if let Some((value, kind)) = value
            && let Some(path) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"'))
        {
            let path = path.trim_start_matches("./").to_owned();
            if scans.contains_key(&path) && !out.iter().any(|(p, _)| *p == path) {
                out.push((path, kind));
            }
        }
    }
    out
}

/// Walks the module tree from `path`, recording in `seen` whether each file is compiled on `target` (once compiled
/// through any way to it, it stays compiled). Returns whether `path` itself is.
fn visit(
    scans: &BTreeMap<String, (String, Source)>,
    path: &str,
    mut on: bool,
    owns_dir: bool,
    target: &Target<'_>,
    seen: &mut BTreeMap<String, bool>,
) -> bool {
    let Some((_, scan)) = scans.get(path) else { return on };
    if on && scan.file_cfgs.iter().any(|c| c.as_ref().is_some_and(|c| c.off(target))) {
        on = false;
    }
    match seen.get(path) {
        Some(true) => return true,
        Some(false) if !on => return false,
        _ => {}
    }
    seen.insert(path.to_owned(), on);
    let here = path.rsplit_once('/').map_or("", |(d, _)| d);
    let join = |dir: &str, rest: &str| if dir.is_empty() { rest.to_owned() } else { format!("{dir}/{rest}") };
    let own = if owns_dir { here.to_owned() } else { join(here, path.rsplit_once('/').map_or(path, |(_, f)| f).trim_end_matches(".rs")) };
    for module in &scan.mods {
        let child_on = on && !module.cfgs.iter().any(|c| c.as_ref().is_some_and(|c| c.off(target)));
        let candidates = match &module.path {
            Some(p) => vec![normalize(&join(here, p))],
            None => vec![join(&own, &format!("{}.rs", module.name)), join(&own, &format!("{}/mod.rs", module.name))],
        };
        if let Some(child) = candidates.into_iter().find(|c| scans.contains_key(c)) {
            let owns = child.ends_with("/mod.rs") || child == "mod.rs";
            visit(scans, &child, child_on, owns, target, seen);
        }
    }
    on
}

/// `a/./b/../c` as `a/c`.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

/// A `mod name;` declaration, with its cfgs (`None`: one that can't be read) and its `#[path]`.
#[derive(Clone, Debug, Default)]
struct Mod {
    name: String,
    cfgs: Vec<Option<Cfg>>,
    path: Option<String>,
}

/// A cfg in a file: where, how it gates, and the predicate (`None`: one that can't be read).
#[derive(Clone, Debug)]
struct Use {
    line: usize,
    /// An item, a module or the file is left out where it doesn't hold (`#[cfg]`, `#![cfg]`); otherwise it picks a
    /// value (`cfg!`, `cfg_attr`).
    gates: bool,
    cfg: Option<Cfg>,
    text: String,
}

/// What one file says that matters here ([`Source::read`]).
#[derive(Clone, Debug, Default)]
pub struct Source {
    /// The file's own `#![cfg]`s.
    file_cfgs: Vec<Option<Cfg>>,
    mods: Vec<Mod>,
    uses: Vec<Use>,
    /// Whether it names `CARGO_CFG_TARGET_*` or `TARGET`, as a build script reads the target.
    reads_target: bool,
    /// C or C++ that tests one of [`PLATFORM_MACROS`].
    platform_macro: bool,
}

impl Source {
    /// Why the file can behave differently on `on`, as `:<line> ...`, or `None`.
    fn reason(&self, on: &Target<'_>, against: &Target<'_>) -> Option<String> {
        for u in &self.uses {
            let counts = match &u.cfg {
                None => return Some(format!(":{} has a cfg it can't read: {}", u.line, u.text)),
                Some(c) if u.gates => c.only_on(on, against),
                Some(c) => c.differs(on, against),
            };
            if counts {
                return Some(format!(":{} {}", u.line, u.text));
            }
        }
        for module in &self.mods {
            if module.cfgs.iter().any(|c| c.as_ref().is_none_or(|c| c.only_on(on, against))) {
                return Some(format!(": mod {} is only on {}", module.name, on.triple));
            }
        }
        None
    }
}

/// What a cfg must name for a target to fix it: [`Target`] fixes only these keys and names.
const FIXED: [&str; 3] = ["target_", "unix", "windows"];

impl Source {
    /// What the file at `path` says: a Rust file's cfgs and modules, whether C or C++ tests a platform macro. Its
    /// answer depends on the text alone, so a caller may keep it by the file's blob id.
    pub fn read(path: &str, text: &str) -> Source {
        if path.rsplit_once('.').is_some_and(|(_, e)| e == "rs") {
            let mut found = scan(text);
            found.reads_target = text.contains("TARGET") && (text.contains("CARGO_CFG_TARGET_") || text.contains("\"TARGET\""));
            found
        } else {
            Source { platform_macro: PLATFORM_MACROS.iter().any(|m| text.contains(m)), ..Source::default() }
        }
    }
}

/// Reads one Rust file: its comments blanked, strings kept, and its attributes, `cfg!`s and `mod` declarations found
/// outside strings. A file with no `cfg` that names one of [`FIXED`] has no cfg a target fixes, so only its `mod`
/// declarations matter: they are read line by line.
fn scan(text: &str) -> Source {
    if !fixed_cfgs(text) {
        return Source { mods: mod_lines(text), ..Source::default() };
    }
    let (clean, code) = lex(text.as_bytes());
    let mut scan = Source::default();
    // Each search below finds its offsets in order, so the line count moves forward from the last one.
    let mut counted = (0, 1);
    let mut line = |at: usize| {
        if at < counted.0 {
            counted = (0, 1);
        }
        counted = (at, clean[counted.0..at].iter().fold(counted.1, |n, &b| n + usize::from(b == b'\n')));
        counted.1
    };
    let slice = |from: usize, to: usize| String::from_utf8_lossy(&clean[from..to]);

    // The file's own inner attributes: those before its first item.
    let mut file_attrs = BTreeSet::new();
    let mut at = skip_space(&code, 0);
    while code[at..].starts_with(b"#![") {
        file_attrs.insert(at);
        at = skip_space(&code, close(&code, at + 2, b'[', b']'));
    }

    // Attributes: on what (a `mod`, an import, anything else) and which cfg.
    let mut mod_attrs: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut i = 0;
    while let Some(found) = find(&code, i, b"#") {
        i = found + 1;
        let inner = code.get(found + 1) == Some(&b'!');
        let open = found + 1 + usize::from(inner);
        if code.get(open) != Some(&b'[') {
            continue;
        }
        let end = close(&code, open, b'[', b']');
        let content = slice(open + 1, end.saturating_sub(1));
        let content = content.trim();
        let head = ident(content.as_bytes(), 0);
        let args = content[head.len()..].trim_start();
        let (is_cfg, is_cfg_attr) = (head == "cfg" && args.starts_with('('), head == "cfg_attr" && args.starts_with('('));
        let predicate = || args.strip_prefix('(').and_then(|a| a.strip_suffix(')')).unwrap_or("");
        if !inner {
            // The item the attribute run applies to.
            let mut item = skip_space(&code, end);
            while code[item..].starts_with(b"#[") {
                item = skip_space(&code, close(&code, item + 1, b'[', b']'));
            }
            let after_vis = skip_visibility(&code, item);
            if ident(&code, after_vis) == "mod" {
                mod_attrs.entry(after_vis).or_default().push(content.to_owned());
                if is_cfg {
                    continue;
                }
            }
            if is_cfg && (ident(&code, after_vis) == "use" || ident(&code, after_vis) == "extern") {
                continue;
            }
        }
        if is_cfg {
            let parsed = cfg::parse(predicate());
            if inner && file_attrs.contains(&found) {
                scan.file_cfgs.push(parsed.clone());
            }
            scan.uses.push(Use { line: line(found), gates: true, cfg: parsed, text: content.to_owned() });
        } else if is_cfg_attr {
            let parts = split_top(predicate());
            let lints =
                parts.iter().skip(1).all(|p| ["allow", "expect", "warn", "deny", "forbid"].contains(&ident(p.trim().as_bytes(), 0)));
            if !lints {
                let parsed = parts.first().and_then(|p| cfg::parse(p));
                scan.uses.push(Use { line: line(found), gates: false, cfg: parsed, text: content.to_owned() });
            }
        }
        i = end;
    }

    // `cfg!(...)`.
    let mut i = 0;
    while let Some(found) = find(&code, i, b"cfg!") {
        i = found + 4;
        if found > 0 && is_ident(code[found - 1]) {
            continue;
        }
        let open = skip_space(&code, found + 4);
        if code.get(open) != Some(&b'(') {
            continue;
        }
        let end = close(&code, open, b'(', b')');
        let predicate = slice(open + 1, end.saturating_sub(1));
        scan.uses.push(Use { line: line(found), gates: false, cfg: cfg::parse(&predicate), text: format!("cfg!({})", predicate.trim()) });
    }
    scan.uses.sort_by_key(|u| u.line);

    scan.mods = mod_decls(&code, &mod_attrs);
    scan
}

/// The `mod name;` declarations in code whose comments and strings are blank, with the attributes `attrs` has for
/// each by the offset of its `mod`.
fn mod_decls(code: &[u8], attrs: &BTreeMap<usize, Vec<String>>) -> Vec<Mod> {
    let mut mods = Vec::new();
    let mut i = 0;
    while let Some(found) = find(code, i, b"mod") {
        i = found + 3;
        if (found > 0 && is_ident(code[found - 1])) || code.get(found + 3).is_none_or(|&b| !b.is_ascii_whitespace()) {
            continue;
        }
        let name_at = skip_space(code, found + 3);
        let name = ident(code, name_at);
        if name.is_empty() || code.get(skip_space(code, name_at + name.len())) != Some(&b';') {
            continue;
        }
        let mut module = Mod { name: name.to_owned(), ..Mod::default() };
        for attr in attrs.get(&found).into_iter().flatten() {
            let head = ident(attr.as_bytes(), 0);
            let rest = attr[head.len()..].trim_start();
            if head == "cfg" && rest.starts_with('(') {
                module.cfgs.push(cfg::parse(rest.strip_prefix('(').and_then(|a| a.strip_suffix(')')).unwrap_or("")));
            } else if head == "path"
                && let Some(value) = rest.strip_prefix('=').map(str::trim)
            {
                module.path = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).map(str::to_owned);
            }
        }
        mods.push(module);
    }
    mods
}

/// Whether some `cfg(...)`, `cfg!(...)` or `cfg_attr(...)` in `text` names one of [`FIXED`], comments and strings
/// included. Searching each word through the whole file took most of the time on a large workspace; a cfg's arguments
/// are short.
fn fixed_cfgs(text: &str) -> bool {
    for (at, _) in text.match_indices("cfg") {
        let rest = text[at + 3..].trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '!' || c.is_whitespace());
        if !rest.starts_with('(') {
            continue;
        }
        let mut depth = 0usize;
        let end = rest.bytes().take(4096).position(|b| {
            match b {
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
            depth == 0
        });
        let Some(end) = end else { return true };
        if FIXED.iter().any(|w| rest[..end].contains(w)) {
            return true;
        }
    }
    false
}

/// The `mod name;` declarations of a file that starts a line, each with a `#[path]` on the lines just before it.
fn mod_lines(text: &str) -> Vec<Mod> {
    let mut mods = Vec::new();
    for (at, _) in text.match_indices("mod ") {
        let start = text[..at].rfind('\n').map_or(0, |n| n + 1);
        let before = text[start..at].trim();
        if !(before.is_empty() || before == "pub" || (before.starts_with("pub(") && before.ends_with(')'))) {
            continue;
        }
        let rest = text[at + 4..].trim_start();
        let name = ident(rest.as_bytes(), 0);
        if name.is_empty() || !rest[name.len()..].trim_start().starts_with(';') {
            continue;
        }
        let mut path = None;
        for above in text[..start].lines().rev().map(str::trim) {
            if !above.starts_with("#[") {
                break;
            }
            if let Some(rest) = above.strip_prefix("#[path") {
                path = rest.split('"').nth(1).map(str::to_owned);
            }
        }
        mods.push(Mod { name: name.to_owned(), cfgs: Vec::new(), path });
    }
    mods
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The identifier at `at`, or `""`.
fn ident(bytes: &[u8], at: usize) -> &str {
    let end = bytes[at.min(bytes.len())..].iter().position(|&b| !is_ident(b)).map_or(bytes.len(), |n| at + n);
    std::str::from_utf8(&bytes[at.min(end)..end]).unwrap_or("")
}

fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    at
}

/// Past `pub`, `pub(crate)` and the like.
fn skip_visibility(bytes: &[u8], at: usize) -> usize {
    if ident(bytes, at) != "pub" {
        return at;
    }
    let after = skip_space(bytes, at + 3);
    if bytes.get(after) == Some(&b'(') { skip_space(bytes, close(bytes, after, b'(', b')')) } else { after }
}

fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    let first = needle[0];
    let mut at = from;
    while let Some(n) = bytes.get(at..)?.iter().position(|&b| b == first) {
        at += n;
        if bytes[at..].starts_with(needle) {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// Just past the bracket that closes the one at `at`, in code whose strings are blank.
fn close(bytes: &[u8], at: usize, open: u8, shut: u8) -> usize {
    let mut depth = 0usize;
    for (i, &b) in bytes.iter().enumerate().skip(at) {
        if b == open {
            depth += 1;
        } else if b == shut {
            depth -= 1;
            if depth == 0 {
                return i + 1;
            }
        }
    }
    bytes.len()
}

/// `a, b(c, d), e` as its top-level parts.
fn split_top(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start, mut in_string) = (0i32, 0, false);
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if in_string => i += 1,
            b'"' => in_string = !in_string,
            b'(' if !in_string => depth += 1,
            b')' if !in_string => depth -= 1,
            b',' if !in_string && depth == 0 => {
                parts.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&text[start..]);
    parts.into_iter().filter(|p| !p.trim().is_empty()).collect()
}

/// The file twice, each the same length with newlines kept: comments blank in both, and in the second the insides of
/// strings and character literals blank too, so a search of it finds only code.
fn lex(src: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let n = src.len();
    let mut clean = src.to_vec();
    let mut code = src.to_vec();
    let blank = |buf: &mut Vec<u8>, from: usize, to: usize| {
        for b in &mut buf[from..to] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    };
    let mut i = 0;
    while i < n {
        match src[i] {
            b'/' if src.get(i + 1) == Some(&b'/') => {
                let end = src[i..].iter().position(|&b| b == b'\n').map_or(n, |p| i + p);
                blank(&mut clean, i, end);
                blank(&mut code, i, end);
                i = end;
            }
            b'/' if src.get(i + 1) == Some(&b'*') => {
                let (mut depth, mut j) = (1, i + 2);
                while j < n && depth > 0 {
                    if src[j..].starts_with(b"/*") {
                        depth += 1;
                        j += 2;
                    } else if src[j..].starts_with(b"*/") {
                        depth -= 1;
                        j += 2;
                    } else {
                        j += 1;
                    }
                }
                blank(&mut clean, i, j);
                blank(&mut code, i, j);
                i = j;
            }
            b'"' => {
                // A raw string's `r#"` is seen at its quote, past the `r` and the hashes.
                let hashes = src[..i].iter().rev().take_while(|&&b| b == b'#').count();
                let r = i.checked_sub(hashes + 1).filter(|&r| src[r] == b'r' && raw_start(src, r));
                let end = if r.is_some() {
                    let mut end = n;
                    let mut j = i + 1;
                    while let Some(p) = src.get(j..).and_then(|s| s.iter().position(|&b| b == b'"')) {
                        j += p;
                        if src[j + 1..].iter().take(hashes).filter(|&&b| b == b'#').count() == hashes {
                            end = j;
                            break;
                        }
                        j += 1;
                    }
                    end
                } else {
                    let mut j = i + 1;
                    while j < n && src[j] != b'"' {
                        j += if src[j] == b'\\' { 2 } else { 1 };
                    }
                    j.min(n)
                };
                blank(&mut code, i + 1, end);
                i = (end + 1 + if r.is_some() { hashes } else { 0 }).min(n);
            }
            b'\'' => {
                // A character literal, or a lifetime or label, which is plain code.
                let len = if src.get(i + 1) == Some(&b'\\') {
                    src[i + 2..].iter().take(10).position(|&b| b == b'\'').map(|p| p + 3)
                } else {
                    let width = src.get(i + 1).map_or(1, |&b| match b {
                        0xF0.. => 4,
                        0xE0.. => 3,
                        0xC0.. => 2,
                        _ => 1,
                    });
                    (src.get(i + 1) != Some(&b'\'') && src.get(i + 1 + width) == Some(&b'\'')).then_some(width + 2)
                };
                match len {
                    Some(len) => {
                        blank(&mut code, i + 1, i + len - 1);
                        i += len;
                    }
                    None => i += 1,
                }
            }
            // Up to the next byte that can start a comment, a string or a character literal.
            _ => i += 1 + src[i + 1..].iter().position(|b| matches!(b, b'/' | b'"' | b'\'')).unwrap_or(n - i - 1),
        }
    }
    (clean, code)
}

/// Whether the `r` at `at` starts a raw string: `r"`, `r#"`, `br"`, `cr"`, not the end of a name.
fn raw_start(src: &[u8], at: usize) -> bool {
    let hashes = src[at + 1..].iter().take_while(|&&b| b == b'#').count();
    if src.get(at + 1 + hashes) != Some(&b'"') {
        return false;
    }
    match at.checked_sub(1).map(|p| src[p]) {
        None => true,
        Some(b'b' | b'c') => at.checked_sub(2).is_none_or(|p| !is_ident(src[p])),
        Some(b) => !is_ident(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfg::{AARCH64_MACOS as MAC, X86_64_LINUX as LINUX};

    /// `core` used by `api`, `api` by `cli`; `kvm` and `plain` used by no one; `tests` uses `core` as a dev dependency.
    const LOCK: &str = r#"version = 4

[[package]]
name = "api"
version = "0.1.0"
dependencies = [
 "core",
]

[[package]]
name = "cli"
version = "0.1.0"
dependencies = [
 "api",
]

[[package]]
name = "core"
version = "0.1.0"

[[package]]
name = "kvm"
version = "0.1.0"
dependencies = [
 "core",
]

[[package]]
name = "plain"
version = "0.1.0"
"#;

    const PLAIN: &str = "[package]\nname = \"x\"\n";

    fn answer(crates: &[Crate<'_>], files: &[(&str, &str)]) -> BTreeMap<String, Vec<String>> {
        let mut paths: Vec<&str> = files.iter().map(|(p, _)| *p).collect();
        paths.extend(crates.iter().map(|c| -> &str { c.manifest_path() }));
        let mut read = |path: &str| files.iter().find(|(p, _)| *p == path).map(|(p, t)| Source::read(p, t));
        match platforms(LOCK, crates, &paths, &mut read, &MAC, &LINUX) {
            Platforms::Crates(found) => found,
            Platforms::Everything(why) => panic!("everything: {why}"),
        }
    }

    impl Crate<'_> {
        fn manifest_path(&self) -> &'static str {
            match self.name {
                "api" => "crates/api/Cargo.toml",
                "cli" => "apps/cli/Cargo.toml",
                "core" => "crates/core/Cargo.toml",
                "kvm" => "crates/kvm/Cargo.toml",
                _ => "crates/plain/Cargo.toml",
            }
        }
    }

    fn crates(core_manifest: &'static str) -> Vec<Crate<'static>> {
        vec![
            Crate { name: "api", dir: "crates/api", manifest: PLAIN },
            Crate { name: "cli", dir: "apps/cli", manifest: PLAIN },
            Crate { name: "core", dir: "crates/core", manifest: core_manifest },
            Crate { name: "kvm", dir: "crates/kvm", manifest: PLAIN },
            Crate { name: "plain", dir: "crates/plain", manifest: PLAIN },
        ]
    }

    fn names(found: &BTreeMap<String, Vec<String>>) -> Vec<&str> {
        found.keys().map(String::as_str).collect()
    }

    #[test]
    fn a_macos_cfg_puts_the_crate_and_its_users_in() {
        let files = [
            ("crates/core/src/lib.rs", "mod sys;\npub fn f() {}\n"),
            ("crates/core/src/sys.rs", "\n#[cfg(target_os = \"macos\")]\nfn mac() {}\n"),
            ("crates/plain/src/lib.rs", "#[cfg(unix)]\nfn f() {}\n#[cfg(feature = \"x\")]\nfn g() {}\n"),
        ];
        let found = answer(&crates(PLAIN), &files);
        assert_eq!(names(&found), ["api", "cli", "core", "kvm"]);
        assert_eq!(found["core"], ["crates/core/src/sys.rs:2 cfg(target_os = \"macos\")"]);
        assert_eq!(found["api"], ["uses core"]);
        assert_eq!(found["cli"], ["uses api"]);
    }

    #[test]
    fn code_left_out_on_the_target_doesnt_count() {
        let files = [
            // A crate that doesn't build on macOS: its aarch64 code is Linux's, and it doesn't take `core`'s in.
            ("crates/kvm/src/lib.rs", "#![cfg(target_os = \"linux\")]\n#[cfg(target_arch = \"aarch64\")]\nmod arm;\n"),
            ("crates/kvm/src/arm.rs", "#[cfg(target_arch = \"aarch64\")]\nfn f() {}\n"),
            ("crates/core/src/lib.rs", "#[cfg(target_os = \"macos\")]\nfn f() {}\n"),
            // A module only Linux compiles, with its own macOS-looking cfg, and Linux-only code.
            (
                "crates/plain/src/lib.rs",
                "#[cfg(target_os = \"linux\")]\nmod soft;\n#[cfg(target_os = \"linux\")]\nfn only_linux() {}\n#[cfg(target_os = \"macos\")]\nuse std::fs;\n",
            ),
            ("crates/plain/src/soft/mod.rs", "mod deep;\n"),
            ("crates/plain/src/soft/deep.rs", "#[cfg(target_arch = \"aarch64\")]\nfn f() {}\n"),
        ];
        let found = answer(&crates(PLAIN), &files);
        assert_eq!(names(&found), ["api", "cli", "core"], "{found:?}");
    }

    #[test]
    fn a_file_no_module_names_is_scanned() {
        let files =
            [("crates/plain/src/lib.rs", "fn f() {}\n"), ("crates/plain/src/stray.rs", "#[cfg(target_os = \"macos\")]\nfn f() {}\n")];
        assert_eq!(names(&answer(&crates(PLAIN), &files)), ["plain"]);
    }

    #[test]
    fn expressions_and_cfg_attr_count_when_they_differ() {
        let check = |text: &str| names(&answer(&crates(PLAIN), &[("crates/plain/src/lib.rs", text)])).contains(&"plain");
        assert!(check("fn f() -> bool { cfg!(target_os = \"linux\") }"));
        assert!(!check("fn f() -> bool { cfg!(unix) }"));
        assert!(!check("fn f() -> bool { my_cfg!(target_os = \"linux\") }"));
        assert!(check("#[cfg_attr(target_os = \"linux\", path = \"l.rs\")]\nmod m;"));
        assert!(!check("#[cfg_attr(target_os = \"linux\", allow(dead_code), expect(unused))]\nfn f() {}"));
        assert!(!check("// #[cfg(target_os = \"macos\")]\n/* cfg!(target_os = \"linux\") */ fn f() {}"));
        assert!(!check("const S: &str = \"#[cfg(target_os = \\\"macos\\\")]\";\nconst R: &str = r#\"cfg!(target_os = \"linux\")\"#;"));
        assert!(check("#[cfg(any(target_os = \"macos\", // a comment\n  target_os = \"ios\"))]\nfn f() {}"));
        assert!(check("#[cfg(target_os what)]\nfn f() {}"), "a cfg it can't read counts");
        assert!(!check("#[cfg(what is this)]\nfn f() {}"), "but not one no target fixes");
        assert!(check("fn f<'a>(x: &'a str) -> char { let c = '\"'; if cfg!(target_os = \"linux\") { 'x' } else { c } }"));
    }

    #[test]
    fn manifests_build_scripts_and_native_code_count() {
        let mac_dep = "[package]\nname = \"core\"\n\n[target.'cfg(target_os = \"macos\")'.dependencies]\nlibc = \"1\"\n";
        assert_eq!(answer(&crates(mac_dep), &[])["core"], ["crates/core/Cargo.toml [target.'cfg(target_os = \"macos\")'.dependencies]"]);
        for no in [
            "[target.'cfg(unix)'.dependencies]",
            "[target.'cfg(target_os = \"linux\")'.dependencies]",
            "[target.x86_64-unknown-linux-gnu.dependencies]",
        ] {
            assert!(answer(&crates(Box::leak(format!("{no}\nx = \"1\"\n").into_boxed_str())), &[]).is_empty(), "{no}");
        }
        assert!(!answer(&crates("[target.aarch64-apple-darwin.dependencies]\n"), &[]).is_empty());

        let build = [("crates/plain/build.rs", "fn main() { let os = std::env::var(\"CARGO_CFG_TARGET_OS\"); }")];
        assert_eq!(answer(&crates(PLAIN), &build)["plain"], ["crates/plain/build.rs is a build script that reads the target"]);
        let native = [("crates/plain/native/a.c", "#ifdef __APPLE__\n#endif\n"), ("crates/plain/native/b.c", "int x;\n")];
        assert_eq!(answer(&crates(PLAIN), &native)["plain"], ["crates/plain/native/a.c tests a platform macro"]);
        assert_eq!(names(&answer(&crates(PLAIN), &[("crates/plain/x/tool.swift", "")])), ["plain"]);
    }

    #[test]
    fn a_nested_package_and_an_unreadable_file() {
        let crates = crates(PLAIN);
        let files = [("crates/plain/fixture/src/lib.rs", "#[cfg(target_os = \"macos\")]\nfn f() {}\n")];
        let mut paths = vec!["crates/plain/fixture/Cargo.toml", "crates/plain/src/gone.rs"];
        paths.extend(files.iter().map(|(p, _)| *p));
        let mut read = |path: &str| files.iter().find(|(p, _)| *p == path).map(|(p, t)| Source::read(p, t));
        let Platforms::Crates(found) = platforms(LOCK, &crates, &paths, &mut read, &MAC, &LINUX) else { panic!("crates") };
        assert_eq!(found["plain"], ["crates/plain/src/gone.rs can't be read"], "the fixture is another package's");
        let mut none = |_: &str| None;
        assert!(matches!(platforms("nope", &crates, &[], &mut none, &MAC, &LINUX), Platforms::Everything(_)));
    }

    #[test]
    fn path_attributes_and_dev_dependencies() {
        let files = [
            ("crates/plain/src/lib.rs", "#[cfg(windows)]\n#[path = \"win/x.rs\"]\nmod x;\n"),
            ("crates/plain/src/win/x.rs", "#[cfg(target_arch = \"aarch64\")]\nfn f() {}\n"),
            ("crates/plain/tests/t.rs", "mod util;\n"),
            ("crates/plain/tests/util.rs", "fn f() {}\n"),
        ];
        assert!(answer(&crates(PLAIN), &files).is_empty(), "win/x.rs is Windows' only");
    }
}
