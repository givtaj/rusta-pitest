# Authored workloads

Introduced in `v0.1.0-alpha.4`, `workload run` executes reviewed JSON plans.
The walkthrough uses the binary archive, which includes `docs/` and `examples/`.
The source checkout equivalent of `./rusta-pitest` is
`cargo run --locked --release --`. Later examples use commands from the source checkout.
Direct benchmarks are closed loop unless `--rate` is given, which runs a
one-request plan through this engine. Generated OpenAPI suites
remain once-per-selected-GET/HEAD contract checks. A workload is a separate,
reviewed JSON plan, not an OpenAPI importer or a recorded production session.

## Try a synthetic local workload

In the extracted archive folder, preview the [bundled workload](../examples/workload.json).

```sh
./rusta-pitest workload run examples/workload.json
```

Look for `"planned_requests": 32`, `"setup_steps": 1`, and `"passed": null`.
Preview sends no HTTP requests and reads no private environment values or body files.

In a second terminal, start the loopback fixture with Python 3.9 or newer.
Paste the whole block and leave it running while you execute the plan.

```sh
python3 - <<'PYTHON'
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json

class Demo(BaseHTTPRequestHandler):
    def reply(self, status, value):
        body = json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/query-ready":
            return self.reply(200, {"ready": True})
        if self.path.startswith("/query-demo?"):
            expected = (
                "/query-demo?tag=alpha&tag=beta&q=blue%20sky%2B%25%2F%3F%23%26%3D"
                "&empty=&utf8=caf%C3%A9&literal=%252F"
            )
            matched = self.path == expected
            return self.reply(200 if matched else 400, {"ok": matched})
        if self.path == "/cases/demo-case?view=summary":
            tenants = {"session=alice": [202, 101], "session=bob": [303]}
            selected = tenants.get(self.headers.get("Cookie"))
            if selected is None:
                return self.reply(403, {"denied": True})
            return self.reply(200, {"id": "demo-case", "tenants": selected})
        if self.path == "/denied":
            return self.reply(401, {"denied": True})
        cookie = self.headers.get("Cookie", "")
        actor = cookie.removeprefix("session=")
        allowed = actor in ("alice", "bob", "canary")
        allowed &= self.headers.get("X-CSRF-Token") == "csrf-" + actor
        self.reply(200 if allowed else 403, {"ok": bool(allowed)})

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        self.reply(200, {"ok": True})

    do_PUT = do_PATCH = do_DELETE = do_POST

    def log_message(self, *args):
        pass

ThreadingHTTPServer(("127.0.0.1", 8001), Demo).serve_forever()
PYTHON
```

Back in the archive folder in the first terminal, set the fixture's synthetic
credentials. Select all three operations, including the health check used by
setup, and run the same plan. Each run gets a fresh report directory.

```sh
report_dir=$(mktemp -d)
export RUSTA_DEMO_COOKIE_A='session=alice' RUSTA_DEMO_CSRF_A='csrf-alice'
export RUSTA_DEMO_COOKIE_B='session=bob' RUSTA_DEMO_CSRF_B='csrf-bob'
export RUSTA_DEMO_COOKIE_C='session=canary' RUSTA_DEMO_CSRF_C='csrf-canary'
./rusta-pitest workload run examples/workload.json \
  --execute --base-url http://127.0.0.1:8001 \
  --operation health --operation read --operation denied \
  --output "$report_dir/workload.json"
```

The CLI prints the report and saves a copy. Look for the top-level
`"executed": true` and `"passed": true`. To read the verdict and measured counts
from the saved file, run this in the same terminal.

```sh
python3 - "$report_dir/workload.json" <<'PYTHON'
import json, sys
with open(sys.argv[1]) as report_file:
    report = json.load(report_file)
print("Passed:", report["passed"])
print("Completed:", report["counts"]["completed"], "Failed:", report["counts"]["failed"])
PYTHON
```

A passing run completes 32 measured requests over two phases after one separate
setup request. Both phases count toward the measurement. The denial operation
passes when it receives the expected HTTP 401. A failed measurement exits
nonzero and records its verdict. A preflight error exits before sending traffic.
A successful preview exits zero, and an execution exits zero when the measured
run passes and any requested report is saved. An execution exits `3` when its
verdict is `inconclusive`; see [Generator limits](#generator-limits-and-inconclusive-runs).

Press Ctrl-C in the fixture terminal when finished. The fixture also accepts the
synthetic writes used later in this guide. It acknowledges each write independently.
Use it for functional checks only.

## Plan shape and request bindings

`workload_version` is `1`; unknown fields and duplicate JSON keys are rejected.
Actor, request, group, and phase IDs use 1–64 ASCII letters, digits, `_`, `-`,
or `.`. IDs remain visible in reports, so use non-sensitive names.

| Field | Meaning |
| --- | --- |
| `actors` | Map of actor IDs to optional `headers_env` and [private `fixtures`](#private-actor-fixtures); `{}` is an anonymous actor |
| `requests` | Map of named request specifications, described below |
| `groups` | Each group has distinct `actors`, `max_in_flight`, and exactly one of `requests` or `sequence` |
| `phases` | Ordered `name`, positive `duration_ms`, and `rates` mapping group IDs to offered arrivals per second, whole or fractional (see [Rates](#rates)); omitted/zero rates offer no traffic |
| `setup` | Optional ordered `{"actor":"alice","request":"health"}` entries, executed once before the measured clock starts |
| `max_in_flight` | Global bound, default `16`; group reservations must fit inside it |
| `timeout_ms`, `drain_timeout_ms` | Full-response request timeout and final drain bound; each defaults to `5000` |
| `max_start_lag_ms` | Start-lag allowance, 1–60000 ms, default `20`; an arrival that cannot start within it is skipped as `scheduler_late` |
| `thresholds` | Optional maximum-based checks with request/group/phase scope |
| `evidence` | Optional `max_records` and `max_bytes`; defaults `10000` and `2097152` |

### Rates

A rate is a JSON number of arrivals per second from 0 to 2000, with at most 6
decimal places. Fractions offer fewer than one arrival per second: `0.25` offers
one arrival every 4 seconds, and `0.1` one every 10 seconds. For one arrival
every N seconds, write 1/N, rounded to 6 places where it does not divide
evenly; `0.033333` is one about every 30 seconds. A rate of `0` offers nothing
in that phase. Strings, negative numbers and more than 6 decimal places are
refused.

Each phase offers `ceil(duration_ms × rate / 1000)` arrivals, the first at the
phase start. A 10-second phase at `0.25` offers 3 arrivals, at 0, 4 and 8
seconds; a phase shorter than one interval still offers its first arrival. Give
a slow rate a phase at least as long as the spacing you want, and use
`thresholds` with `min_samples` if a verdict needs more than a handful of
requests. Reports repeat each rate as written, so whole rates stay integers.
Releases up to alpha.12 accept whole numbers only.

### Plan errors

A plan that cannot run is refused before any request is sent, with a stable
code, the field's place in the plan, and what it accepts. Values found in the
plan are never repeated, because a plan can hold private literal query values;
only authored IDs, which reports show anyway, are named.

```text
Workload preflight failed: invalid_workload_structure: phases[0].rates.load: expected a number of arrivals per second from 0 to 2000 with at most 6 decimal places, such as 0.25 for one arrival every 4 seconds; found a negative number
Workload preflight failed: workload_group_invalid: groups.load.max_in_flight must be from 1 to the group's actor count (1)
```

The code before the first colon is stable and suits scripts. The text after it
explains the problem and can change between releases. Array positions count
from 0, so `phases[0]` is the first phase. `invalid_workload_structure` covers a
wrong JSON type, an unknown or missing field, or a value of the wrong form; the
other codes cover rules checked after the plan's shape is read, such as limits
and references between IDs. Capacity plans report `invalid_capacity_structure`
the same way.

### Requests and bindings

A request requires `method` and `path`. Use a slash-prefixed string such as
`/widgets/one`, or use [structured path segments](#private-actor-fixtures).
The explicit `--base-url` may include a path prefix; `/api/v1` plus `/widgets`
sends `/api/v1/widgets`. Base credentials, queries and fragments are rejected.
Absolute/authority paths, dot segments, encoded path separators, malformed
percent escapes, queries, and fragments in literal path strings are rejected.
Supply percent-encoded path data in a literal string where necessary. Structured
segments accept raw data and encode it once.

Optional request fields are `expect_status`, `response_schema`, `body_env`,
`body_file`, `content_type`, `idempotency_key_env`, `query` (from alpha.6), and
[`expect_fields`](#private-actor-fixtures).
Without `expect_status`,
any 2xx status passes; set an exact `401` or `403` for a denial case. An optional
inline `response_schema` checks JSON using the supported schema subset and local
references, without external retrieval. It does not assert media type or JSON
`format`. HEAD is bodyless and cannot have a response schema or field assertions.
The same [schema admission limits](openapi-suites.md#assertions-and-coverage) apply
to workload response schemas; unsupported or over-budget schemas reject the
plan during preflight, before setup or measured traffic. HTTP timeouts cover
the response transfer, not synchronous schema validation.

Header bindings contain complete header values: an `Authorization` environment
value must include its `Bearer ` prefix. Every environment binding, including
`fixtures`, `body_env` and `idempotency_key_env`, also accepts a file, as Docker
secrets provide: when `NAME` is not set, `NAME_FILE` may name a file of at most
64 KiB that holds the value, with trailing line breaks removed. Setting both
fails with `environment_and_file_both_set`, and an unreadable file with
`environment_file_unreadable`, before setup or measured traffic. Cookie and CSRF values are supplied
separately for each actor. Transport/host overrides and case-insensitive header
collisions are refused, including collisions with `content_type` or
`idempotency_key_env`. There are at most 64 headers, 8192 bytes per value, and
65536 total header-name/value bytes per prepared request.

Bindings are snapshots loaded once before setup. Cookie values are static;
`Set-Cookie` is ignored. There is no automatic login, cookie jar, token refresh,
or authentication retry. Setup cannot extract a token or update already prepared
credentials or bodies. Acquire credentials, reset fixtures, and perform any
renewal through a separately controlled harness before launching a new run.
Setup results have `measured: false` and do not enter measured counters/latencies;
a failed setup prevents measured requests from starting.

## Structured query parameters

From alpha.6, each request supports an optional ordered `query` array. Earlier
releases reject this field. Use separate name/value pairs for literal strings:

```json
"query": [
  {"name": "tag", "value": "alpha"},
  {"name": "tag", "value": "beta"},
  {"name": "q", "value": "blue sky+%/?#&="},
  {"name": "empty", "value": ""}
]
```

Repeated names and pair order are preserved. Omitted `query` and `query: []`
send no query and no trailing `?`. Names must be nonempty strings of at most
128 UTF-8 bytes; resolved values may be empty and are limited to 4096 UTF-8 bytes.
There may be at most 32 pairs and at most 8192 serialized query bytes, including
`=` and `&` separators but excluding `?`. A pair accepts exactly `name` and
`value`. The value is a literal string or, from alpha.9, a
[fixture reference](#private-actor-fixtures). These checks run before setup or
measured traffic.

Names and values are encoded individually. ASCII letters, digits, `-`, `.`, `_`,
and `~` remain literal; every other UTF-8 byte becomes uppercase `%HH`. A space
becomes `%20`, a plus becomes `%2B`, and a literal percent becomes `%25`.
Input is never percent-decoded: a literal `%2F` becomes `%252F` on the wire.
The example above produces
`tag=alpha&tag=beta&q=blue%20sky%2B%25%2F%3F%23%26%3D&empty=`.
Do not pre-encode query values or append raw queries to `path` or `--base-url`;
both still reject raw query strings and fragments.

Only an explicit `{"fixture":"binding"}` resolves a private value. A string like
`${TOKEN}` is sent as written. Each pair is fixed before the first request.
Review plan files before sharing or committing them. Queries are unsuitable for
credentials: a target, proxy, or access log may record the complete URL. The
runner omits query names and values from preview, execution reports, evidence,
and diagnostics; external logging remains outside its control. Authored IDs
remain visible, so do not encode private query data into IDs.

To run the [complete synthetic query plan](../examples/workload-query.json),
start the Python fixture from the first section, then use alpha.6 or later:

```sh
cargo run --locked -- workload run examples/workload-query.json
cargo run --locked --release -- workload run examples/workload-query.json \
  --execute --base-url http://127.0.0.1:8001 \
  --operation ready --operation search \
  --output /tmp/workload-query.report.json
```

This example sends one anonymous setup read and one measured read. The fixture
checks the exact repeated, empty, Unicode, and reserved-character query bytes.
No credentials or write permission are needed. Choose a new report path for
each execution.

`workload_version` remains 1 and report `schema_version` remains 2. Existing plans
that omit `query` keep their behavior. Older binaries reject plans containing
the new field, including an empty array, rather than silently dropping it.

## Private actor fixtures

From alpha.9, `workload run` accepts `actors.<actor>.fixtures` to bind values
independently for each actor. Each binding declares `env` and
`type`. Supported types are `string`, `integer`, `number`, `boolean`, `array`,
`object`, and `null`. Supply each environment value as JSON. A string requires
JSON quotation marks, while a header binding still takes the complete raw
header value. Preview validates declarations and references without reading
private values. Execution resolves them once per selected actor during preflight
and rejects missing, invalid, or incorrectly typed values before setup or
measured traffic.
An actor can declare up to 32 fixtures. Each JSON environment value is limited
to 8 KiB, with a combined limit of 64 KiB per actor.

The object `{"fixture":"binding"}` refers to a binding on the actor selected for
that request. Use references in structured path segments, query values, and
`expect_fields`. Path segments and query values accept string, integer, number,
and boolean fixtures. JSON numbers used in URLs retain their original numeric
spelling. The runner encodes each segment or query value once. Each structured
path segment must be nonempty and cannot contain a slash, backslash, or ASCII
control character. The segments `.` and `..` are also rejected. Literal path
strings and literal query values keep their existing behavior. Alpha.8 and
earlier binaries reject the new fixture syntax.

Each field assertion uses a JSON Pointer. `equals` compares the JSON value at
that pointer to the fixture value. `equals_set` compares arrays as unordered
sets of up to 256 scalars, with duplicates rejected in either array.
Numeric values in expected fields, including nested values and set members,
must be exact integer tokens from `-9223372036854775808` through
`18446744073709551615`. Preflight rejects out-of-range integers, fractions,
exponential notation, and `-0` in expectations. Use `0` for zero and JSON
strings on both sides for larger or decimal identifiers. Each request allows up
to 32 assertions, with pointers limited to 1,024 bytes and 32 segments. Field
assertions apply alongside an optional `response_schema` and require a JSON
response body.
A missing or mismatched field fails with `response_field_mismatch`. Fixture
values and environment-variable names stay out of runner reports and diagnostics.
Paths and queries still go to the target and may appear in its access logs.

Use the [bundled actor plan](../examples/actor-fixtures.json) and start the
loopback fixture from [the first section](#try-a-synthetic-local-workload).

```sh
cargo run --locked -- workload run examples/actor-fixtures.json
export RUSTA_DEMO_CASE_ID='"demo-case"' RUSTA_DEMO_CASE_VIEW='"summary"'
export RUSTA_DEMO_CASE_TENANTS='[101,202]' RUSTA_DEMO_CASE_COOKIE='session=alice'
cargo run --locked -- workload run examples/actor-fixtures.json \
  --execute --base-url http://127.0.0.1:8001 --operation read
```

The first execution passes even though the response lists the tenants in the
opposite order. Set `RUSTA_DEMO_CASE_COOKIE='session=bob'` and rerun the execution
with the expected tenant fixture unchanged. The alternate synthetic identity
returns HTTP 200 and passes the same response schema. Its tenant set fails the
field assertion because the expected set is bound independently of the credential.

## Sequences and deliberate writes

GET/HEAD execute without write permission. POST/PUT/PATCH/DELETE additionally
require `--allow-writes`, along with `--execute`, the target, and every referenced
`--operation`. Preview can review writes before granting permission and reports
`requires_write_opt_in`. Other methods are unsupported. Writes are never inferred
from an imported OpenAPI example.

For a write demonstration, copy the complete example to a new plan and replace
its `requests`, `groups`, `setup`, `phases`, and `thresholds` fields with this
fragment. Keep its actor bindings and global bounds. Indices in `replay_of` are
zero based:

```json
{
  "requests": {
    "write": {
      "method": "POST", "path": "/write",
      "body_env": "RUSTA_DEMO_BODY", "content_type": "application/json",
      "idempotency_key_env": "RUSTA_DEMO_KEY", "expect_status": 200
    }
  },
  "groups": {
    "writes": {
      "actors": ["alice"], "max_in_flight": 1,
      "sequence": [{"request": "write"}, {"request": "write", "replay_of": 0}]
    }
  },
  "setup": [],
  "phases": [{"name": "write-demo", "duration_ms": 1000, "rates": {"writes": 1}}],
  "thresholds": [{"metric": "error_rate", "maximum": 0}, {"metric": "unsent_rate", "maximum": 0}]
}
```

Bind `RUSTA_DEMO_BODY='{"value":"synthetic"}'` and
`RUSTA_DEMO_KEY='synthetic-logical-write-1'`, then select `--operation write`
and add `--allow-writes`:

```sh
export RUSTA_DEMO_BODY='{"value":"synthetic"}' RUSTA_DEMO_KEY='synthetic-logical-write-1'
cargo run --locked --release -- workload run /tmp/write-workload.json \
  --execute --base-url http://127.0.0.1:8001 --operation write --allow-writes \
  --output /tmp/write-workload.report.json
```

Use the path where you saved the edited plan. Alternatively, use `body_file` for exact binary bytes:
its relative path is resolved beneath the plan directory, cannot traverse out
through `..` or symlinks, and must be a regular file. Choose one body binding;
bodies are capped at 65536 bytes (64 KiB). GET/HEAD bodies are refused.

Each sequence runs serially on its selected actor, retaining its reserved slot
until it terminates. A failed child leaves later children `unsent` with
`dependency_failed`. A replay must name the same request as an earlier step and
have an idempotency-key binding. It reuses identical prepared body bytes and key.
The supplied key stays unchanged across **all** repetitions of that named
request, including later sequences and actors. The runner does not generate a
new logical-write key per arrival; author separate request/body/key bindings if
distinct writes are needed. The server decides whether a key deduplicates a
write; replay is not proof of exactly-once behavior.

## Scheduling and bounds

An ordinary group's `requests` list is a deterministic round-robin mix; repeated
names give that request additional turns. Actors also rotate deterministically.
For a sequence group, each offered arrival means one whole sequence; report
request counters include all of its children, with separate `sequence_counts`.

Arrivals use monotonic deadlines independent of response completion, starting
at phase offset zero and excluding the phase end. A phase offers
`ceil(duration_ms * rate / 1000)` arrivals per active group. Slowing the server
does not reduce the offered count. Each actor has one active request/sequence
and belongs to one group; group capacity is reserved and cannot be borrowed.
This permits a canary group to retain capacity while another group is busy.

There is no waiting queue, redirect, automatic retry, or environment proxy.
`max_start_lag_ms` is the only rule that skips an arrival for lateness. An
arrival whose first request cannot start within that allowance becomes
`unsent: scheduler_late`. Arrivals that are due but still within it start at
once, even after their phase or the arrival window has ended, so a late timer
wake-up costs start lag rather than requests. The cost is a catch-up burst of
at most rate × allowance after a client pause, and `start_lag` reports it.
Size `max_in_flight` and the group's actors for that burst at high rates.
Timers fire on millisecond ticks, so start lag of 1–2 ms is normal and
allowances of a few milliseconds will skip arrivals. Reports name this policy
`catch_up_within_start_lag_allowance` in `measurement.late_policy`.

An offer that finds no free client slot or actor becomes `unsent: capacity`
or `actor_busy`. After a generator pause, the overdue offers start back to
back. Once that catch-up has started an offer more than 5 ms late in a group,
the group's later refusals are `unsent: scheduler_late` until no offer is
overdue: the pause made that burst, so its refusals are attributed to the
generator, even the few that would also have been refused on time. If the
catch-up started nothing in the group, the burst took none of its slots, and
its refusals keep `capacity` or `actor_busy`. Requests started in a catch-up
still hold their
slots after it ends, and on-time offers refused then are `capacity`. The
schedule never slides to accommodate slow responses. A sequence child's
scheduled timestamp is the original sequence offer, so its start lag and
scheduled-to-terminal time include dependency wait.

After the arrival window, in-flight requests and already admitted sequence
continuations may finish within `drain_timeout_ms`. At that bound, active
attempts are cancelled and remaining children are unsent. Ctrl-C stops new
arrivals and uses the same bounded drain; its report is marked interrupted.
Cancellation of a client request does not roll back a server-side write.

Plans are capped at 1 MiB, 128 actors/requests, 32 groups, 16 phases, 64 setup
steps, 64 children per sequence, 512 prepared actor/request pairs, 512 metric
series, and 1,000,000 offered child requests. Global capacity is at most 256;
group capacity cannot exceed its actor count. A phase is at most one hour,
total duration at most 24 hours, and rates at most 2000 arrivals/second/group
(fractions allowed; see [Rates](#rates)).
That ceiling is the highest rate the test suite checks in real time. A debug
build sends real requests to a loopback server at 2000/s for 5 seconds, through
both `workload run` and `--rate`, and must start at least 99.9% of the offers
with start lag at most 10 ms at p95 and 50 ms at p99. On GitHub's hosted Macs,
whose timing is less steady, one of up to three tries must. A second test runs
the scheduler alone at 2000/s with the HTTP call stubbed. The suite fails if the
accepted ceiling rises above the rate it tests. Short release runs on one
machine also left no offer late at 10,000/s against a loopback server, but the
suite cannot show that on shared CI runners, so plans cannot ask for it.
Timeout/drain limits are 1–300000 ms; the start-lag allowance is 1–60000 ms.
None of the accepted bounds, including the rate ceiling, is a verified service
or generator capacity claim.
Responses are capped at 1 MiB; oversized responses fail and close without
unbounded draining. Other responses drain through completion or timeout.

## Reports and thresholds

Workload reports use `schema_version: 2`, `kind: workload`, and
`workload_version: 1`. Check these fields before parsing; other report kinds
retain their existing schemas. Reports omit target paths/URLs, secret binding
names/values, headers, bodies, and third-party error details. They retain authored
operation/actor/group/phase IDs, outcomes, status codes, and timing evidence.

`completed` means a terminal measured attempt, including timeout, transport,
status, or schema failure; it is not a count of successful HTTP responses.
`complete_http_responses` counts only fully consumed responses, even when status
or schema checks fail. `cancelled` means a started attempt aborted at the drain
bound. `unsent` means an offered child never started. Final request identities:

```text
offered = started + unsent
started = completed + cancelled + in_flight
completed = passed + failed
in_flight = 0 after a finished bounded drain
```

The same lifecycle counters appear per `(request, group, phase)` series and in
aggregate; `sequence_counts` counts sequence instances rather than children.

Beside the per-step series, `sequence_latency` times whole sequences: from the
first step's actual start to the end of the last step that ran, with the same
`samples`, `p50_ms`, `p95_ms`, `p99_ms` and `max_ms` fields. It covers every
completed sequence, including one that failed at a step, as per-request
latency covers failed attempts; unsent and cancelled sequences are left out.
`sequence_series` repeats it for each sequence group in each phase it runs in,
as `{"group", "phase", "latency"}` rows. Plans without sequence groups report
an empty `sequence_series` and a `sequence_latency` with zero samples.
Latency samples include all completed attempts, including failures, and exclude
unsent/cancelled attempts. `latency` is actual start to terminal outcome;
`start_lag` is scheduled offer to actual start; `scheduled_to_terminal` includes
both. Each reports samples, approximate HDR p50/p95/p99 milliseconds and the
maximum observed duration; empty distributions contain null values. Rates use
the planned arrival window for offered/started. For completed attempts,
`completed_per_sec` uses `elapsed_secs`, measured through the end of the drain.
The timer stops before final accounting, threshold evaluation, and report generation.

Threshold metrics are `p95_ms`, `max_ms`, `start_lag_p95_ms`,
`scheduled_p95_ms`, `error_rate`, and `unsent_rate`. Each has a nonnegative
`maximum`, `min_samples` (default 1), and optional `request`, `group`, `phase`
filters. Omitted filters mean all matching series; multiple filters intersect.
Equality passes. Too few samples fail with `insufficient_samples`; empty
measurements do not silently pass. `error_rate` is failed/completed and
`unsent_rate` is unsent/offered; rates range from 0 to 1.

By default any failed, unsent, cancelled, interrupted, or setup-failed run
fails. A matching `error_rate` or `unsent_rate` threshold explicitly allows
its configured maximum for the series covered by its scope. Uncovered series
remain strict; all overlapping thresholds must pass. Latency-only thresholds
do not allow failures. At least one attempt must start, and cancellation or
interruption cannot be allowed by a rate threshold.

### Generator limits and inconclusive runs

An offer the runner could not start on schedule is unsent with the reason
`scheduler_late`. That includes a group's slot or actor refusals once its
catch-up has started an offer more than 5 ms late (see
[Scheduling and bounds](#scheduling-and-bounds)). A late offer describes the
load generator on this machine, not the target. Executed workload and capacity reports, including
`get`, `post` and `target` runs with `--rate`, carry a top-level `verdict` beside `passed`:

| `verdict` | `passed` | Exit code | Meaning |
| --- | --- | --- | --- |
| `pass` | `true` | `0` | The run met every rule above and, with `--require-checks`, every selected check passed. |
| `fail` | `false` | `1` | The target failed, or the run failed for a reason other than generator losses. |
| `inconclusive` | `false` | `3` | Only `scheduler_late` losses kept the run from passing. The target was not judged. |
| `preview` | `null` | `0` | Nothing was sent. |

A report that cannot be saved with `--output` still exits `1`, whatever its
verdict. The top-level `verdict` is separate from `check_verdict.verdict`,
which `--report-check` adds and which keeps its own values. Only with
`--require-checks` does the run depend on it. Scripts that treat
any nonzero exit as a failure need no change. Scripts that test for exit code
`1` exactly should also handle `3`.

A workload run is `inconclusive` when it lost offers to `scheduler_late` and
the offers that were sent meet the strict default and every threshold, judged
as if the lost offers had never been planned. A run in which every offer was
late is also `inconclusive`. A threshold whose maximum is exceeded on the sent
offers fails the target, however few samples it rests on. A threshold that is
short of `min_samples` is missing evidence only when its samples plus the late
offers in its scope reach `min_samples`; otherwise it fails, as it would
without generator losses. An `unsent_rate` threshold exceeded only because of
late offers does not fail the target. Any other target failure makes the run
`fail` even when the generator also lost offers: a failed attempt, an unsent
`capacity` or `actor_busy` offer (a refusal while that group's generator was
on schedule), a cancelled request, or an exceeded latency maximum, including
`start_lag_p95_ms` and `scheduled_p95_ms`. Interrupted, cancelled, and
setup-failed runs still `fail`. These are the rules without `--require-checks`,
which [adds one for the selected checks](#fail-the-run-unless-the-checks-pass).

Workload reports also include `generator.limited` and
`generator.scheduler_late_unsent`. A run that passes because an `unsent_rate`
threshold allowed the losses keeps `verdict: pass` and still reports them
there. An inconclusive result usually means the requested rate is above what
this machine can schedule. Lower the rate or run from a less loaded machine,
then repeat.

The `run_id` identifies a report and matches the `Result:` line printed last
on stderr; capacity and suite reports carry one too. `wall_anchor_unix_ms` associates measured
offset zero with wall time for external correlation; durations and evidence
offsets use the monotonic clock and do not depend on wall-clock adjustments.
Evidence records contain request/sequence IDs, actor, operation, group, phase,
step/replay relation, scheduled/started/completed millisecond offsets, and safe
outcomes. Unsent records have null start/completion offsets.

Capture is bounded by `evidence.max_records` and `max_bytes` (maximum 100000
records and 64 MiB); either can be zero to disable retention. The byte budget
counts compact encoded records plus one delimiter byte each, **excluding** the
report envelope; it is not a maximum report-file size. `captured_records` and
`dropped_records` describe retained versus omitted records. Dropped evidence
does not change aggregate counters or alone make execution fail.
`retention: prefix_until_first_limit` means retention stops at the first record
or byte limit, even if a later smaller record would fit. This prefix follows
record emission order, including completion and unsent bookkeeping; it is not
guaranteed to follow scheduled arrival order. Remaining offers may be accounted
analytically after drain, with omitted records included in `dropped_records`.
`evidence.complete` is false after any record drop or interrupted/cancelled
capture. An interrupted run also sets top-level `interrupted: true`; even a
fully retained prefix is not a complete uninterrupted run. Abrupt termination
or failure to publish the report can still prevent an artifact from being saved.

<a id="report-a-verdict-for-required-field-checks"></a>

### Report a verdict for selected field checks

From alpha.11, `workload run --report-check ACTOR/OPERATION`
adds `check_verdict` to the workload JSON on stdout and in `--output`.
Repeat the option to select more pairs. Each pair must occur in a measured
group and its operation must declare `expect_fields`. Selections must be
unique. Preview the [bundled actor plan](../examples/actor-fixtures.json)
with one selected check.

```sh
cargo run --locked -- workload run examples/actor-fixtures.json --report-check reader/read
```

For execution, add the same selection to your usual reviewed `--execute`
command with its explicit base URL and operation allowlist. On its own, the
selection only requests reporting. It sends no additional requests. Without the
option, the report omits `check_verdict`.

| Verdict | Meaning for the selected pairs |
|---|---|
| `preview` | No measurement was requested. All check counters are zero. |
| `fail` | At least one measured response mismatched its field assertions. |
| `unmeasured` | No mismatch was observed, and at least one pair had zero field evaluations. |
| `pass` | Every pair had at least one match, and zero mismatches were observed. |

`check_verdict.verdict` summarizes the selection. Its `checks` array is sorted
by actor ID and operation ID. Each row has `actor`, `operation`, `verdict`,
`matched`, and `mismatched`. One response counts once, even when it has several
field assertions. Setup, unsent requests, and failures before field evaluation
(such as a rejected status or invalid schema) contribute zero evaluations.
Counters include measured attempts even when detailed trace records are dropped.
Without `--require-checks`, the top-level `passed` and CLI exit status follow
only the workload's thresholds and execution rules. A budgeted run can then
exit 0 with a field verdict of `fail` or `unmeasured`.

### Fail the run unless the checks pass

After alpha.14, add `--require-checks` to use the selected checks as a gate,
for example in CI. It needs at least one `--report-check`. This command uses the
loopback fixture and the variables from
[Private actor fixtures](#private-actor-fixtures).

```sh
cargo run --locked -- workload run examples/actor-fixtures.json \
  --execute --base-url http://127.0.0.1:8001 --operation read \
  --report-check reader/read --require-checks
```

The run now passes only if it meets the workload's own rules and every selected
pair has the verdict `pass`. This matters for plans whose thresholds allow
failed or unsent requests. This plan has no thresholds, so a mismatch fails it
even without the option.

A pair with a mismatch makes the run `fail` with exit code `1`, even if the
generator lost offers. An unmeasured pair does the same, with one exception: the
run is `inconclusive` and exits `3` if every offer of the pair was lost to
`scheduler_late` and nothing else makes the run `fail`.

If only a check fails the run, every threshold still shows `"passed": true`. The
reason is in `check_verdict`, which gets `"required": true` with the option,
also in a preview. A preview still has `passed: null` and exits `0`.

A pair that the plan never offers stays unmeasured and fails every run. Requests
and actors [rotate together](#scheduling-and-bounds): in a group with two of
each, an actor only ever gets one of the two requests.

## Capacity sweeps

The experimental `workload capacity` command runs a separate JSON plan for
one GET or HEAD operation with one reusable actor credential snapshot. It
uses the path, query, header, status, and response-schema rules above.
Successful reads require a 2xx response that matches the optional exact
status and response schema.
From alpha.9, capacity plans can declare private values in `actor.fixtures`
and apply `request.expect_fields` to a GET response. These assertions count
toward the same trial pass criteria.

Save this synthetic plan as `capacity.json` and use the localhost fixture
at the top of this page.

```json
{
  "capacity_version": 1,
  "operation": "ready",
  "actor": {},
  "request": {"method": "GET", "path": "/query-ready", "expect_status": 200},
  "warmup": {"duration_ms": 500, "rate_per_sec": 2},
  "sustained": {"duration_ms": 1000, "rates_per_sec": [2, 4, 8]},
  "bursts": {"sizes": [1, 2, 4]},
  "max_in_flight": 8,
  "timeout_ms": 1000,
  "max_start_lag_ms": 50
}
```

```sh
cargo run --locked -- workload capacity capacity.json
cargo run --locked --release -- workload capacity capacity.json \
  --execute --base-url http://127.0.0.1:8001 --operation ready \
  --output capacity.report.json
```

Preview sends no requests and resolves no credential values. Execution
requires explicit selection of the operation and base URL. Unknown fields
and duplicate JSON keys fail validation. The plan must list strictly increasing
positive rates and burst sizes. Limits are 12 levels per sequence, 1,000
requests/second, 128 client slots, and 1–120,000 ms per warmup or sustained
trial. Burst sizes must fit within the configured client slots. The HTTP
timeout is 1–10,000 ms and the start lag allowance is 1–1,000 ms. The worst
case including confirmations may offer up to 100,000 requests and budget up
to 20 minutes for arrival windows, start-lag allowances, and bounded HTTP
drains.

Warmup uses fixed arrivals and drains fully before search starts. Its results
are reported under `warmup` with `measured: false`. They are excluded from
both sequences, their pass criteria, and the measured peak. Warmup failures
are diagnostic. The same HTTP client is reused across all trials.

Each sustained trial offers a fixed request rate over its arrival window.
Sustained trials and warmup run on the `workload run` scheduler, so the same
rules apply: an offer is skipped as late only when it cannot start within
`max_start_lag_ms`, and an offer refused during a catch-up that has started
offers more than 5 ms late is `scheduler_late`, not `capacity`. Any free client
slot takes an arrival. Late offers and offers without a client slot
count as unsent. `scheduler_late` means the generator fell behind its
schedule, which leaves the trial inconclusive rather than failed. `capacity`
means every client slot was busy when the offer came due while the generator
was on schedule, so it counts against the target. A burst
releases its client tasks from a shared start gate and sends one request
per task. Actual starts can differ by scheduler and network timing. Each
trial drains before the next one starts. Ctrl-C stops further admission
and drains admitted requests under their request timeouts, then saves an
interrupted report when `--output` is set.

A trial passes when every offer completes successfully and, if set,
successful-request p95 latency is at or below `max_success_p95_ms`. Each
trial reports a `verdict` and a `generator` object with `limited` and
`scheduler_late_unsent`. A trial is `inconclusive` when its only losses were
`scheduler_late` offers, no started request was cancelled, and every request
it completed passed, including the
latency gate when anything was sent. Latency measured on sent requests is
target evidence, so a trial that misses the latency gate fails even if the
generator also lost offers. Otherwise a trial that did not pass is `fail`.

Each sequence stops its search at the first failed trial or its configured
ceiling. An inconclusive trial never stops the search: its level is added to
`generator_limited_levels` and the search moves to the next level. The
sequence then runs two confirmations at its last passing search level, if
one exists. A failed confirmation leaves that sequence without a repeatedly
passing level. An inconclusive confirmation also leaves it unconfirmed, and
adds the level to `generator_limited_levels`. That list is in ascending order
and covers search and confirmation trials; each trial's `attempt` and
`verdict` show which. The sustained and burst sequences search independently.

Each sequence reports a `verdict` and whether it was `interrupted`. It is
`pass` when a level repeats. It is `fail` when a confirmation failed, when a
search trial failed before any level passed, or when that sequence was cut
short or skipped because the run was interrupted. Otherwise, when generator
losses left it unconfirmed, it is `inconclusive`. A sequence with
`limit_is_lower_bound: true` repeated a level below a generator-limited
level. The target was not judged at that higher level, so its real limit may
be higher than `highest_repeatedly_passing_level`. The top-level
`limit_is_lower_bound` is true when either sequence's is.

The report's top-level `verdict` is `fail` if the run was interrupted or
either sequence failed, `inconclusive` if either sequence is inconclusive,
and `pass` otherwise. Execution exits zero when both sequences establish a
repeatedly passing level and the report is saved successfully if requested.
It exits `3` when the top-level verdict is `inconclusive`, and `1` for any
other failure.

The JSON report uses `kind: workload_capacity` and `schema_version: 1`.
For each sequence, `configured_ceiling` is its largest configured level.
`first_failure` is null when no search trial failed. Inconclusive trials
never set it; they appear in `generator_limited_levels` instead. If the
trial at `first_failure` also lost offers to `scheduler_late` (its
`generator.limited` is true), the target failed while receiving less than
that level's planned rate. `highest_repeatedly_passing_level` requires both
confirmations to pass. It is null when no search level passed (every
searched level failed or was inconclusive), when a confirmation failed or
was inconclusive, or when that sequence was cut short or skipped by an
interruption. The sequence `verdict`
tells a target failure (`fail`) from a generator limit (`inconclusive`).
Ordered trials report the ceiling and level, attempt type, the measured
peak number of client requests in flight, status counts, counts with no
HTTP status, and failure or unsent reasons. `cancelled` counts started
requests still running when a warmup or sustained trial's drain bound, its
HTTP timeout plus one second after the arrival window, expired. It is
normally 0, because each request ends under its own timeout first, and bursts
always report 0. Cancelled requests have reason `drain_timeout`. `started` is
`completed + cancelled`. HTTP status counts
include any observed status, including a status received before a response
body failed.

`successful_requests_per_sec` divides passing requests by the trial's
elapsed time including drain. Sustained elapsed time includes the planned
arrival window for ordinary completed trials. Burst elapsed time starts
before releasing the group and ends at the last terminal attempt. Bursts
measure a one-time group of requests. `successful_request_latency` and
`all_attempt_latency` use the same start-to-terminal clock, with the latter
including fast errors and timeouts. Neither distribution samples unsent
offers. Approximate p50, p95, and p99 are reported in milliseconds. Observed
in-flight counts measure the client from dispatch through terminal outcome.
The results describe the tested target and conditions.
