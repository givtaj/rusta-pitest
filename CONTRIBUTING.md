# Contributing

Bug reports, focused fixes, and documentation improvements are welcome. For a
large feature or a change to CLI/report semantics, open an issue before building
it so the intended behavior can be discussed.

## Get started

Install a current stable Rust toolchain with `rustfmt`, `clippy`, and `rust-docs`,
Python 3.9 or newer, and Git. Clone the public repository:

```sh
git clone https://github.com/givtaj/rusta-pitest.git
cd rusta-pitest
cargo run --locked -- --help
```

Create a branch for your change. Keep unrelated work out of the pull request and
add regression coverage when fixing behavior. Never include credentials,
private endpoints, raw customer data, or local machine configuration in a commit.

## Checks

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s tests -p 'test_*.py'
cargo build --locked --release
python3 scripts/release-smoke.py target/release/rusta-pitest
python3 scripts/generate-notices.py --output-dir target/notices
python3 scripts/generate-notices.py --output-dir target/notices --check
```

Tests use temporary loopback servers and synthetic responses. They do not require
Roots, SleepAPI, a database, or access to another project. Dependencies may need
to be downloaded on the first build. Notice generation uses locked dependency
metadata and the toolchain's standard-library copyright file. Release checks
additionally audit the lockfile with `cargo-audit` 0.22.2 and
`cargo audit --deny warnings` and verify extracted artifacts on each supported
target. See the [release policy](docs/release-policy.md).

`tests/calibration.rs` checks reported numbers against loopback fixture servers
in real time (offer accuracy, a fixed 20 ms delay, a 1 s stall), so it takes
about 12 s. These tests run on the wall clock; on a machine that is busy with
other builds they can fail, so rerun them on a quiet machine before treating a
failure as a regression. Tests marked `#[ignore = "KNOWN GAP: ..."]` describe
accuracy the runner does not have yet; they fail today, or fail intermittently.
Run them with:

```sh
cargo test --locked --release --test calibration -- --include-ignored --test-threads 1
```

A change that fixes one of those gaps should remove its `ignore` in the same pull
request, adjusting the test if the fix changes the command line or the report
fields. Do not remove an `ignore` only because the test passed on your machine.
While any of them is still ignored, `cargo test --locked` reports ignored tests,
which the [release policy](docs/release-policy.md) threshold of zero ignored Rust
tests does not allow. A release therefore waits until these gaps are fixed,
unless a maintainer amends that policy explicitly.

## Pull requests and bug reports

Open a pull request against `main` describing the problem, resulting behavior,
and checks performed. Include operating system, runner version, and a minimal
synthetic reproduction in bug reports. Explain report-schema or exit-code
changes explicitly. CI must pass on Linux x86_64 and macOS arm64 before merging.

Use [GitHub issues](https://github.com/givtaj/rusta-pitest/issues) for ordinary
bugs and questions. Follow [SECURITY.md](SECURITY.md) for suspected
vulnerabilities. Be respectful and keep discussion focused on the work.

By submitting a contribution, you agree to license it under the project's
[Apache 2.0 license](LICENSE). Preserve applicable dependency notices in release
artifacts.
