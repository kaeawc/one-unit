# Releasing

Merging a pull request that raises `version` in `Cargo.toml` releases that version: binaries on GitHub, then
the crate on crates.io. Nobody runs `cargo publish`, and no token is stored anywhere.

This file and `.github/workflows/release.yml` are the same in every tool made from kaeawc/rust-build. Change them
there (`.claude/skills/new-tool/release/`) and copy them to all the tools, never in one tool alone.

## Who decides

- **A version that is only faster** may be released without asking. Commands, flags, output, exit codes and what is
  checked must be the same, and measurements must show the gain.
- **Every other version** waits for the owner's yes. Leave its pull request open until then.

## Release a version

1. Branch `release-X.Y.Z` from `main`. Change only the version: in `Cargo.toml`, in `Cargo.lock`, and where the
   README pins it. Raise the last number, or the middle one when something a caller relies on breaks.
2. Open a pull request called `Release X.Y.Z`. Say what someone using the tool will notice since the last
   release, and first of all any answer, flag or exit code that changed.
3. Merge it once `ci` is green. That is the release.
4. Check that it arrived: the `Release` run is green, the GitHub release has three archives with a checksum
   each, and crates.io shows the version.

Before anything is published, the run repeats CI at the merged commit and builds the crate from its package.

## When a release fails

- **No tag yet:** nothing is out. Rerun the failed jobs of the same run. If the code is at fault, fix it with a
  pull request that also raises the version. To give up, revert the version change. Until one of these is done, the
  next change to `Cargo.toml` on `main` releases the version.
- **Tagged, but not on crates.io:** rerun the failed `crates-io` job. It does nothing if the version is
  already there.
- **A bad version is out:** release a fixed one. Tags and published versions never change. The owner can
  `cargo yank` the bad one, which keeps new projects from picking it up.

## Setting up a new tool

Once, by the owner:

1. On GitHub, protect `main` and tags with the same rules as the other tools, and add an environment called
   `crates-io` that only `main` can use.
2. Merge version 0.1.0. The run makes the GitHub release, and only warns about crates.io: trusted publishing can't
   create a crate.
3. Publish that commit by hand, with a crates.io token that can only publish new crates and expires in a day.
   Revoke it afterwards.
4. In the crate's settings on crates.io, add a trusted publisher: this repository, workflow `release.yml`,
   environment `crates-io`. Then turn on "Require trusted publishing for all new versions", so that a leaked token
   can't publish.
