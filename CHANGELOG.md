# Changelog

## Unreleased

- When a workload or capacity sweep does not start because a private value is
  missing or malformed, the message names the value's place in the plan but not
  the variable that stands there, as in
  `fixture_environment_missing_or_invalid: actors.alice.fixtures.tenants`. An
  error about a workload's request as a whole names the request and the actor,
  as in `request_path_invalid: requests.read for actors.alice`. A capacity plan
  has only one of each, so there it is the code alone. The code stays first, and
  the value itself is still never shown.

## 0.1.0-alpha.14 — Verdict first and clean stops

- A run that sends one request, the default for `get`, `post` and `target`,
  prints its verdict before the measurements, as `demo` already does:
  `PASS — GET /health returned 200 (expected 200)`. For `get` and `post` it is
  the first line; `target` prints its heading first. The line shows the method,
  the URL path, the outcome and the expected status, never the host, a user
  name or password, the query, the fragment or the body. A secret inside the
  path, as in some webhook URLs, does show, in CI logs too. Runs with
  `--requests` above 1 or `--duration-secs` print as before. The exit code, the
  `Result:` line and the JSON report are unchanged.
- Errors about a mistyped command never repeat the text that was typed, because
  it can hold a secret. They name the option, show `[hidden]` in place of the
  text and say what is wrong. Header and cookie errors count the uses of an
  option, so `--cookie-env 1` is the first `--cookie-env`, and give no name or
  variable. At most the name of a mistyped option or a number out of range is
  shown. Exit codes are unchanged.
- Workload, capacity and `--rate` runs stop on SIGTERM as they do on Ctrl-C:
  they drain the requests in flight, print their result and, with `--output`,
  save a report marked interrupted. `kill`, `timeout` and most process
  managers send SIGTERM, which used to end these runs at once with no report.
- The wizard offers **0 — Demo** first and makes it the default, so a first run
  works without Roots or any other server. Choices 1 to 6 are unchanged.
- JSON reports are written through a buffer. They used to reach the file in
  pieces of a few bytes, one system call each, which could make a large report
  slow to save on a slow filesystem, such as a folder mounted from Docker
  Desktop. The report is unchanged.
- Temporary report files have a random part in their names. In a container the
  process ID repeats from run to run, so files left by killed runs could take
  every name a new run tried, and after 32 of them `--output` failed with
  `could not create a temporary report`.
- A `.gitattributes` file gives text files LF line endings in every checkout,
  including a Windows clone with `core.autocrlf` set.
- JSON reports keep their fields and schema versions.

See the [alpha.14 release notes](docs/releases/v0.1.0-alpha.14.md) for the
upgrade notes and a loopback walkthrough of the verdict and a clean stop.

## 0.1.0-alpha.13 — Headers, file secrets and run IDs

- `get` and `post` send extra request headers and cookies, with or without
  `--rate`: `-H`/`--header 'Name: value'` (curl style), `--header-env
  NAME=ENV_VAR`, `-b`/`--cookie NAME=VALUE`, and `--cookie-env NAME=ENV_VAR`.
  Each is repeatable; cookies share one `Cookie` header. The `-env` forms read
  the value from an environment variable so credentials stay out of shell
  history. Values are never printed or saved: terminal summaries and JSON
  reports list only the header names (`request.header_names`,
  `direct.header_names`), and argument errors name the option and variable,
  never the value. An explicit `Content-Type` header replaces the `--json`
  default.
- `get` and `post` accept `--header-file NAME=PATH` and
  `--cookie-file NAME=PATH` to read a value from a file, such as a Docker
  secret. Every environment binding also accepts `NAME_FILE` naming a file
  when `NAME` is not set: `--header-env`, `--cookie-env`, suite `--auth-env`,
  and a workload's `headers_env`, `fixtures`, `body_env` and
  `idempotency_key_env`. Setting both is an error. Files are capped at 64 KiB
  and lose only trailing line breaks; errors never show the value or the path.
- Every run that produces a result ends with one line on stderr naming the
  result, the run ID and the start and end time in UTC:
  `Result: PASS | run run-… | started 2026-12-14 16:59:11 UTC | ended …`.
  Logs that keep earlier runs, such as a restarted container's, show which
  result is new. Request, profile, suite and capacity reports now carry
  `run_id` too; workload and `--rate` reports use the same ID.
- `--output` accepts `{run_id}` and `{time}` (the run's UTC start, such as
  `20261214T165911Z`) in the path, so one fixed command saves every run to its
  own file. Unknown `{name}` placeholders are refused before any request.
- Plan errors name the field and what it accepts. A refused workload or
  capacity plan used to report only a code such as
  `invalid_workload_structure`; it now adds the field's path and the accepted
  form, such as `phases[0].rates.load: expected a number of arrivals per second
  from 0 to 2000 with at most 6 decimal places …; found a negative number`.
  Every validation rule names its field and range. The code stays first, before
  a colon, so scripts can still match it. Values found in the plan are never
  repeated. See [Plan errors](docs/workloads.md#plan-errors).
- Rates below one per second. Workload phase rates and `--rate` accept up to 6
  decimal places: `0.25` offers one request every 4 seconds. Whole rates
  schedule exactly as before and stay integers in reports.
- Workload reports add `sequence_latency`, the p50, p95, p99 and maximum time
  of whole sequences, from the first step's start to the end of the last step
  that ran, and `sequence_series` with the same per sequence group and phase.
- The image has an empty `/work/reports` folder owned by its user, so a named
  volume mounted there is writable. [Docker](docs/docker.md#keep-a-check-you-can-rerun)
  adds a Compose example that keeps a rerunnable check, its reports in a
  volume, and its credential in a Compose secret.
- The 2,000 arrivals/second ceiling for workload groups and `--rate` is now
  checked with real requests: calibration tests send 2,000 requests/second for
  5 seconds to a loopback server through `workload run` and `--rate`, and
  require at least 99.9% of offers to start within the start-lag bounds. A
  test fails if the accepted ceiling rises above the rate these tests send.
  Before, only the scheduler with a stubbed HTTP call was checked at that rate.
- Report schema versions stay at 2 for workload reports and 1 for request,
  suite and capacity reports. The changes above add fields.

See the [alpha.13 release notes](docs/releases/v0.1.0-alpha.13.md) for the
upgrade notes and a loopback walkthrough of headers, file secrets and run IDs.

## 0.1.0-alpha.12 — Accurate load measurement

- `get`, `post`, and `target` accept `--rate PER_SEC` (1 to 2,000) with
  `--duration-secs` to start requests on a fixed schedule through the open-loop
  workload engine. Use it for latency work: closed-loop percentiles hide server
  stalls. A `--rate` run that lost offers only to this client's own scheduling
  is `inconclusive` and exits `3`, like a workload run.
- Separate generator limits from target failures. A workload run that lost
  offers only to `scheduler_late` now reports `verdict: inconclusive` and
  exits `3` instead of `1`, including catch-up refusals counted as
  `scheduler_late`. Its `passed` field stays `false`. Any target
  failure still reports `fail` and exits `1`. Scripts that test for exit
  code `1` exactly should also handle `3`.
- A capacity trial that lost offers only to `scheduler_late`, with no
  cancelled requests and every completed request passing, reports
  `verdict: inconclusive` and no longer stops the search. Those levels are
  listed in `generator_limited_levels`, and `first_failure` only records
  target failures. A capacity run exits `3` when generator losses left a
  sequence without a repeatedly passing level, and no sequence was
  interrupted, failed a confirmation, or failed a search trial before any
  level passed.
  `limit_is_lower_bound` marks a passing sequence whose reported level sits
  below a generator-limited level.
- Workload reports and capacity trials add `generator.limited` and
  `generator.scheduler_late_unsent`. Workload and capacity reports add a
  top-level `verdict`, which is `preview` when nothing was sent. See
  [Generator limits](docs/workloads.md#generator-limits-and-inconclusive-runs).
- Fix the open-loop scheduler dropping its own requests above roughly 100–200
  arrivals/second. `max_start_lag_ms` is now the only rule that skips an
  arrival for lateness: an arrival is no longer skipped because the next one
  is due, or because its phase or the arrival window ended, while it can still
  start within the allowance. A client pause now causes a catch-up burst of at
  most rate × allowance, shown in `start_lag`. Workload reports name this
  policy `catch_up_within_start_lag_allowance` in `measurement.late_policy`
  (was `skip_expired_no_catch_up`).
- After a generator pause, once the catch-up has started an offer more than
  5 ms late in a group, that group's slot or actor refusals are
  `unsent: scheduler_late` instead of `capacity` or `actor_busy` until no offer
  is overdue, because the burst took those slots. On-time refusals, and
  refusals when the group's slots were already full, keep their reasons.
  Consumers that interpret `scheduler_late` should check
  `measurement.late_policy`.
- Accept at most 2,000 arrivals/second per workload group, down from 10,000.
  Higher rates fail validation with `workload_rate_limit`. A real-time test
  checks that the scheduler, with the HTTP call replaced by a stub, starts
  every offer at that rate; it is not a target or generator capacity claim.
- A `max_start_lag_ms` of 0 is now rejected; the allowance is 1–60000 ms.
- Ctrl-C during the final drain no longer extends the drain deadline.
- `workload capacity` sustained trials and warmup run on the `workload run`
  scheduler instead of a separate copy, and any free client slot takes an
  arrival. Trial counts add `cancelled`, the started requests still running at
  the trial's drain bound (its HTTP timeout plus one second), with reason
  `drain_timeout`, and `started` is `completed + cancelled`. The plan budget
  now includes each trial's start-lag allowance and drain margin. Warmup and
  sustained trials follow the same lateness and catch-up rules as workloads;
  capacity reports have no `late_policy` field, so the tool version identifies
  the change.
- Count runs share one request budget across workers. A slow connection no
  longer strands its share of the requests while other workers sit idle.
  Workers no longer get equal shares, so a worker whose requests fail
  immediately (refused or reset connections) can use most of the budget, as in
  duration mode; a run with many transport errors may end early with few
  successful samples.
- Closed-loop direct reports (without `--rate`) print the exact maximum
  latency and a success-only latency line. JSON adds `latency.max_us` and a
  `success_latency` object. Runs with `--rate` print one latency line that
  includes failures.
- `post --json` now checks the body with the same bounded JSON parser as
  suites and contracts: at most 1 MiB, nesting at most 64 levels deep, a node
  limit, and no duplicate object keys. A body outside those limits is refused
  before any request is sent.
- Add a `Dockerfile` that builds the CLI from source into a small non-root
  image for Linux x86_64 or arm64, with `tini` as the entrypoint so Ctrl-C and
  `docker stop` interrupt a run. CI builds the image and runs
  `scripts/container-smoke.py` against it when its build files change. A
  maintainer-run workflow publishes the image for x86_64 and arm64 to
  `ghcr.io/givtaj/rusta-pitest`: `main` from the main branch, and a version
  and `latest` from a version tag, starting with this release. The image is a
  convenience, not a release artifact. See
  [Run rusta-pitest in Docker](docs/docker.md).
- Add real-time calibration tests that compare reported numbers with loopback
  fixture servers of known behaviour: at 1,000 offers/second at least 99.9% of
  offers must start, with start lag p95 within 10 ms; a fixed 20 ms server delay
  must be reported as 20 ms; and a one-second server stall must show in the
  reported maximum and, for open-loop runs, in p99. They run with `cargo test`
  on Linux and macOS.
- Update the locked `serde`, `serde_core` and `serde_derive` dependencies from
  1.0.229, which was yanked, to 1.0.230.
- Report schema versions stay at 2 for workload reports and 1 for request and
  capacity reports. The changes above add fields and counts, change the
  `late_policy` value, or change which unsent reason a refusal gets.

See the [alpha.12 release notes](docs/releases/v0.1.0-alpha.12.md) for the
upgrade notes and a loopback walkthrough of `--rate` and its verdicts.

## 0.1.0-alpha.11 — First Signal

- Select an actor and operation with `workload run --report-check ACTOR/OPERATION`.
  Workload JSON reports whether its field checks matched, mismatched, or never
  reached evaluation. Preview reports zero evaluations. Repeat the flag to
  include more pairs.
- The optional verdict uses workload report schema v2. Existing workloads
  keep their report shape and exit behavior when the flag is omitted. Workload
  budgets still determine the exit code when it is supplied.
- Update the locked `serde_json` dependency from 1.0.151 to 1.0.157.

Try the [First Signal preview and loopback check](docs/releases/v0.1.0-alpha.11.md).

## 0.1.0-alpha.10

- The wizard now requires `y` or `yes` at the final prompt for a custom POST.
  An empty answer cancels. Scripts that confirm a POST must send an affirmative
  answer followed by a newline.
- The final request confirmation shows the URL with credentials, query, and
  fragment removed. For a supplied JSON body it shows the byte count.
- Try a single HTTP status check with `rusta-pitest demo`. It serves
  `/health` on loopback for one request. Use `--expect-status` to try a
  mismatch and `--output` to save either verdict.

See the [alpha.10 release notes](docs/releases/v0.1.0-alpha.10.md) for the
demo exit codes and the wizard migration from alpha.9.

## 0.1.0-alpha.9 — 2026-11-28

- Bind private typed JSON values per actor during workload preflight. Use them
  in structured path segments, query values, and expected response fields.
  Preview checks declarations and references without loading private values.
- Compare expected JSON values and unordered scalar sets with `expect_fields`.
  A measured read with HTTP 200 and a valid response schema still fails with
  `response_field_mismatch` when the actor's expected tenant set differs.
- Preserve validated numeric spelling in URL fixtures and require exactly
  represented integers in numeric response expectations. Use JSON strings for
  identifiers that are fractional or outside the supported integer range.
- Exercise per-actor bindings, a credential swap, the schema-only control, and
  redaction in the release-binary smoke suite.

See the [alpha.9 release notes](docs/releases/v0.1.0-alpha.9.md) for compatibility
and the [workload guide](docs/workloads.md#private-actor-fixtures) for a loopback
example.

## 0.1.0-alpha.8 — 2026-11-25

- Add `workload capacity` to find a repeatedly passing request rate and burst
  size for one actor and one GET or HEAD operation. Preview the plan without
  sending traffic. Execution requires an explicit base URL and operation.
- Exclude warmup, stop each search independently at its first failure or
  configured ceiling, and repeat the last passing level twice. Plans can
  require a maximum p95 latency for successful reads.
- Report status counts, unsent reasons, peak client requests in flight, and
  successful reads per second through drain. Separate successful-read latency
  from latency across all attempts so fast errors are visible.
- Update the locked `url` dependency to 2.5.9 and `form_urlencoded` to 1.2.3.

See the [alpha.8 release notes](docs/releases/v0.1.0-alpha.8.md) for the
report format and a bounded loopback example.

## 0.1.0-alpha.7 — 2026-11-18

- Reject unknown `--fixture` names during OpenAPI suite preflight, before any
  request can use a generated value in place of the intended fixture.
- Check string response headers literally, including quotes and backslashes.
- Save the full `--output` report and preserve the runner's exit status when a
  reader such as `head` closes stdout early.
- Stop the workload throughput timer when the drain finishes. Final accounting,
  threshold evaluation, and report generation no longer reduce the reported
  completion rate.
- Recheck the phase deadline before starting a new arrival. Count expired
  arrivals as unsent with reason `scheduler_late`.
- Use the bundled `examples/widgets.openapi.yaml` in the README quickstart and
  create a fresh output directory on each run.

See the [alpha.7 release notes](docs/releases/v0.1.0-alpha.7.md) for examples
and guidance on comparing results with earlier versions.

## 0.1.0-alpha.6 — 2026-11-17

- Add bounded, ordered literal query pairs to authored workloads, preserving
  repeated names and empty values with exact UTF-8 percent encoding.
- Reject malformed or oversized queries before setup or measured traffic and
  omit query names/values from reports and diagnostics. Existing plans and
  workload/report versions remain unchanged.
- Bind declared OpenAPI cookie security schemes privately through `--auth-env`,
  preserving selected GET/HEAD execution and security alternatives/combinations.
- Validate cookie names and opaque values before traffic, reject conflicting
  cookie bindings, and serialize combined cookies deterministically.
- Cover isolated synthetic users, denied positive cases, preview without secret
  resolution, and credential redaction in regressions and release-binary smokes.
- Update the locked `quinn-udp` dependency to 0.5.16, addressing
  RUSTSEC-2026-0538 found by the fresh release audit.

See [release notes](docs/releases/v0.1.0-alpha.6.md) for compatibility and
the static authentication and query boundaries.

## 0.1.0-alpha.5 — 2026-10-29

- Bound decoded string and object-key bytes during JSON/YAML parsing, including
  YAML alias expansion, using the configured input budget.
- Reject schemas whose expanded reference traversal exceeds the supported
  complexity budget before compilation or request execution, while retaining
  productive recursion and reference sibling constraints.
- Check recursion on every expanded reference path so reusing a cached schema
  cannot admit a cycle that stays on the same instance value.

See [release notes](docs/releases/v0.1.0-alpha.5.md) for compatibility and
remaining resource-limit boundaries.

## 0.1.0-alpha.4 — 2026-10-28

- Add reviewed workload JSON plans with runtime actor cookie/custom-header
  bindings, static secret snapshots, bounded binary/environment bodies,
  positive and expected-denial checks, and optional JSON response schemas.
- Add deterministic request mixes, fixed-arrival scheduling, phases, reserved
  group capacity, bounded drain/cancellation, explicit setup outside measurement,
  and explicit write/sequence/replay opt-in with immutable body/key reuse.
- Add schema-v2 workload reports with lifecycle accounting, scoped latency/error
  thresholds, per-request/group/phase metrics, and bounded correlation evidence.
- Allow bounded OpenAPI contract/suite byte-limit overrides while preserving
  parser/schema structural bounds and existing benchmark/suite semantics.
- Encode simple-style path fixture reserved characters as data instead of
  leaving semicolon/comma literal in the target path.
- Cancel wizard prompts on incomplete lines ending at EOF, including whitespace
  or partial affirmative confirmation, without starting requests.
- Preserve completed request outcomes when the final drain expires rather than
  misclassifying already finished tasks as cancelled.
- Harden temporary test-fixture creation with exclusive opens and private
  permissions, preserving pre-existing files and refusing symlinks.

See [release notes](docs/releases/v0.1.0-alpha.4.md) and
[workloads](docs/workloads.md) for supported scope and limitations.

## 0.1.0-alpha.3 — 2026-10-26

- Generate deterministic, reviewable suites from raw OpenAPI 3.1 JSON/YAML at
  an HTTP(S) URL or local filesystem path, with bounded parsing and internal
  references.
- Preview without API traffic, then explicitly execute selected GET/HEAD cases
  with fixture bindings, environment authentication, status/media/header/schema
  checks, request budgets, rate pacing, and full-response timeouts.
- Keep writes and unsupported semantics visibly blocked; preserve existing
  benchmark commands and report formats.
- Add acceptance coverage for authentication alternatives and combinations,
  request limits, rate pacing, timeout and response-size failures, and new
  OpenAPI smoke checks for built and extracted release binaries.
- Include the new locked dependencies in generated third-party notices.

See [release notes](docs/releases/v0.1.0-alpha.3.md) and
[OpenAPI suites](docs/openapi-suites.md) for supported scope and limitations.

## 0.1.0-alpha.2 — 2026-10-26

First public alpha of the Rust HTTP API test and benchmark CLI.

- Send GET and POST requests, including a repeated JSON body.
- Run request-count or duration workloads with concurrency, full-response
  timeouts, and exact expected-status checks.
- Use a guided wizard, optional Roots targets, and SleepAPI profiles with
  response contract validation.
- Report success, unexpected statuses, timeouts, transport/body failures,
  throughput, and approximate p50/p95/p99 latency.
- Save versioned JSON reports with build provenance and existing-file protection.
- Ship Linux x86_64 and macOS arm64 archives with checksums and generated
  third-party license notices.
- Provide a standalone localhost quickstart, contribution instructions, and
  private vulnerability reporting.
- Enforce formatting, strict Clippy, regression tests, release-binary smoke
  checks, dependency audits, and artifact verification before publication.

See [release notes](docs/releases/v0.1.0-alpha.2.md) for supported scope and
limitations. No throughput or target-service capacity guarantee is implied.
