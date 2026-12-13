//! What cargo says it compiled, and what rustc says it read for that. No I/O.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// What cargo made of one target of a package by path, now or in an earlier run.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Artifact {
    /// The package's id, and its features that were on.
    pub(crate) package: String,
    pub(crate) features: Vec<String>,
    pub(crate) files: Vec<PathBuf>,
    /// An example, bench or binary with no tests of its own. `cargo test` doesn't build it, or only names a copy with no
    /// dep-info.
    pub(crate) no_tests: bool,
}

/// Reads one of cargo's JSON messages. A package from a registry has no files of ours.
pub(crate) fn artifact(message: &Value) -> Option<Artifact> {
    let package = message["package_id"].as_str().filter(|id| message["reason"] == "compiler-artifact" && id.contains("path+file:"))?;
    let texts = |key: &str| Some(message[key].as_array()?.iter().filter_map(Value::as_str));
    Some(Artifact {
        package: package.to_owned(),
        features: texts("features")?.map(str::to_owned).collect(),
        files: texts("filenames")?.map(PathBuf::from).collect(),
        no_tests: message["target"]["test"] == false && ["example", "bench", "bin"].iter().any(|k| message["target"]["kind"][0] == *k),
    })
}

/// Where rustc may have written the dep-info for a file it made: `NAME.d` beside `libNAME.rmeta`, or a binary `NAME`.
/// Cargo before 1.100 names a copy of a build script, `build-script-build`, in `PACKAGE-HASH/`, where rustc wrote
/// `build_script_build-HASH.d`.
pub(crate) fn paths(file: &Path) -> Vec<PathBuf> {
    let text = |part: Option<&OsStr>| part.and_then(OsStr::to_str).unwrap_or_default().to_owned();
    let stem = text(file.file_stem());
    let name = if file.extension().is_some() { stem.strip_prefix("lib").unwrap_or(&stem) } else { &stem };
    let dir = text(file.parent().and_then(Path::file_name));
    let hash = dir.rsplit('-').next().unwrap_or_default();
    [format!("{name}.d"), format!("{}-{hash}.d", name.replace('-', "_"))].map(|d| file.with_file_name(d)).into()
}

/// Every file a dep-info file lists, each on a line `path:` with only its spaces escaped. `root` is the workspace's,
/// where cargo runs rustc for the packages in it; it gives the others absolute paths.
pub(crate) fn sources(text: &str, root: &Path) -> Vec<PathBuf> {
    let listed = text.lines().filter(|line| !line.starts_with('#')).filter_map(|line| line.strip_suffix(':'));
    listed.map(|path| root.join(path.replace("\\ ", " "))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dep_info_lists_one_file_a_line() {
        let text = "/t/a-1.d: src/lib.rs src/a\\ b.rs /out/gen.rs\n\n/t/liba-1.rmeta: src/lib.rs src/a\\ b.rs /out/gen.rs\n\n\
                    src/lib.rs:\nsrc/a\\ b.rs:\n/out/gen.rs:\nC:\\x\\y.rs:\n\n# env-dep:CLIPPY_CONF_DIR\n# env-dep:URL=src/no.rs:\n";
        let expected = ["/w/src/lib.rs", "/w/src/a b.rs", "/out/gen.rs", "/w/C:\\x\\y.rs"].map(PathBuf::from);
        assert_eq!(sources(text, Path::new("/w")), expected);
        assert_eq!(sources("", Path::new("/w")).len(), 0);
    }

    #[test]
    fn dep_info_is_named_after_the_crate() {
        for (file, dep_info) in [
            ("/t/deps/libapp-1f.rmeta", "/t/deps/app-1f.d"),
            ("/t/deps/libapp-1f.rlib", "/t/deps/app-1f.d"),
            ("/t/deps/liblibz-1f.rmeta", "/t/deps/libz-1f.d"),
            ("/t/deps/libz-1f", "/t/deps/libz-1f.d"),
            ("/t/out/build_script_build", "/t/out/build_script_build.d"),
        ] {
            assert_eq!(paths(Path::new(file))[0], Path::new(dep_info), "{file}");
        }
        let old = "/t/build/rb-web-a41f";
        assert_eq!(paths(&Path::new(old).join("build-script-build"))[1], Path::new(old).join("build_script_build-a41f.d"));
    }

    #[test]
    fn only_artifacts_of_packages_by_path_count() {
        let read_kind = |reason: &str, id: &str, kind: &str, test: bool| {
            let target = format!(r#""target":{{"kind":["{kind}"],"test":{test}}}"#);
            let rest = r#""features":["pg"],"filenames":["/t/libapp-1f.rmeta"]"#;
            artifact(&serde_json::from_str(&format!(r#"{{"reason":"{reason}","package_id":"{id}",{target},{rest}}}"#)).unwrap())
        };
        let read = |reason: &str, id: &str| read_kind(reason, id, "bench", false);
        // The second is as cargo wrote it before 1.77.
        for id in ["path+file:///w/app#0.0.0", "app 0.0.0 (path+file:///w/app)"] {
            let files = vec!["/t/libapp-1f.rmeta".into()];
            let expected = Artifact { package: id.into(), features: vec!["pg".into()], files, no_tests: true };
            assert_eq!(read("compiler-artifact", id), Some(expected));
        }
        for (kind, test, no_tests) in [("example", false, true), ("bin", false, true), ("bin", true, false), ("lib", false, false)] {
            let artifact = read_kind("compiler-artifact", "path+file:///w/app#0.0.0", kind, test).unwrap();
            assert_eq!(artifact.no_tests, no_tests, "{kind} {test}");
        }
        assert_eq!(read("compiler-artifact", "registry+https://example.com/index#app@0.0.0"), None);
        assert_eq!(read("build-script-executed", "path+file:///w/app#0.0.0"), None);
    }
}
