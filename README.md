# one-unit

Runs one test, or lints one crate, and says whether it passed. It is for the moment after a big CI job goes
red: rerun the one thing that failed, at any commit, without the rest.

```console
$ one-unit test app::e2e serves_http
one-unit: passed: app::e2e serves_http (0.41 s)
```

## Install

```bash
cargo install --locked --git https://github.com/kaeawc/one-unit
```

## Use

```bash
one-unit test rb-core stats::tests::parses_durations    # a unit test
one-unit test rb::e2e serves_http                       # a test in tests/e2e.rs
one-unit test rb::bin/rb cmd::env::tests::renders       # a unit test in a binary
one-unit clippy rb-core                                 # every target, warnings fail
one-unit doc rb-core                                    # broken links fail
one-unit feature rb-db postgres                         # one feature, no default features
one-unit test rb::e2e pg_works -- --features postgres   # the rest goes to cargo
one-unit affected origin/main                           # what a change touched, and nothing else
```

Tests are named the way nextest prints them, so you can paste from a CI log.

## Affected

```console
$ one-unit affected origin/main
one-unit: passed: affected origin/main: clippy and test core; check app (0.80 s)
```

The change is every file that differs between the merge base of the base and `HEAD`, and the working tree:
staged, unstaged and untracked (not ignored) files, and a rename counts as both paths. Each file belongs to
the workspace member whose directory is the deepest one containing it. Then, stopping at the first step that
fails:

1. `cargo clippy --all-targets -p <changed>... -- -D warnings`
2. `cargo test --no-fail-fast -p <changed>...`
3. `cargo check --all-targets -p <dependents>...`, skipped when there are none

Dependents are the crates that use a changed one, transitively. A dev-dependency edge adds its crate but goes no
further: a crate's tests don't reach its users. Files outside every crate, such as a root `README.md`, are
listed on stderr and don't change the verdict.

A workspace-wide file (the root `Cargo.toml`, `Cargo.lock`, `rust-toolchain*`, `clippy.toml`, `.clippy.toml`,
`.cargo/`) can break any crate, and checking them all would make the work grow with the repository. So if one
changed, the steps passed and some member was not among the changed crates, the answer is 125, naming the file.
In a repository of one crate there is no other, so it passes.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | It ran and passed |
| 1 | It ran and failed |
| 2 | Bad usage |
| 125 | Can't tell: no such test or crate, the test is ignored, or it didn't build |

`affected` adds these 125s: not a git repository, an unknown base, no merge base, a workspace that doesn't load,
nothing changed, no changed file in a crate, and a workspace-wide file that changed with members left unchecked.
A step that fails, including a changed crate that doesn't build, is 1.

`cargo test` exits 0 when a name matches nothing. `one-unit` doesn't. 125 is what `git bisect run` reads as
"skip this commit", so this finds the commit that broke a test:

```bash
git bisect start <bad> <good>
git bisect run one-unit test rb::e2e serves_http
```

## Limits

- It runs cargo, so it is as fast as cargo's build cache lets it be.
- Only tests using Rust's standard harness.
- `affected` uses default features and takes no cargo arguments: a feature one crate has and a dependent lacks
  would read as a failure. It needs `git` on `PATH`.

## License

MIT or Apache-2.0, at your option.
