# one-unit

Runs one test, or lints one crate, and says whether it passed. It is for the moment after a big CI job goes
red: rerun the one thing that failed, at any commit, without the rest.

```console
$ one-unit test app::e2e serves_http
one-unit: passed: app::e2e serves_http (0.41 s)
```

## Install

```bash
cargo binstall one-unit            # a prebuilt binary
cargo install --locked one-unit    # or build it
```

In GitHub Actions, with the version pinned:

```yaml
- uses: taiki-e/install-action@v2
  with:
    tool: one-unit@0.3.2
```

Each [release](https://github.com/tinkworks/one-unit/releases) has `one-unit-<target>-v<version>.tar.gz` and its
`.sha256` for Linux (x86_64 and arm64, static) and macOS (arm64).

## Use

```bash
one-unit test rb-core stats::tests::parses_durations    # a unit test
one-unit test rb::e2e serves_http                       # a test in tests/e2e.rs
one-unit test rb::bin/rb cmd::env::tests::renders       # a unit test in a binary
one-unit test rb-core stats::tests::a retry::tests::b   # several, in one process
cargo nextest list -T oneline | one-unit test -         # a list, one `unit name` a line
one-unit test rb::e2e serves_http --range v1.2..main    # the commit that broke it
one-unit clippy rb-core                                 # every target, warnings fail
one-unit doc rb-core                                    # broken links fail
one-unit feature rb-db postgres                         # one feature, no default features
one-unit test rb::e2e pg_works -- --features postgres   # the rest goes to cargo
one-unit affected origin/main                           # what a change touched, and nothing else
one-unit affected origin/main --all-features            # the same, with the code behind features
one-unit affected origin/main --filterset 'not test(slow_)'  # the tests a nextest filterset matches
one-unit check                                         # fmt, clippy, deny and the tests, before a push
one-unit test --stress                                 # the tests on a host overloaded on purpose
one-unit test --leak-check --prefix rb-test-            # fail if the tests leave files or processes
one-unit run --parallel 'lint=cargo clippy --all-targets' 'test=cargo nextest run'  # named checks at once
```

Tests are named the way nextest prints them, so you can paste from a CI log.

After a second `--` come flags for the test harness: `one-unit test rb::e2e serves_http -- -- --nocapture`. Anything there
that is neither a flag nor a flag's value is bad usage: the harness would run it as one more test, and it could stand in
for a named one that is missing. Cargo refuses such a name before the second `--`, and that is 125. The names are always
matched exactly, with or without `--exact`.

## Several tests

Several tests of one unit (a crate's library, a test target or a binary) run in one process, each once. `-` reads the
tests from stdin, and each unit in the list gets one process. It passes only if every test that was named ran and passed.

```console
$ one-unit test base tests::pid_a tests::trips_a tests::trips_b
...
one-unit: base tests::trips_b: only fails together with others
one-unit: FAILED: base, 3 tests (0.16 s)
```

Tests in one process share its memory, environment and working directory. So after a failure, each test that isn't known
to have passed runs again alone, and gets a line: it fails alone too, or it only fails together with others. If the process
died, the tests that had no result yet and pass alone are counted in one line. It is a failure either way. A name that
matches no test, an ignored test and one that a flag such as `--skip` left out are named, and are 125.

Several tests get no stdin, and their stderr is a pipe, the first time and again alone. One test alone gets yours.

With several units, each unit's output is printed whole when it ends, and a failure doesn't stop the others. At the end each
unit gets a line, and the last line is the answer for all: 1 if one failed, else 125 if one can't tell, else 0. As many
units run at once as there are cores, and on Linux at most one for each 512 MB of free memory. macOS doesn't say how much
is free in a file, so there it is cores only. `--jobs <n>` sets another number.

On tinkworks/rust-build at b48230e, an Apple M3 Max busy with other builds (load 31 to 43), 13 December 2026, everything built
before, medians of 7 rounds:

| | Time |
| --- | --- |
| Eight tests of rb-core, eight times `one-unit test rb-core <name>` | 0.59 s |
| The same in one, `one-unit test rb-core <name>...` | 0.08 s |
| All 188 tests in 14 units, `cargo nextest run` | 3.8 s |
| The same from a file, `one-unit test - < list` | 3.5 s |

The first run of the whole list took 38 s there, although `cargo nextest list` had just built every test: see Limits.

## Range

`--range <good>..<bad>` finds the commit that broke a test. It runs the test at the good commit, then at each
first-parent commit after it, oldest first, and stops at the first that fails. `<good>..` goes up to `HEAD`.

```console
$ one-unit test rb::e2e no_compile_time_manifest_dir_outside_build_scripts --range 4a1ca65..dc6ca3e
one-unit: 4a1ca65 can't tell, no test has that exact name (46.10 s) Sanctioned unsafe boundary crates with enforced SAFETY comments (#77)
one-unit: 3a5e777 can't tell, no test has that exact name (2.67 s) docs: docs/benchmarks.md as the one source of published numbers (#83)
one-unit: 377bd7c can't tell, no test has that exact name (1.59 s) release: opt-in crates.io publishing through trusted publishing (#85)
...
one-unit: dc6ca3e FAILED (1.76 s) docs: per-worktree disk cost and a recommended setup for many worktrees (#86)
one-unit: FAILED: rb::e2e no_compile_time_manifest_dir_outside_build_scripts: first at dc6ca3e, and the test is new there: 377bd7c doesn't have it (52.59 s)
```

That is tinkworks/rust-build on an Apple M3 Max busy with other builds, 13 December 2026, with nothing built before. The same
command again took 7.59 s.

Each commit gets a line, and only the one that fails shows its output. The result also says what came before it: the
test passed there, the test is new in the commit that fails (two changes clashed, and the repair may belong to the
other one), or so many commits in between can't tell.

Your checkout is not touched. The commits are checked out in a git worktree of its own in the temporary directory,
removed at the end and, if a run was killed, by the next one; your git hooks don't run. It builds into
`one-unit-range` in your target folder and keeps that for the next run. `cargo clean` removes it. Each commit starts from
freshly written files, so the workspace's own crates are built again for each, and its dependencies only when they change.

## Run

`one-unit run` takes checks as `name=command`, each command a string for the shell, and reports each one in the order
given: its output, whether it passed and how long it took. Every check runs to its end, whatever the others do, and the
exit code is 1 if one failed.

```console
$ one-unit run --parallel 'lint=cargo clippy' 'test=cargo nextest run'
== lint: ok (12 s)
...
== test: ok (9 s)
...
```

`--parallel` runs them at the same time; without it they run one after another. At once, each check is its own process
group, so `INT` or `TERM` stops everything each one started: the ones still running are named with their output so far,
and the exit code is 130 for `INT` or 143 for `TERM`. Under GitHub Actions, a passing check's output is folded into a
group, and a failing one gets an error annotation.

## Prepush

`one-unit prepush` runs the local gate: the steps a change needs, cheapest first, stopping at the first failure. The
steps are the repository's, in the root `Cargo.toml`:

```toml
[workspace.metadata.one-unit.prepush]
base = "origin/main"          # what a change is against, unless --base says otherwise
verdict = "ci-verdict.toml"    # the path table that says which checks a change needs

[[workspace.metadata.one-unit.prepush.step]]
name = "fmt"
run = "cargo fmt --all --check"
checks = ["rust"]             # the ci-verdict checks that plan it; none: any change

[[workspace.metadata.one-unit.prepush.step]]
name = "affected"
run = "one-unit affected {base}"
checks = ["rust", "cargo"]
quick = true                  # also in --quick
soft = true                   # an exit code other than 0, 1 or 2: say why and go on
skips = ["clippy", "test"]     # a pass means these need not run
missing = "cargo deny --version"    # if it fails, the step is skipped
why = "cargo-deny isn't installed"  # and this is said
```

The change is every file since the merge base with the base, plus uncommitted and untracked ones. `{base}` in a
`run` is the base. `--plan` prints the steps and runs nothing; `--quick` keeps the quick ones; `--all` runs every one.
Without a merge base, or when the path table can't be read, every step runs: never nothing. A step that names a check
the table doesn't have never runs, except with `--all`.

`one-unit plan` is `prepush --plan` in the normal mode. `one-unit hook install` points git at `.githooks/` and writes
its `pre-push` to run `one-unit prepush` (`--binary` names another one; `--force` replaces a hook that differs). Skip
it once with `git push --no-verify`.

## Check

`one-unit check` runs the gates to pass before a push, in one command: `cargo fmt --all --check`,
`cargo clippy --all-targets -- -D warnings`, `cargo deny check` (skipped when cargo-deny isn't installed) and the
tests (`cargo nextest run`, or `cargo test` without it). `--no-test` leaves out the tests.

`--low-disk` is for a small machine: it builds without incremental output or debuginfo, with one job for each core
and at most one for each 2 GB of memory, and it fails with the free space before a build rather than in the middle of
a link.

## Stress and leak-check

`one-unit test --stress` runs the workspace's tests on a host overloaded on purpose, so load flakes show here and not
by accident in CI. It builds first without the load, then for each run starts a burner (`stress-ng` when it is
installed, busy and forking threads otherwise) and runs `cargo test` at `cores × STRESS_FACTOR` threads, then
`cargo nextest` at `cores × NEXTEST_FACTOR`. `STRESS_FACTOR` (16), `NEXTEST_FACTOR` (4), `STRESS_RUNS` (1) and
`STRESS_TIMEOUT` (`30m`) tune it. A pass that fails, or runs out of time (its whole process group is stopped), is 1.

`one-unit test --leak-check` runs the workspace's tests and fails when they leave files in the temp directories or
processes behind: on Linux the command runs in a session of its own, and what is still in it afterwards is listed and
killed. `--prefix rb-test-` counts only entries named so (repeatable; without it every new entry counts). On macOS
only the directories are checked, as before, because `ps` has no session id there. Cargo arguments go after `--`.

## Affected

```console
$ one-unit affected origin/main
one-unit: passed: affected origin/main: clippy and test core; clippy app (0.80 s)
```

The change is every file that differs between the merge base of the base and `HEAD`, and the working tree:
staged, unstaged and untracked (not ignored) files, and a rename counts as both paths. Each file belongs to
the package whose directory is the deepest one containing it; a path git reports as a whole directory (a
submodule, an embedded repository) touches every package below it. A change to `Cargo.lock` or to the root
manifest's `[workspace.dependencies]` also changes the members that use what is different in it (see below), so
their tests run too. Then, stopping at the first step that fails:

1. `cargo clippy --all-targets -p <changed>... -p <dependents>... -- -D warnings`
2. `cargo test --no-fail-fast -p <changed>...`

`--filterset <EXPR>` runs step 2 as `cargo nextest run --no-fail-fast -p <changed>... --no-tests=fail -E <EXPR>`,
and so does the test run for changed features (see below); clippy doesn't change. The answer names the filterset. A
filterset that matches no test, one that nextest rejects (exit 94: a syntax error, but also a `binary()` or `package()` that
doesn't exist at this commit, which the exit code doesn't tell apart), or no `cargo-nextest` installed, is 125; an empty one
is 2. `--no-tests=fail` counts the whole run, not each crate: a changed crate without tests gives 125 only when no other
crate in the run has a matching test, otherwise it passes. Nextest's own profile
(`--profile`) is not passed: it uses its default one, with the default filter that your configuration gives it.
Nextest doesn't run doctests, so with `--filterset` they are not run.

`--all-features` turns on every feature of every crate, in the graph and in both steps. Without it, code behind a
feature that is off is not compiled. A changed file that such a `mod` leaves out is named (see below), but a change
that breaks only such code inside a file that is compiled passes.

Dependents are the members that use a changed crate in cargo's resolved graph for this platform, transitively,
through `[patch]` and path crates outside the workspace as well. A dev-dependency edge adds its crate but goes
no further: a crate's tests don't reach its users.

A changed file that no step covers is never a pass. If the steps pass and one of these changed, the answer is
125, naming the files, relative to the git top level:

- a file in no crate, such as a root `README.md`, `scripts/` or `docs/`. `--ignore <path>` (repeatable; a file,
  or everything under a directory, from the git top level) is your word that it can't affect any crate. It
  never applies to a file that a step compiled, a path crate outside the workspace or a workspace-wide file.
  [Lists in Cargo.toml](#lists-in-cargotoml) keep these paths, and say which crate reads such a file.
- a `.rs` file of a checked crate that nothing compiled: its `mod` is behind a `cfg` for another platform or a
  feature that is off, it is in a target whose `required-features` are off, or no `mod` names it. The files rustc
  read are in the dep-info it writes for every target clippy checks. One that clippy compiled only because a
  dependent turns a feature on, and the tests didn't, is named too, unless its target has no tests of its own (most
  examples and benches). `--ignore` applies, for a file that only a test reads, such as `tests/ui/*.rs`. A deleted
  file has nothing left to compile, and is not one of these.
- a file in a path crate outside the workspace: a member is checked through it, but nothing runs its tests.
- a file in a crate cargo didn't load, inside a member's directory: an excluded `fuzz/`, a test fixture, a path
  dependency that is off, vendored sources, a crate the change deleted or moved. The member is checked.
  `--ignore` applies, for when the member's tests cover it.
- a workspace-wide file, when some member was not among the changed crates. These are the root `Cargo.toml` and
  `Cargo.lock` when they can't be narrowed (see below), and `rust-toolchain`, `rust-toolchain.toml`, `clippy.toml`,
  `.clippy.toml` and anything under `.cargo/` anywhere in the repository: they can break any crate, and checking
  them all would make the work grow with the repository. One inside exactly one member's directory (no other crate
  at or below it) is that member's own. In a repository of one crate there is no other member, so it passes.

The root `Cargo.toml` and `Cargo.lock` are compared with the merge base, and narrowed to the crates they reach:

- **`Cargo.lock`:** the packages that are new or different in it, and every member that uses one, directly or
  through others. It can't be narrowed when one of them isn't in the graph (for another platform, or behind a
  feature that is off), or when anything but its packages is different.
- **Root `Cargo.toml`:** the entries of `[workspace.dependencies]` that differ, every member that lists one, and
  every member that uses a package of its name through others. It can't be narrowed when another section is
  different too (comments don't count), when no crate that lists one uses it in the graph, or when the merge base
  has no `Cargo.lock`, which is where the other packages it moved show.

`Cargo.lock` is looked at after cargo resolved the graph, so an edit that makes cargo rewrite it counts.

When these steps passed and a `Cargo.toml` or `Cargo.lock` changed, the features each package has in a build of the whole
workspace are compared with the merge base too. Every other member that uses a package that gained or lost one may rely on a
feature that only the changed crate asked for, so clippy and the tests run for it, in steps of their own:

```console
one-unit: features changed of serde, used by b
```

Those steps also take in the changed crates when nobody else asks for the feature. Such a member can rely on a feature that a
third crate asks for as well. So when one of these steps fails, it runs again with every member that uses a package the step
built with other features than the whole workspace does, and it is a failure if that fails too. The first steps are never tried
again.

The old features come from `cargo tree` on a copy of the merge base in the temporary directory, which is mostly links to
your checkout. When it needs packages that this machine doesn't have, such as the old version after a bump, cargo downloads
them. This changes nothing in your checkout but `target`. If it still can't be read, because the merge base doesn't load, there is
no network or the lockfile isn't beside the root manifest (`resolver.lockfile-path`), a pass is 125. So it is after a bump of a
vendored crate, as your checkout no longer has the old version.

It is a fast check before CI, not a replacement for it.

### Lists in Cargo.toml

```toml
# The root Cargo.toml: what can't affect any crate, as with --ignore. From the workspace root.
[workspace.metadata.one-unit]
ignore = ["docs", "CHANGELOG.md", ".github"]

# A crate's Cargo.toml: what its tests or its build read outside its directory. From that directory.
[package.metadata.one-unit]
reads = ["../../contract/cases"]
```

Each entry is a file, or everything under a directory; there are no globs. A change to a file in `reads` counts as a change to
the crate: clippy and its tests run, and its dependents are linted. `--ignore` adds to `ignore`, and `reads` goes before both. So
before you ignore a directory, look for the tests that read it, and name it in `reads` there.

What a list can't do:

- Excuse a file in the change that edits the list. An edited `ignore` does nothing yet, and an edited `reads` only adds its
  crate, so the file is still named, with 125. An edit to another part of the manifest is fine, if the list is in a table with
  the header above. In another form, any edit of the manifest counts.
- Find all who read a file. If two crates do, name it in both.
- Excuse a workspace-wide file, or with `reads` one that is in another crate: the crate that reads it is checked as well, and
  all that is said above about the file stays. One in a crate that cargo didn't load, such as a fixture, has to be in `ignore`
  too.
- Name a path that doesn't exist, in upper and lower case as git has it, or one outside the repository. That is 125, also when
  the change doesn't touch the crate, as is any other key below `one-unit`. Only `ignore` can name what the change itself removed.
- See through every link. `reads` follows those in the path it names, and not those in the directory it leads to. `ignore`
  means the link itself.

### As a library

A program that has a change's files only as text, with no checkout, no git and no cargo, such as a server that reads them
through GitHub's API, can ask `one_unit::reach::reach(lock, old_lock, packages, changed)`: the root `Cargo.lock` after
and before the change, each package by path with its directory, and the changed paths. It answers the changed crates and
their dependents, or `Reach::Everything` with the reason, which is 125. It knows less than `affected`, so it answers wider,
never narrower: `Cargo.lock` doesn't mark dev-dependencies, so their users count too, and any change to a `Cargo.toml`
(a package's can turn on features of a dependency the others share), or to a file in no crate, is every crate.

`one_unit::platforms::platforms(lock, crates, paths, source, on, against)` answers which crates can behave differently
on one target than on another (`one_unit::cfg::AARCH64_MACOS` against `X86_64_LINUX`), with a reason each: a cfg in
their own code that can differ, a target-specific dependency, a build script that reads the target, Objective-C,
Swift or C that tests a platform macro, or a crate that uses one of those. It is a token scan, not a compiler, so it
answers wider, never narrower: a file it can't place in the module tree counts. `source` gives
`one_unit::platforms::Source::read(path, text)` of a file, which depends on the text alone: keep it by blob id and only
changed files are read again.

Take it with `default-features = false`: the library then depends on std alone. The `cli` feature, on by default, is
the binary's.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | It ran and passed |
| 1 | It ran and failed |
| 2 | Bad usage, such as a line on stdin that isn't `unit name`, or a test's name after a second `--` |
| 125 | Can't tell: no such test or crate, the test is ignored, it didn't build, the test harness left no summary of its own, or stdin names no test or can't be read |

With `--range`, 0 is a pass at the bad commit with no failure before it, and 1 is a commit that fails after the good
one. 125 is a good commit that already fails, no answer at the bad one and no failure before it, an unknown
commit, two ends that are the same, a good one that isn't a first-parent ancestor of the bad one, another run using the
build folder or the worktree, and a directory in the way of the worktree. `--manifest-path` or `--target-dir` after `--` is
bad usage.

`affected` adds these 125s: not a git repository, an unknown base, no merge base, a workspace that doesn't load
(including a graph that can't be resolved), nothing changed, no changed file in a crate, cargo killed by a
signal or clippy not installed after a step failed, a changed file that no step covers or nothing compiled, a wrong
list in a `Cargo.toml`, and features at the merge base that can't be read (see above). A step that fails, including a
changed crate that doesn't build, is 1.

`cargo test` exits 0 when a name matches nothing. `one-unit` doesn't. 125 is what `git bisect run` reads as
"skip this commit", so on a long range this halves its way to the commit that broke a test, in your checkout:

```bash
git bisect start <bad> <good>
git bisect run one-unit test rb::e2e serves_http
```

## Limits

- It runs cargo, so it is as fast as cargo's build cache lets it be.
- Only tests using Rust's standard harness.
- Each unit of a list is built with the features it has on its own, as when one test runs alone. A build of the whole workspace
  can have turned on more, and then the first run builds some crates again. After an edit the units wait for each
  other's builds.
- A list has no time limit for a test, and doesn't read nextest's configuration.
- Nextest reports a process that a test left running. `one-unit` doesn't. With several tests it doesn't wait for it
  either. One test alone does, if the process holds stdout, and so does `--range`.
- A test can print what looks like the harness's output, and then it can be 125 although it passed. It takes a lone
  `running 1 test` or summary line with `--nocapture`, or another test binary that the test starts, that writes to the
  same stdout and that dies before its summary.
- After a failure, the tests without a result run again one after another. If a process with many tests died early,
  that is many runs.
- `--range` runs every commit in turn, up to the first that fails, on this platform and with the same cargo
  arguments. It takes one test, and no `--manifest-path` or `--target-dir`, which would lead every commit to the same tree: start it in
  the directory you want instead. Submodules aren't checked out, and cargo doesn't see a `.cargo/config.toml` or
  `rust-toolchain.toml` above the repository. It can't tell a commit that doesn't build from one without the test's
  target. It needs `git` on `PATH`.
- `affected` uses this platform, and default features or all of them: it takes no other cargo arguments, because a
  feature one crate has and a dependent lacks would read as a failure. `--filterset` is the one way to run fewer tests, and
  a pass with it vouches only for the tests it matched; it takes no other nextest arguments, so no `--profile`. With `--all-features`, code that is only
  there while a feature is off isn't checked. A crate that uses a changed crate or package only for another
  platform, or behind a feature that is off, is not among its users. It needs `git` on `PATH`.
- `affected` lints dependents, which type-checks them; their tests don't run. Code of theirs that clippy never
  sees, under `#[cfg(not(clippy))]`, isn't checked.
- Whether something compiled a changed source file is asked per file. Code in it that a `cfg` turns off isn't
  noticed, not even all of it (`#![cfg(windows)]` or `#![cfg(feature = "x")]` at its top). Nor is a file that is
  only read as text (`include_str!`), or a source file not named `.rs`. A file that only the tests compile is named
  although they ran: under `#[cfg(not(clippy))]`, or under `#[cfg(not(feature = "x"))]` when a dependent turns `x` on.
- Cargo gives a crate every feature that any crate in the same step asks for, as it does for the whole workspace.
  So `affected` doesn't notice a feature that one of them forgot to ask for, or a warning in code that is only
  there while a feature is off. The features it compares are those of a build with tests. What breaks only in one without
  them, because a dev-dependency asked for the feature, isn't noticed. Nor is a member that a changed feature breaks only
  together with a feature that a crate outside those steps asks for.
- `affected` doesn't trace a file a crate compiles or reads from another crate's directory (`include_str!`,
  `#[path]`, a symlink, a test that opens a file): changing the target doesn't count as changing the crate, unless the
  crate's `reads` names it.
  Git names a changed submodule, not the files in it: one inside a member's directory, or with a member in it,
  can hide a crate or a file that nothing checked, or a feature that changed.
- `affected` reads the graph for the machine it runs on, also when `build.target` names another. An old warning in
  a dependent, or in a member that a checked crate uses, fails too, as it does in `cargo clippy --workspace`. So does one, or a
  test that failed before, in a member that is there because of its features.
- Files marked `skip-worktree` or `assume-unchanged` are not seen by git, so not by it.

## License

Licensed under the [Functional Source License, Version 1.1, ALv2 Future License](LICENSE-FSL.md)
(FSL-1.1-ALv2): the source is available, you may use it for anything except a competing service, and
each version becomes Apache-2.0 two years after its release. Unless you explicitly state otherwise, any
contribution intentionally submitted for inclusion in this project by you is licensed the same way.
