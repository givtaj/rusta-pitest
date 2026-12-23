# rusta-pitest

[Website](https://rusta-pitest.givtaj.workers.dev/) · [Case study](https://givtaj.github.io/projects/rusta-pitest/)

Use rusta-pitest to check the status of an HTTP endpoint, validate responses
against an OpenAPI contract, or measure latency under load. Each run can save
a versioned JSON report.

Start with the [local HTTP demo](#try-one-http-check). To measure latency
without hiding server stalls, try a [fixed-rate run](#fixed-rate-runs-for-latency-work)
with the [fixed-rate walkthrough](docs/releases/v0.1.0-alpha.12.md). To check
an API that needs a token or a session cookie, follow the
[alpha.13 walkthrough](docs/releases/v0.1.0-alpha.13.md). To see
whether a specific actor received its expected response fields, try the
[First Signal walkthrough](docs/releases/v0.1.0-alpha.11.md).
Find other commands in [Choose an API check](docs/README.md).

## Try one HTTP check

From an extracted [alpha.10 or later archive](#install-the-alpha), run `./rusta-pitest demo`.
From this source checkout with Rust installed, run the following command.

```sh
cargo run --locked -- demo
```

The demo starts a temporary server on loopback, sends one `GET /health`, and
closes the server. The first result line shows what the runner checked.

```text
PASS — GET /health returned 200 (expected 200)
```

Change the expected status to see a failed check.

```sh
cargo run --locked -- demo --expect-status 204
```

The server still returns 200. The CLI prints
`FAIL — GET /health returned 200 (expected 204)` and exits with code `1`.
Use `--output FILE` with either command to save the result to a new file.
Then [check your own endpoint](#check-your-own-api) with the same status assertion.

With Docker instead of a download or Rust, run the same demo from the
published image for Linux x86_64 and arm64.
[Run rusta-pitest in Docker](docs/docker.md) covers reaching your own service,
saving reports and building the image yourself.

```sh
docker run --rm ghcr.io/givtaj/rusta-pitest:main demo
```

## Preview a workload

From the extracted [binary archive](#install-the-alpha), open the folder
containing `rusta-pitest` and `examples/`. Preview the [bundled plan](examples/workload.json).

```sh
./rusta-pitest workload run examples/workload.json
```

From a source checkout with Rust installed, run
`cargo run --locked -- workload run examples/workload.json`.

The JSON preview includes these fields.

```json
{
  "executed": false,
  "mode": "preview",
  "passed": null,
  "planned_requests": 32,
  "setup_steps": 1
}
```

The plan has one setup step followed by 32 requests across two measured phases.
The preview sends no HTTP requests and reads no credentials. The `null` value
for `passed` means the runner has not tested the API yet.

To execute all 32 requests against a local fixture, follow the
[workload walkthrough](docs/workloads.md#try-a-synthetic-local-workload).

## Install the alpha

From [GitHub Releases](https://github.com/givtaj/rusta-pitest/releases),
download `SHA256SUMS` and the archive for your platform from the same release.
Choose `v0.1.0-alpha.13` when its archives are listed. Until then, use the
[published alpha.12](https://github.com/givtaj/rusta-pitest/releases/tag/v0.1.0-alpha.12),
which has `--rate` and the `inconclusive` verdict but not headers, cookies,
file secrets or the `Result:` line, or build from this source checkout. The
Linux x86_64 binary requires Ubuntu 24.04 or a compatible glibc environment.
The macOS binary targets Apple silicon. CLI options and JSON report schemas may
change in later alpha versions.

Compute the digest with the command for your platform. If you downloaded
alpha.12, substitute `alpha.12` in the archive filename.

```sh
# macOS arm64
shasum -a 256 rusta-pitest-v0.1.0-alpha.13-aarch64-apple-darwin.tar.gz
# Linux x86_64
sha256sum rusta-pitest-v0.1.0-alpha.13-x86_64-unknown-linux-gnu.tar.gz
```

Compare the complete digest and filename with the matching line in
`SHA256SUMS`. Extract the archive, enter the extracted folder, and run
`./rusta-pitest --version` and `./rusta-pitest --help`. To run it from any
directory, place the executable on your `PATH`. macOS binaries are not signed or notarized.
Each binary archive includes its third-party license notices.

Once the version tag is available, you can also install from source using a
current stable Rust toolchain.

```sh
cargo install --locked --git https://github.com/givtaj/rusta-pitest.git \
  --tag v0.1.0-alpha.13 rusta-pitest
rusta-pitest --version
```

This alpha is distributed through GitHub; no crates.io publication is required.
The repository development examples below use `cargo run --release -- ...`;
after installation, use `rusta-pitest ...` with the same arguments.

See the [alpha.13 release notes](docs/releases/v0.1.0-alpha.13.md),
[release thresholds](docs/release-policy.md), and [changelog](CHANGELOG.md).
The release thresholds govern release quality. Authored workloads additionally
provide per-run latency and failure thresholds; direct benchmarks and generated
suites retain their existing pass/fail semantics.
Release checks include `cargo-audit` 0.22.2 with `cargo audit --deny warnings`;
known vulnerabilities and denied warnings block publication. Final validation
and artifact evidence are recorded in the published GitHub release.

## Check your own API

From the extracted archive folder, substitute a GET endpoint on your service
and the HTTP status you expect. If you installed the CLI on your `PATH`, use
`rusta-pitest` in place of `./rusta-pitest`.

```sh
API_URL='http://127.0.0.1:8000/health'
./rusta-pitest get "$API_URL" --expect-status 200
```

From the source checkout, use
`cargo run --locked -- get "$API_URL" --expect-status 200` with the same URL.

The CLI exits with code `0` when the response matches. To try a check with a
temporary server, follow the local example below.

### APIs that need a token or a session cookie

`get` and `post` send extra headers and cookies. Keep secrets in environment
variables, so they stay out of your shell history:

```sh
export API_TOKEN='paste-the-token-value-here'
./rusta-pitest get "$API_URL" --cookie-env token=API_TOKEN --expect-status 200
```

`--cookie-env token=API_TOKEN` sends `Cookie: token=<value of API_TOKEN>`; the
variable holds only the value. Use `--header-env 'Authorization=API_AUTH'` for a
header (the variable holds the whole value, such as `Bearer abc123`). For values
that are not secret, `-H 'X-Tenant: acme'` and `--cookie theme=dark` take the
value directly, curl style. Header and cookie values are never printed or saved
in reports; the summary and JSON report list only the header names that were sent.

### Find what is wrong with your setup

Give `doctor` the URL, the header and cookie options and the `--output` of the
command you want to run. It is newer than alpha.13; until the next release, run
it from the source checkout.

```sh
cargo run --locked -- doctor "$API_URL" --cookie-env token=API_TOKEN --output check.json
```

It prints one line per check, with what to do about each problem:

```text
PASS — HTTP client: starts
PASS — Report file: the name is free and its folder is writable
FAIL — Headers and cookies: --cookie-env token: environment variable API_TOKEN is not set or is not UTF-8, and API_TOKEN_FILE does not name a file. Correct the option, or the variable or file it names.
PASS — Target: http://127.0.0.1:8000 answered one GET with status 200
```

`doctor` saves no report and changes no file or setting. It sends one GET to the
URL you give it, without your headers and cookies, and any HTTP status counts as
an answer. Without a URL it sends nothing. A check you gave nothing for shows
`SKIP`. No line shows a header or cookie value, a file's path, or more of the
URL than its scheme, host and port. The exit code is `1` when a check fails and
`0` when none does.

To check a workload plan or a suite file, preview it instead.

### Try it locally

Start a temporary HTTP server in an empty directory, bound to loopback only:

```sh
demo_dir=$(mktemp -d)
python3 -m http.server 8000 --bind 127.0.0.1 --directory "$demo_dir"
```

Keep that terminal open. In another terminal in the extracted archive folder,
send a single request and then a small benchmark.

```sh
./rusta-pitest get http://127.0.0.1:8000/ --expect-status 200
./rusta-pitest get http://127.0.0.1:8000/ --requests 20 --concurrency 2 \
  --expect-status 200 --output local-demo.json
```

Both commands should exit `0`; the second saves a new JSON report. Use a new
output filename on repeat runs because existing reports are never overwritten.
Press Ctrl-C in the server terminal when finished. This server is a convenient
functional fixture, not a performance baseline. The examples require Python 3;
the runner itself does not.

## OpenAPI contract suites

From the extracted archive folder, generate a suite from the bundled
[widgets example](examples/widgets.openapi.yaml) and preview its two operations
without sending API requests.

```sh
suite_dir=$(mktemp -d)
./rusta-pitest openapi generate examples/widgets.openapi.yaml --out "$suite_dir/widgets.suite.json"
./rusta-pitest suite run "$suite_dir/widgets.suite.json"
```

Execution requires `--execute`, an explicit `--base-url`, and selected
`--operation` IDs. The initial runner permits GET/HEAD only, with fixture IDs
and bearer/header API-key or cookie credentials bound at runtime. Writes and
unsupported semantics remain visibly blocked. See [OpenAPI suites](docs/openapi-suites.md)
for supported OpenAPI 3.1 inputs, execution, and coverage reports.

From alpha.6, suites also bind declared cookie security schemes
through `--auth-env session=TEST_SESSION_VALUE`. The environment variable holds
only the cookie value; the contract supplies its name. Preview does not read
credentials. See [private cookie bindings](docs/openapi-suites.md#private-cookie-bindings)
for validation rules and the unchanged GET/HEAD scope. Earlier releases do not
include this capability.

## Authored workloads

Introduced in `v0.1.0-alpha.4`, `workload run` supports isolated actor
cookie/custom-header bindings, fixed-arrival request mixes, measured phases,
reserved group capacity, explicit request sequences and opted-in writes/replay.
It records offered, started, completed,
failed, cancelled and unsent requests, scoped thresholds, per-route latency,
and bounded timing evidence. There is no request queue, automatic retry, or
automatic authentication renewal. Execution requires `--execute`, an explicit
`--base-url`, every referenced `--operation`, and `--allow-writes` for writes.
From alpha.12, a run that lost offers only to this client's own scheduling is
`inconclusive` and exits `3` instead of `1`; see
[generator limits](docs/workloads.md#generator-limits-and-inconclusive-runs).
See [workloads](docs/workloads.md) for a runnable localhost fixture, the complete
plan, credential handling, sequence semantics, limits, and schema-v2 reports.

The experimental [capacity sweep](docs/workloads.md#capacity-sweeps) previews a
separate read-only plan with warmup, sustained rates, and synchronized bursts.

From alpha.6, authored requests can also supply ordered `query` name/value
pairs, including repeated names, empty values, and Unicode. Literal values use
bounded percent encoding without environment interpolation or automatic
pagination. Earlier releases reject the query field. See
[structured query parameters](docs/workloads.md#structured-query-parameters)
and the [complete synthetic example](examples/workload-query.json).

From alpha.9, [private actor fixtures](docs/workloads.md#private-actor-fixtures)
bind typed JSON from each actor's environment. The workload guide includes a
loopback example that checks tenant membership with two synthetic credentials.

From alpha.4, OpenAPI commands also accept bounded larger inputs:
`openapi generate --max-input-bytes` defaults to 1 MiB, its
`--max-suite-bytes` defaults to 4 MiB, and `suite run --max-input-bytes`
defaults to 4 MiB. Each accepts 1–67108864 bytes; structural bounds still apply.
See [OpenAPI input limits](docs/openapi-suites.md#generate-and-review).

## Guided mode

From this repository, open the wizard:

```sh
cargo run --release
```

Choose **0 — Demo** (the default; it needs nothing else running),
**1 — Roots greeting**, **2 — Roots database health**, **3 — Custom GET**,
**4 — Custom POST**, **5 — Roots catalogue**, or **6 — SleepAPI benchmark profile**.
The Roots catalogue lets you select a target by number (1–9) or ID, then choose
its base origin. Custom requests ask for a URL and optional one-line JSON body.
The SleepAPI profile compares all four waiting endpoints with the same scenario.
The demo runs at once. Choices 1 to 6 then offer one request or a benchmark by
request count or duration, followed by timeout, expected status and a final
review.

In alpha.10, the final review omits URL credentials, the query
string, and the fragment. It shows the byte count of a supplied JSON body.
For a custom POST, enter `y` or `yes` to send it. Pressing Enter cancels
before the runner sends a request or writes a report.

The published alpha.9 binary displays the full URL and supplied JSON body in
the final review. Enter confirms a custom POST in that version. Type `n` at
the review to cancel. In both versions, typing `q` at any prompt or closing
input also cancels.

The Roots shortcuts use `http://127.0.0.1:4301`. Use the catalogue's base-origin
prompt or a custom URL for a different host or port. You can also open the wizard
explicitly with
`cargo run --release -- wizard`.

## Roots catalogue

List the nine built-in GET targets without sending any requests:

```sh
cargo run --release -- catalogue
```

`catalog` is an alias. Run a target with its exact expected-status default:

```sh
cargo run --release -- target roots-health
cargo run --release -- target roots-strains-signed-out
cargo run --release -- target roots-calendar-signed-out \
  --base-url http://127.0.0.1:5301
```

The catalogue covers greeting, database health, OpenAPI, Swagger, and signed-out
checks for sessions, customer profiles, strains, journal history and the calendar.
The signed-out targets expect **401** and check access protection; they do not
measure successful authenticated reads. All presets send GET requests without
cookies or CSRF headers. See the [Roots catalogue](docs/roots-catalogue.md) for
IDs, paths, source evidence and future authenticated cases.

These presets describe the requests sent by this runner; confirm that your
running service exposes the same routes. They do not establish successful
authenticated access or the health of an unrelated deployment.

## SleepAPI benchmark profile

Run the same workload against all four SleepAPI waiting endpoints, in sequence:

```sh
# Preview the four requests and workload; sends no traffic.
cargo run --release -- profile sleepapi --dry-run

# 100 requests per endpoint, concurrency 4, 400 ms delay, expected HTTP 200.
cargo run --release -- profile sleepapi

# Same seven named scenarios as SleepAPI; this one expects HTTP 503.
cargo run --release -- profile sleepapi --scenario delayed_failure

# A 30-second request window for EACH endpoint (at least 120 seconds total).
cargo run --release -- profile sleepapi --scenario slow_provider \
  --duration-secs 30 --concurrency 8
```

| Endpoint | Waiting mechanism |
| --- | --- |
| `POST /sleep/tokio` | Timer awaited in the request task |
| `POST /sleep/tokio-spawn` | Timer in a spawned task, then joined |
| `POST /sleep/thread` | Thread sleep in the blocking pool |
| `POST /sleep/park` | Thread parking in the blocking pool |

Use wizard option **6** for a guided setup and review. Each endpoint gets its own
latency/throughput report, followed by a four-endpoint pass/fail summary. The
profile continues after an endpoint fails and exits with `1` if any endpoint
fails. A passing failure scenario means the expected error status was received.

| Profile option | Default | Meaning |
| --- | --- | --- |
| `--base-url` | `http://127.0.0.1:3000` | SleepAPI origin, with no path or credentials |
| `--requests`, `-n` | `100` | Requests **per endpoint**, 400 total by default |
| `--duration-secs` | None | Request window **per endpoint**; conflicts with explicit `--requests` |
| `--concurrency`, `-c` | `4` | Concurrent requests within the current endpoint |
| `--timeout-ms` | `5000` | Full-response client timeout; timeouts count as failures |
| `--scenario` | None | Named preset applied to all four endpoints |
| `--delay-ms` | `400`, or scenario delay | Override the server wait, including zero |
| `--status-code` | `200` | Custom server response status; conflicts with `--scenario` |
| `--expect-status` | Scenario/custom status | Override the exact HTTP status required for a pass |
| `--validate-contract` | Off | Assert JSON simulation fields and Retry-After on every completed response |
| `--dry-run` | Off | Print the workload and URLs without connecting |

See [SleepAPI profile details](docs/sleepapi-profile.md) for all seven scenarios,
timeout experiments, capacity limits, and running across the Mac/Linux boundary.
SleepAPI must already be running; this command does not launch it.

## Direct commands

From this repository, check the local demo server:

```sh
cargo run --release -- get http://127.0.0.1:8000/
```

Repeat it with four concurrent workers:

```sh
cargo run --release -- get http://127.0.0.1:8000/ \
  --requests 100 --concurrency 4 --expect-status 200
```

Run a ten-second request window at concurrency two:

```sh
cargo run --release -- get http://127.0.0.1:8000/ \
  --duration-secs 10 --concurrency 2 --expect-status 200
```

In the wizard, choose **3 — Custom GET**, enter the local URL, then select a
request-count or duration workload and review the final settings before running.

For an API that provides a POST endpoint:

```sh
cargo run --release -- post http://127.0.0.1:3000/echo \
  --json '{"message":"hello"}' --requests 10 --concurrency 2
```

The echo URL is an example requiring a server that accepts POST; Python's simple
HTTP server does not provide it. POST behavior is verified by a local server in
the integration tests. Omitting `--json` sends an empty POST; providing it
validates the JSON before sending and sets `Content-Type: application/json`,
unless a `-H 'Content-Type: …'` header replaces it. Each repetition sends the
same body again.

For an API that authenticates with a token in a cookie, export the token and
name the variable, with or without `--rate`:

```sh
export API_TOKEN='paste-the-token-value-here'
cargo run --release -- get https://api.example.test/v1/orders \
  --cookie-env token=API_TOKEN --rate 50 --duration-secs 30
```

`get` and `post` accept these header options, each repeatable:

| Option | Example | Sends |
| --- | --- | --- |
| `--header`, `-H` | `-H 'X-Tenant: acme'` | The header as written, curl style |
| `--header-env` | `--header-env 'Authorization=API_AUTH'` | The header with the variable's whole value |
| `--cookie`, `-b` | `-b theme=dark` | A cookie with this value |
| `--cookie-env` | `--cookie-env token=API_TOKEN` | A cookie whose value is the variable's value |
| `--header-file` | `--header-file 'Authorization=/run/secrets/api_auth'` | The header with the file's contents |
| `--cookie-file` | `--cookie-file token=/run/secrets/api_token` | A cookie whose value is the file's contents |

The file forms suit Docker secrets, which keep values out of container
settings, where environment variables are visible. A file is read once before
any request, at most 64 KiB, with trailing line breaks removed. Every
environment binding also follows the Docker secrets convention: when
`API_TOKEN` is not set, `API_TOKEN_FILE` may name a file holding the value.
That works for `--header-env`, `--cookie-env`, suite `--auth-env`, and a
workload's `headers_env`, `fixtures`, `body_env` and `idempotency_key_env`.
Setting both `API_TOKEN` and `API_TOKEN_FILE` is an error.

All cookies share one `Cookie` header, ordered by name; a `-H 'Cookie: …'`
header cannot be combined with `--cookie`, `--cookie-env` or `--cookie-file`. A header name can
be given only once. The runner refuses headers it manages itself (`Host`,
`Content-Length`, `Transfer-Encoding`, `Connection`, `Proxy-Authorization`,
`TE`, `Upgrade` and similar) and `Set-Cookie`. Values must be printable ASCII;
cookie values follow the unquoted RFC 6265 grammar (no spaces, quotes, commas,
semicolons or backslashes). There are at most 64 headers and 8192 bytes per
value. Errors name the option and variable, never the value or a file's path,
and exit `2` before any request is sent. Values typed with `-H` or `--cookie` stay in your
shell history; prefer the `-env` forms for credentials. There is no login
step, cookie jar or token refresh: `Set-Cookie` responses are ignored.
OpenAPI suites bind declared security schemes with `--auth-env`, and workload
plans bind per-actor headers and cookies with `headers_env`.

## Options

`get`, `post`, and `target` share these run options:

| Option | Default | Meaning |
| --- | --- | --- |
| `--requests`, `-n` | `1` | Total requests when no duration is given |
| `--duration-secs` | None | Seconds to keep starting requests; conflicts with explicit `--requests` |
| `--concurrency`, `-c` | `1` | Maximum simultaneous requests; capped at request count only in count mode. With `--rate`, the number of request slots (default and maximum 128) |
| `--rate` | None | Start requests at this fixed rate per second (open loop), above 0 and up to 2,000, such as `20` or `0.5`; requires `--duration-secs`. See [fixed-rate runs](#fixed-rate-runs-for-latency-work) |
| `--timeout-ms` | `5000` | Timeout through the full response body |
| `--expect-status` | Any 2xx for `get`/`post`; preset status for `target` | Require an exact HTTP status; an explicit value overrides a preset |

Only `post` accepts `--json`. `get` and `post` also accept the
[header and cookie options](#direct-commands). `target` also accepts `--base-url`, defaulting to
`http://127.0.0.1:4301`; supply an HTTP/HTTPS origin with no path, query, fragment
or credentials. Use `--help`, `get --help`, `post --help`, or `target --help` for
the command reference.

Exit codes: `0` when every request meets its status and enabled contract checks,
a profile dry run completes, `doctor` finds no problem, or the wizard is
cancelled; `1` for failed checks, including those of `doctor`, or runner/report
errors; `2` for invalid command-line arguments; `3` for a `--rate` run that is
`inconclusive` because only this client's scheduling lost offers. Workload and
capacity runs use the same `3`. Generic requests check status codes. SleepAPI
profiles can additionally assert response contents with `--validate-contract`;
any contract failure exits `1`.

## Saving JSON reports

Add `--output FILE` to save a versioned JSON report alongside the normal terminal
output. Each report contains the workload, build identity, timestamps, status and
failure counts, full-precision elapsed time and throughput, and latency quantiles.

```sh
cargo run --locked --release -- get http://127.0.0.1:8000/ --requests 20 \
  --concurrency 2 --output local-demo.json
cargo run --locked --release -- profile sleepapi --output sleepapi.json
cargo run --locked --release -- --output guided-run.json wizard
```

Failed benchmarks also save reports and retain exit code `1`. Existing files are
never overwritten. To keep one command that saves every run, put `{run_id}` or
`{time}` in the filename: `--output 'reports/check-{time}.json'` saves
`reports/check-20261214T165911Z.json`, the run's start in UTC, and
`--output 'reports/{run_id}.json'` uses the run ID that the report and the
summary line carry. Quote the path so that the shell leaves the braces alone.
Output preparation happens before traffic. Wizard cancellation creates no
report. `catalogue` and `profile --dry-run` cannot be combined with `--output`.
[`doctor`](#find-what-is-wrong-with-your-setup) checks the destination and saves
nothing there.

Every run that produces a result ends with one summary line on stderr, after
the report, so that logs that keep earlier runs, such as a restarted
container's, show which result is new:

```text
Result: PASS | run run-1797267551250-7 | started 2026-12-14 16:59:11 UTC | ended 2026-12-14 16:59:12 UTC
```

The result is `PASS`, `FAIL`, `INCONCLUSIVE` (exit `3`) or `PREVIEW` (nothing
was sent), with `(interrupted)` after an interrupted run and `(report not
saved)` when `--output` failed. Every JSON report has the same `run_id`. A
command that stops before sending, such as a plan with an error, prints its
error instead.

Saved URLs omit credentials, queries, and fragments; request bodies are omitted.
See [JSON report format](docs/json-reports.md) for the schema, units, build
metadata, and output behavior.

## Reading a benchmark

Start at concurrency 1–4 and increase cautiously while observing the client and
target service. No maximum safe concurrency or capacity has been verified; the
CLI's accepted argument range is not a capacity guarantee.

Without `--rate`, direct runs are closed loop. The terminal report includes
request counts, successful responses, unexpected statuses, timeouts,
transport/body errors, elapsed time, throughput, and p50/p95/p99/max latency for
all attempts and for accepted responses only.

- A request finishes when its body has been fully consumed, or when it fails.
  Bodies are drained without retaining the entire response in memory.
- Every attempted request contributes one latency sample, including failures.
  A separate success-only line covers responses that met the status
  expectation, so fast failures cannot make a server look fast. Each line ends
  with the exact maximum. Reported HTTP status counts include only responses
  whose bodies completed.
- Throughput counts complete HTTP responses per second, including unexpected
  statuses; successful throughput counts only responses meeting the expectation.
  Both use the total run time, including failures and runner overhead.
- `hdrhistogram` records microseconds with three significant digits; percentiles
  are approximate. Small runs are smoke checks, not stable performance baselines.
- Workers send their next request after the previous one finishes. This is
  **closed-loop** load, so slower responses reduce the request rate. Use
  `--rate` (below) when latency percentiles matter.
- With `--requests`, all workers draw from one shared budget, so a worker on a
  slow connection never leaves the others idle while it works through a fixed
  share. Workers no longer get equal shares, so a worker whose requests fail
  immediately (refused or reset connections) can use most of the budget, as in
  duration mode; a run with many transport errors may end early with few
  successful samples.
- With `--duration-secs`, all workers share the same deadline. They stop starting
  new requests at that deadline and let in-flight responses finish under their
  request timeout. Total elapsed time can exceed the requested window; latency
  and throughput include those final requests and the time spent finishing them.
- There is **no warmup** yet. Connection setup and TLS handshakes are included in
  the first requests. The timer starts after client/request preparation and ends
  after all workers finish and their results are combined.
- HTTP/1.1 connections are reused. Redirects and automatic retries are disabled,
  and requests connect directly without environment-configured proxies.
- An interrupted process does not produce a completed benchmark report.

Use release builds and repeat measurements under comparable conditions before
drawing performance conclusions. For background, see the
[reqwest client documentation](https://docs.rs/reqwest/latest/reqwest/struct.Client.html),
[HDR histogram documentation](https://docs.rs/hdrhistogram/latest/hdrhistogram/),
and [open versus closed load models](https://grafana.com/docs/k6/latest/using-k6/scenarios/concepts/open-vs-closed/).

### Fixed-rate runs for latency work

Closed-loop percentiles hide server stalls: while the server is frozen, workers
wait instead of sending, so only a handful of slow samples are recorded
(coordinated omission). For latency percentiles, add `--rate` to `get`, `post`,
or `target`:

```sh
rusta-pitest get https://api.example.test/health --rate 50 --duration-secs 30
```

`--rate PER_SEC` requires `--duration-secs`. It accepts any rate above 0 and up
to 2,000 with at most 6 decimal places, so `--rate 0.5` starts one request every
2 seconds. The range is what the option accepts, not a promise about what this
machine can sustain. An offer this
client could not start on schedule is unsent as `scheduler_late`; a run that lost
offers only that way prints `Verdict: INCONCLUSIVE` and exits `3`, because that
is a limit of this client, not a result about the target.

Requests start on a fixed schedule whatever the server's speed, through the same
open-loop engine as `workload run`. `-c` sets the number of request slots
(default and maximum 128); leave it at the default for latency work. Each slot
holds one request, and offers are assigned to the slots in turn. An offer is
counted as unsent, with its reason, when all slots are in use (`capacity`), when
its own slot is still busy even though others are free (`actor_busy`; this
happens whenever a response takes longer than slots ÷ rate seconds), or when the
client fell behind its own schedule (`scheduler_late`). Any unsent offer means
the run does not pass.

The terminal shows a short summary; `--output` saves the full workload report
with a `direct` object describing the request. The summary prints one latency
line over all completed attempts, failures included, with no success-only line
or status-code counts; per-request status codes are in the `--output` report's
evidence records, which are bounded and count any records they drop. Ctrl-C
drains in-flight requests and still prints a summary and saves a report marked
`interrupted: true`, which never passes.

URL credentials are rejected. The query is re-encoded as name=value pairs: `+` is
sent as `%20` and every character outside `A-Z a-z 0-9 - . _ ~` is
percent-escaped, so a server that reads or signs the raw query string sees a
different request line than without `--rate`. Existing escapes are decoded and
written again, so hex digits come out upper-case and escapes of unreserved
characters are removed. Bare flags, empty pairs, empty names, malformed `%`
escapes and non-UTF-8 escapes are refused. The plan, the query values and the
JSON body stay in memory: `--rate` writes nothing to disk except the `--output`
report.

These limits are checked before any request is sent:

- `--duration-secs` of at most 3,600, and at most 1,000,000 offers per run
  (rate times duration);
- `--timeout-ms` of at most 300,000;
- a `--json` body of at most 65,536 bytes;
- at most 32 query pairs, with names up to 128 bytes, values up to 4,096 bytes,
  and 8,192 bytes once encoded;
- a URL path of at most 8,192 bytes, with no empty segments, encoded slashes or
  backslashes, encoded control characters, or malformed `%` escapes.

Responses larger than 1 MiB are counted as failed (`response_exceeds_limit`)
under `--rate`; runs without `--rate` accept them.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s tests -p 'test_*.py'
```

The integration tests use temporary loopback servers and do not require Roots,
PostgreSQL, or external network access.

GitHub Actions runs these checks on pushes and pull requests. Regression tests
cover persistent HTTP connections, full-body failures, mixed outcomes, JSON
artifacts, source provenance, and release notice generation.

A small build script records compiler and source identity.
Source archives without their own Git metadata report unknown revision and
source cleanliness (`null` in JSON), even inside an unrelated Git checkout.
Official release binaries carry their tagged source revision and clean marker.
The separate workload runner supports authored plans and static
actor authentication. Automatic session renewal, target lifecycle management,
warmup controls for ordinary benchmarks, and saved comparisons remain separate work.

Contributions and bug reports are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md)
for the development workflow. Report suspected vulnerabilities through the
private channel in [SECURITY.md](SECURITY.md). The project is licensed under
[Apache 2.0](LICENSE); release archives also carry dependency license notices.
