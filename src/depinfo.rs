//! What cargo says it compiled, and what rustc says it read for that. No I/O.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// What cargo made of one target of a package by path, now or in an earlier run.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Artifact {
    pub(crate) files: Vec<PathBuf>,
    pub(crate) build_script: bool,
}

/// Reads one of cargo's JSON messages. A package from a registry has no files of ours.
pub(crate) fn artifact(message: &Value) -> Option<Artifact> {
    let ours = message["reason"] == "compiler-artifact" && message["package_id"].as_str()?.contains("path+file:");
    let kinds = message["target"]["kind"].as_array()?;
    ours.then_some(Artifact {
        files: message["filenames"].as_array()?.iter().filter_map(Value::as_str).map(PathBuf::from).collect(),
        build_script: kinds.iter().any(|k| k == "custom-build"),
    })
}

/// The dep-info file rustc writes next to a file it makes: `NAME.d` for `libNAME.rmeta`, or for a binary `NAME`.
pub(crate) fn path(file: &Path) -> Option<PathBuf> {
    let stem = file.file_stem()?.to_str()?;
    let name = if file.extension().is_some() { stem.strip_prefix("lib").unwrap_or(stem) } else { stem };
    Some(file.with_file_name(format!("{name}.d")))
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
            assert_eq!(path(Path::new(file)), Some(dep_info.into()), "{file}");
        }
    }

    #[test]
    fn only_artifacts_of_packages_by_path_count() {
        let read = |reason: &str, id: &str, kind: &str| {
            let files = r#""filenames":["/t/libapp-1f.rmeta"]"#;
            let json = format!(r#"{{"reason":"{reason}","package_id":"{id}","target":{{"kind":["{kind}"]}},{files}}}"#);
            artifact(&serde_json::from_str(&json).unwrap())
        };
        let of = |build_script| Some(Artifact { files: vec!["/t/libapp-1f.rmeta".into()], build_script });
        assert_eq!(read("compiler-artifact", "path+file:///w/app#0.0.0", "lib"), of(false));
        assert_eq!(read("compiler-artifact", "path+file:///w/app#0.0.0", "custom-build"), of(true));
        // As cargo wrote it before 1.77.
        assert_eq!(read("compiler-artifact", "app 0.0.0 (path+file:///w/app)", "lib"), of(false));
        assert_eq!(read("compiler-artifact", "registry+https://example.com/index#app@0.0.0", "lib"), None);
        assert_eq!(read("build-script-executed", "path+file:///w/app#0.0.0", "lib"), None);
    }
}
