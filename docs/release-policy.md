# Alpha release policy

This policy defines the minimum evidence required to publish a rusta-pitest
alpha. A failed required threshold blocks publication; a historical pass or a
pass from another revision does not substitute for the release candidate.

## Required thresholds

| Area | Threshold | Evidence |
| --- | --- | --- |
| Source identity | One committed release revision; package version and tag match exactly; no source changes after validation | Candidate SHA, `Cargo.toml`, lockfile, and tag |
| Formatting and lint | Zero formatting differences and zero Clippy warnings | `cargo fmt --check`; `cargo clippy --locked --all-targets -- -D warnings` |
| Rust correctness | Zero failing or ignored Rust tests on each supported release platform | `cargo test --locked` on Linux x86_64 and macOS arm64 |
| Build provenance and notices | Zero failures in the Python regression suite run from a Git checkout | `python3 -m unittest discover -s tests -p 'test_*.py'` |
| Dependency audit | Zero known vulnerabilities and zero denied warnings in the locked dependency graph | Install `cargo-audit` 0.22.2 with `--locked`; run `cargo audit --deny warnings` against the current advisory database |
| Release review | Zero unresolved critical or high severity correctness or security findings | Independent review of candidate code and outgoing artifacts |
| Executable behavior | Every required smoke case passes against temporary loopback servers | Packaged binary smoke results on each supported platform |
| Artifact identity | Version equals the release version; JSON build revision equals the candidate; clean source metadata | `--version` and smoke JSON from release builds |
| Distribution integrity | Every distributed archive has a matching SHA-256 digest; extracted binary passes smoke checks | Release archives, `SHA256SUMS`, and workflow results |
| Dependency notices | Every target's locked dependency notice bundle is generated and verified, including the toolchain standard library | `scripts/generate-notices.py`, its `--check` mode, and archive contents |
| User documentation | Install instructions, supported platforms, exit codes, limitations, and release notes match the candidate | Reviewed README and release notes |

Required behavioral coverage includes successful GET and JSON POST requests,
explicit expected error statuses, unexpected status failure, timeout and
transport/body failure accounting, request-count and duration runs, concurrency,
wizard cancellation, SleepAPI dry-run and contracts, and JSON output that
preserves existing files. Tests must establish that attempted requests equal the
sum of success, unexpected status, timeout, and transport/body failure counts.
Every attempt contributes a latency sample. Smoke tests exercise the distributed
executable's version, GET/POST, failure exit codes, and saved report behavior;
the broader regression suite covers the remaining cases. From alpha.3 onward,
both built and extracted release binaries must also pass OpenAPI generation,
traffic-free preview, explicitly bound authenticated GET, response-validation
failure, write refusal, and existing-output protection smoke checks.

OpenAPI acceptance also covers API keys, security alternatives and combined
requirements, authentication/header conflicts, request budgets, rate pacing,
full-response timeouts, and response-size limits against disposable loopback
fixtures. These checks do not authorize traffic to external services.

Candidates containing cookie security bindings must additionally verify exact
cookie construction, isolated synthetic users, failed positive assertions for
documented 401/403 responses, traffic-free preview without resolving secrets,
and preflight rejection of missing/malformed/conflicting bindings. Built and
extracted binaries must pass the cookie-authentication release smoke. This
alpha.6 capability retains suite/report version 1 and selected GET/HEAD scope.

From alpha.4 onward, built and extracted binaries must additionally pass authored
workload preview without secrets/traffic, isolated actor headers, expected denial,
schema-v2 accounting/redaction, explicit write refusal and opted-in immutable replay,
threshold-failure and bounded-evidence-loss smokes. Artifact checks also exercise
OpenAPI byte-limit options, reserved-character path encoding, and incomplete-line
EOF cancellation. Full regressions cover fixed arrivals under slowdown, reserved
group capacity, phase/scoped-threshold attribution, interrupted drain, and bounded
large-plan bookkeeping. Distribution checks verify included docs/examples and
preview the extracted workload example. Functional fixture completion must be
bounded, including teardown after a client rejects a response early.

Candidates containing structured workload queries must verify exact percent
encoding, repeated-name ordering, empty values, UTF-8 data, and query redaction
through the built and extracted release binaries. Malformed fields and query
budgets must reject the plan before setup as well as measured traffic. Preview
must remain nonexecuting, and plans omitting queries must keep their existing
behavior. The complete synthetic query example must be packaged and previewable.
This alpha.6 addition retains workload version 1 and report schema version 2.

Candidates containing private actor fixtures must exercise built and extracted
binaries against a disposable loopback service. Verify preview without private
environment values, correct per-actor path and query binding, and successful
assertions with matching synthetic credentials. Reuse or swap a credential and
verify that a measured HTTP 200 response fails its actor's field assertion while
the schema-only control passes. Check report and diagnostic redaction of fixture
bindings and values.

For releases with `workload capacity`, run the extracted executable on each
supported platform against the bounded two-slot loopback fixture. Verify the
first failing and confirmed levels for sustained reads and for bursts, and
identify the platform and release revision in the evidence.

From alpha.5 onward, built and extracted binaries must also reject decoded YAML
alias expansion beyond the configured input budget and excessive schema reference
expansion before request execution. Small supported inputs must remain usable;
rejected inputs must preserve existing output files and send no API traffic.

From alpha.12 onward, built and extracted binaries must run `get --rate`
against a loopback fixture with exact offer counts and a saved `verdict` that
matches the exit code: a healthy target passes or, on a busy host, is
`inconclusive`; a failing target is `fail` with exit `1`; and a client paused
mid-run is `inconclusive` with exit `3`, every lost offer counted as
`scheduler_late`. Executed workload reports must carry a `verdict` and a
`generator` object, and previews `verdict: preview`. The real-time calibration
tests in `tests/calibration.rs` are part of `cargo test` on every supported
platform; none may be ignored. On GitHub's hosted Macs, whose timing is less
steady, the three tests that require 99.9% of offers to start may take up to
three tries, and one run must meet every check.

From alpha.13 onward, built and extracted binaries must send header and
cookie values read with `--header-file`, `--cookie-file` and a `NAME_FILE`
binding to a loopback fixture that sees each value, while the saved report,
standard output and standard error contain none of them and the report lists
only the header names. Setting both `NAME` and `NAME_FILE` must exit `2`
before any request. Passing and failing runs must end standard error with a
`Result:` line whose run ID matches the report's `run_id`; `--output` with
`{run_id}` or `{time}` must create the file with that ID or start time; and an
unknown `{name}` placeholder must exit `2` before any request and create no
file.

From alpha.14 onward, built and extracted binaries must print the verdict of a
single `get` request as the first line of standard output. They must refuse a
mistyped command with exit `2` before any request. Of what was typed, the
error may show only an option's name or a number out of range.

The initial public alpha has 46 Rust tests. The Python suite includes four
offline build-provenance regressions and notice-generation tests. The final
published release records the observed counts; all discovered tests must pass.
The provenance tests cover a
clean or modified checkout, a linked worktree, a standalone source archive, and
an archive nested inside an unrelated Git checkout. Source-archive builds must
report unknown Git identity, rather than borrowing the enclosing repository's
revision. A test-count change requires review; a count alone is not evidence
that the behavioral requirements passed.

The dependency audit runs with `cargo-audit` 0.22.2 and a freshly fetched
advisory database. Vulnerabilities or warnings denied by `--deny warnings` block
publication. No advisory suppression is part of the initial public alpha's
acceptance criteria. An advisory scan
reflects the database checked at release time, not a guarantee against future
disclosures.

Critical/high findings are those that can expose secrets, corrupt user files,
produce materially incorrect test results, or prevent a documented core workflow
from working. Lower severity limitations may ship only when recorded in the
release notes with a clear scope. Release review is not a claim of a complete
security audit.

## Performance interpretation

There is no universal requests-per-second or latency threshold for an HTTP test
runner. Results depend on the tested API, host, network, concurrency, payload,
and response size. This alpha gates on correct accounting and bounded test
completion, not a speed claim. Authored workloads provide configurable latency,
start-lag, scheduled-to-terminal, error-rate and unsent-rate thresholds with
explicit scope/sample requirements. These are caller-defined acceptance criteria,
not universal release performance targets. Direct benchmarks and generated suites
retain their documented pass rules; configurable throughput thresholds are absent.

Start at concurrency 1–4 and increase cautiously while observing the client and
target service. No maximum safe concurrency or capacity has been established;
the accepted argument range is not a verified operating limit.

Functional fixtures use controlled local responses and timeouts. A fixture pass
does not establish the capacity or current behavior of Roots, SleepAPI, or any
other external service.

## Supported release scope

- Linux x86_64 built and tested on Ubuntu 24.04. Older glibc distributions,
  musl/Alpine, and other Linux architectures are unverified.
- macOS arm64 built and tested on the selected GitHub runner. Intel macOS and
  Windows are unverified. The macOS executable is unsigned and not notarized.
- The `Dockerfile` builds a container image from source for Linux x86_64 or
  arm64. CI builds and smoke-tests it on both architectures when a pull
  request changes its build files or examples. A maintainer may publish it
  to `ghcr.io/givtaj/rusta-pitest` by running the `Container image` workflow
  for `main` or for a version tag; the workflow smoke-tests both
  architectures first and refuses to replace a published version. The image
  is a convenience and not a release artifact; no threshold above depends on
  it.
- Direct benchmarks use HTTP/HTTPS over HTTP/1.1 with closed-loop concurrency,
  or fixed-rate open-loop arrivals with `--rate`, and connection reuse. From
  alpha.13, `get` and `post` also send custom headers and cookies. OpenAPI
  suites support documented scalar headers, bearer, header API-key and cookie
  authentication, with explicitly selected GET/HEAD execution.
  Neither mode enables proxies, automatic retries, redirects, warmup, or
  distributed load generation.
- Authored workloads support static per-actor cookie/custom-header bindings,
  fixed arrivals, reserved groups, phases, explicit setup and request sequences,
  and selected opted-in POST/PUT/PATCH/DELETE operations. Bodies and replay keys
  are immutable; managed login/renewal and target lifecycle/cleanup are outside
  scope. Proxies, redirects, hidden retries and unbounded queues remain disabled.
- Request/profile/suite reports retain JSON schema version 1. Authored workload
  reports use schema version 2 and workload version 1; consumers must check both
  schema version and kind. All remain alpha interfaces. Future incompatible
  changes must be called out and use an appropriate schema version.

## Release procedure

1. Review the implementation branch and prepare a release candidate with updated
   package version, lockfile, changelog, and versioned release notes. Inspect
   outgoing files for credentials, private data, and machine-specific state.
2. Run the required checks and independent review. Resolve blocking findings and
   rerun the affected checks; any source change requires validating the final
   revision again before tagging.
3. Integrate the reviewed candidate through a pull request after required CI
   passes. The initial public snapshot may initialize `main` directly, with the
   same mandatory review and CI gates before any release. Confirm the final
   commit and validate its exact source.
4. Create the version tag at that commit. Build archives from the tag and verify
   the extracted binaries on every supported release platform. Generate and
   verify SHA-256 checksums. Generate each target's dependency notices and include
   `THIRD-PARTY-NOTICES.txt`, `THIRD-PARTY-MANIFEST.json`, and
   `RUST-STDLIB-LICENSE.html` in the archive and its internal checksum list.
   Include the tracked docs/examples with their relative paths and verify every
   payload file recursively against internal checksums after extraction.
5. Publish a GitHub prerelease only when all required thresholds pass. Attach
   platform archives and `SHA256SUMS`; record the commit, successful workflow
   links, supported platforms, and known limitations in the release notes.
6. Read back the published tag, prerelease state, and assets. Download the assets
   and verify their checksums. Record the publication result.

The public repository contains reusable source, tests, and documentation.
Machine state, private project evidence, credentials, and operational transcripts
do not belong in its history. The Cargo package uses an explicit source allowlist;
GitHub's autogenerated source archives contain all tracked files. crates.io
publication is a separate distribution decision.
Builds made from source archives without their own Git metadata report
`git_revision: null` and `source_dirty: null`. Official binary archives are built
from the tagged checkout and must carry the exact release revision and a clean
source marker.

Never move a published version tag or silently replace a release binary. If a
release has a blocking defect, mark its release notes as withdrawn, direct users
to a corrected alpha, and publish that correction under a new version.
