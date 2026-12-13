# one-unit

Runs one test, or lints one crate, and says whether it passed. It is for the moment after a big CI job goes
red: rerun the one thing that failed, at any commit, without the rest.

```console
$ one-unit test app::e2e serves_http
one-unit: passed: app::e2e serves_http (0.41 s)
```

## Install

```bash
cargo binstall --git https://github.com/kaeawc/one-unit one-unit    # a prebuilt binary
cargo install --locked --git https://github.com/kaeawc/one-unit     # or build it
```

Each [release](https://github.com/kaeawc/one-unit/releases) has `one-unit-<target>-v<version>.tar.gz` and its
`.sha256` for Linux (x86_64 and arm64, static) and macOS (arm64).

## Use

```bash
one-unit test rb-core stats::tests::parses_durations    # a unit test
one-unit test rb::e2e serves_http                       # a test in tests/e2e.rs
one-unit test rb::bin/rb cmd::env::tests::renders       # a unit test in a binary
one-unit clippy rb-core                                 # every target, warnings fail
one-unit doc rb-core                                    # broken links fail
one-unit feature rb-db postgres                         # one feature, no default features
one-unit test rb::e2e pg_works -- --features postgres   # the rest goes to cargo
```

Tests are named the way nextest prints them, so you can paste from a CI log.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | It ran and passed |
| 1 | It ran and failed |
| 2 | Bad usage |
| 125 | Can't tell: no such test or crate, the test is ignored, or it didn't build |

`cargo test` exits 0 when a name matches nothing. `one-unit` doesn't. 125 is what `git bisect run` reads as
"skip this commit", so this finds the commit that broke a test:

```bash
git bisect start <bad> <good>
git bisect run one-unit test rb::e2e serves_http
```

## Limits

- It runs cargo, so it is as fast as cargo's build cache lets it be.
- Only tests using Rust's standard harness.

## License

MIT or Apache-2.0, at your option.
