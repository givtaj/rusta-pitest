# JSON benchmark reports, schema version 1

Check both `schema_version` and `kind` when consuming reports. This document
describes `kind: request` and `kind: profile`. OpenAPI suite reports use
`kind: suite` and a separate preview/execution shape described in
[OpenAPI suites](openapi-suites.md#reports-and-editable-suites).
The authored workload runner, introduced in alpha.4, uses `schema_version: 2` and
`kind: workload`; see [its report definitions](workloads.md#reports-and-thresholds).
Do not parse its lifecycle counters as the version-1 benchmark metrics below.
Capacity sweeps use schema version 1 with `kind: workload_capacity`. See the
[capacity report fields](workloads.md#capacity-sweeps).

Use `--output FILE` before or after a command to save one JSON document while
keeping the normal terminal output. It works with `get`, `post`, `target`,
`profile sleepapi`, `demo`, and wizard runs (the wizard's demo choice runs
without a confirmation).

```sh
cargo run --locked --release -- get http://127.0.0.1:4301/api/hello \
  --requests 100 --concurrency 4 --expect-status 200 --output hello.json
cargo run --locked --release -- profile sleepapi --scenario delayed_failure \
  --requests 1 --output expected-503.json
```

The second example can pass: `succeeded` means a completed response matched the
expectation, including an explicitly expected error status. With SleepAPI
`--validate-contract`, status matches are independent of contract failures;
`passed` also requires zero contract failures. Client timeouts
remain failures. A report is saved for failed benchmarks as well as passing ones;
the existing benchmark exit codes remain unchanged. Failure to save exits `1`.

## Document fields

| Field | Meaning |
| --- | --- |
| `schema_version` | Integer `1`; consumers should check this before parsing |
| `run_id` | This run's ID, as in the final `Result:` line on stderr and the `{run_id}` filename placeholder |
| `runner` | Build identity described below |
| `kind` | `request` or `profile` |
| `profile` | `null` for direct/target requests; SleepAPI name, scenario (or `null`), resolved `delay_ms` and `status_code` otherwise |
| `passed` | True only if every run passed |
| `measurement` | HTTP protocol, closed-loop load model, no warmup, full-body/failure latency scope, and disabled retries, redirects, and environment proxies |
| `runs` | One entry for a direct/target request; four ordered entries for SleepAPI |

Each `runs` entry contains `route` (`null` for direct/target requests), `passed`,
`report`, and `error`. Ordinarily `error` is `null`. A runner setup/internal error
has `report: null`, `passed: false`, and `error: "runner_error"`; its diagnostic is
on stderr, without copying potentially sensitive error text into the artifact.
Other profile endpoints still run. HTTP failures, body failures, and timeouts
are ordinary measured outcomes with a non-null report.

## Per-run report fields

- `request`: HTTP `method`, sanitized `url`, `query_redacted`, `body_bytes`,
  and `header_names`. User information, all query parameters, and fragments are
  omitted from saved URLs. Bodies are not stored. `header_names` lists, sorted
  and lowercase, the headers added with `-H`, `--header-env`, `--header-file`,
  `--cookie`, `--cookie-env` or `--cookie-file` (cookies appear as `cookie`);
  their values are never stored. Keep any inputs needed to reproduce the request
  separately; this artifact is not a replay file. URL paths remain visible.
- `workload`: `mode` (`requests` or `duration`), configured `requests` or
  `duration_secs` (the other is `null`), `requested_concurrency`,
  `effective_concurrency`, `timeout_ms`, and `expect_status`.
  A null expectation means any 2xx response; catalogue defaults are resolved
  into their exact status. Count runs cap effective concurrency at request count.
- `started_at_unix_ms` / `finished_at_unix_ms`: UTC wall-clock timestamps in
  milliseconds since the Unix epoch. Elapsed timing uses a monotonic clock;
  use `metrics.elapsed_secs` for timing, not timestamp subtraction.
- `metrics`: the fields below. Values come directly from the runner, without
  parsing or rounding the terminal report.

| Metric | Meaning / unit |
| --- | --- |
| `attempted` | Number of measured attempts |
| `succeeded` | Complete responses matching the status expectation |
| `unexpected_status` | Complete responses not matching the expectation |
| `timeouts` | Requests that timed out, including while reading the body |
| `transport_errors` | Other request/body failures |
| `complete_responses` | `succeeded + unexpected_status` |
| `status_counts` | Object mapping HTTP status strings to counts; excludes incomplete bodies |
| `elapsed_secs` | Floating-point seconds, including finishing in-flight requests and runner overhead |
| `complete_responses_per_sec` | `complete_responses / elapsed_secs` |
| `successful_responses_per_sec` | `succeeded / elapsed_secs` |
| `latency.samples` | One sample per attempted request |
| `latency.p50_us`, `p95_us`, `p99_us` | Integer microseconds from the HDR histogram; approximate quantiles across all attempts, including failures, never above `max_us` |
| `latency.max_us` | Exact maximum attempt latency in integer microseconds |
| `success_latency` | Same fields as `latency`, for responses that met the status expectation only; the quantiles and maximum are `null` when nothing succeeded |

Accounting identities:

```text
attempted = succeeded + unexpected_status + timeouts + transport_errors
attempted = latency.samples
succeeded = success_latency.samples
complete_responses = sum(status_counts.values())
```

## Build identity

`runner` includes `name`, package `version`, `git_revision`, `source_dirty`,
`rustc_version`, `target`, and `build_profile` (`debug` or `release`). Values are
captured when compiling, not by inspecting the checkout when the binary runs.
Git fields are `null` when Git metadata is unavailable. `source_dirty` covers
`Cargo.toml`, `Cargo.lock`, `build.rs`, and `src`; documentation/test edits alone
do not mark the executable's source dirty. A dirty flag does not identify the
exact changes: commit source before collecting a reproducible baseline.
This metadata describes the runner, not the server being measured.

## File behavior

The destination must be a new filename in an existing writable directory.
`{run_id}` and `{time}` in the path are replaced before the file is prepared:
`{time}` with the run's start in UTC as `20261214T165911Z`, and `{run_id}` with
the run ID the report carries. Any other `{name}` is refused with exit `2`, and
braces that do not enclose a name stay as written. With a placeholder, one
fixed command, such as a Compose service's, saves every run to its own file.
Preparation fails before sending requests for an existing destination or an
unavailable parent. The completed report is published atomically without
replacing a file that appeared during the run. This uses a temporary file and
hard link in the same directory; the destination filesystem must support hard
links. A failure during final writing/publication exits `1` and leaves existing
files intact; the terminal report remains available.

`doctor --output FILE` checks the name and the folder's permissions without
creating a file, and saves no JSON. It does not check free space or hard links.

When you use `--output`, piping stdout to `head` still saves the full report.
The runner finishes the requested operations and returns their usual pass/fail
status even if the pipe reader exits early.

Cancelled wizard runs create no files. `--output` with `catalogue` or
`profile --dry-run` is rejected with exit `2` because neither produces measured
results. An interrupted profile process, or direct run without `--rate`, does not
publish a completed report and may leave a `.rusta-pitest-*.tmp` file in the
destination directory. The workload runner, which also runs `--rate`, handles
Ctrl-C and SIGTERM with a bounded drain and can publish an explicitly
interrupted report; other signals and abrupt termination can still prevent
publication. Its bounded evidence capture reports dropped records separately
from aggregate counts and never claims a complete run after interruption.

## Optional SleepAPI contract results

`profile sleepapi --validate-contract` adds `contract_validation` to each
non-null per-run report. This is an additive version-1 field, omitted when
validation is disabled. It contains `scope: "all_completed_responses"`,
`body_limit_bytes: 65536`, and counts `checked`, `passed`, `failed`, plus a
`failures` object mapping reason names to counts. `checked = passed + failed`;
reason counts can sum above `failed` when a response violates several fields.
Incomplete responses are not checked; they remain timeout/transport failures.

Contract counts are separate from HTTP metrics and do not change the existing
request accounting identities. A response can increment `metrics.succeeded`
while failing its contract and setting its run/document `passed` to false.
Raw bodies are never saved. See [contract validation](sleepapi-profile.md#explicit-contract-validation)
for asserted fields, retained-body limits, and timing scope.

## Fixed-rate direct runs

`get`, `post`, and `target` with `--rate` save a workload report (`"kind": "workload"`,
see [workloads](workloads.md)) instead of a request report. Its extra `direct`
object records the `method`, the redacted `url`, `query_redacted`, `body_bytes`,
`header_names` (names only, as above), `rate_per_sec`, `duration_secs`,
`max_in_flight`, `timeout_ms`, and `expect_status`.

The terminal summary prints one latency line over all completed attempts,
failures included, with no success-only line or status-code counts; per-request
status codes are in the report's bounded evidence records. The report's
`p50_ms`, `p95_ms`, and `p99_ms` are histogram bucket values and can exceed
`max_ms` by up to one bucket (about 0.1%); the terminal summary clamps them to
the maximum.

Ctrl-C or SIGTERM during a `--rate` run drains in-flight requests, still prints
a summary, and saves a report marked `interrupted: true`, which never passes.
SIGHUP ends the run at once with no summary and no report, and can leave a
`.rusta-pitest-*.tmp` file in the destination directory.
