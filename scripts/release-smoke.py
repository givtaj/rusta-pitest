#!/usr/bin/env python3
"""Exercise a release executable against disposable loopback fixtures only."""

import argparse
from copy import deepcopy
import json
import math
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import re
import signal
import subprocess
import tempfile
import threading
import time
from urllib.parse import quote


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--expected-version")
    parser.add_argument("--expected-revision")
    parser.add_argument("--expected-target")
    parser.add_argument("--require-clean", action="store_true")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    # This repository uses a literal package version; keep the standalone
    # smoke compatible with the Python 3.9 supplied by macOS developer tools.
    version = args.expected_version
    if version is None:
        manifest = (Path(__file__).resolve().parents[1] / "Cargo.toml").read_text()
        package = manifest.split("[package]", 1)[1].split("\n[", 1)[0]
        version = re.search(r'^version\s*=\s*"([^"\n]+)"\s*$', package, re.MULTILINE).group(1)
    requests = []
    api_headers = []
    suite_cookie_headers = []
    workload_headers = []
    file_headers = []
    workload_writes = []
    tenant_reads = []
    lock = threading.Lock()
    api_token = "rusta-smoke-auth-secret"
    suite_cookies = {user: f"rusta-smoke-{user}-cookie%=+/" for user in ("alice", "bob")}
    suite_proof = "rusta-smoke-cookie-proof%=+/"
    fixture_id = "rusta-smoke-fixture-secret"
    reserved_fixture_id = "rusta-smoke;reserved,secret"
    reserved_fixture_path = "/api/v1/widgets/rusta-smoke%3Breserved%2Csecret"
    workload_cookie = "session=rusta-workload-cookie-secret"
    workload_csrf = "rusta-workload-csrf-secret"
    workload_path = "/workload-smoke/runtime-private-path"
    workload_query_path = "/workload-query"
    workload_query_pairs = [
        {"name": "rusta-query-tag-private", "value": "rusta-query-one-private"},
        {"name": "rusta-query-tag-private", "value": "rusta-query-two-private"},
        {"name": "rusta-query-name +%/?#&=é", "value": "rusta-query-value 雪+%/?#&="},
        {"name": "rusta-query-empty-private", "value": ""},
        {"name": "rusta-query-literal-private", "value": "%2F"},
    ]
    # A literal wire expectation makes this independent of the runner's encoder.
    workload_query_wire = (
        "/workload-query?rusta-query-tag-private=rusta-query-one-private"
        "&rusta-query-tag-private=rusta-query-two-private"
        "&rusta-query-name%20%2B%25%2F%3F%23%26%3D%C3%A9="
        "rusta-query-value%20%E9%9B%AA%2B%25%2F%3F%23%26%3D"
        "&rusta-query-empty-private=&rusta-query-literal-private=%252F"
    )
    tenant_actors = ("reader_a", "reader_b")
    tenant_fixtures = {
        actor: {
            "cookie": f"session=rusta-smoke-tenant-{actor}-cookie",
            "case": f"rusta-smoke-tenant-{actor}-case é+%?#",
            "view": f"rusta-smoke-tenant-{actor}-view 雪+/%?#&=",
            "tenants": [f"rusta-smoke-tenant-{actor}-first", f"rusta-smoke-tenant-{actor}-second"],
        }
        for actor in tenant_actors
    }
    tenant_targets = {
        actor: f"/tenant-cases/{quote(fixture['case'], safe='')}?view={quote(fixture['view'], safe='')}"
        for actor, fixture in tenant_fixtures.items()
    }
    tenant_routes = {route: actor for actor, route in tenant_targets.items()}
    tenant_identities = {fixture["cookie"]: actor for actor, fixture in tenant_fixtures.items()}
    widget_response = {"200": {
        "description": "Synthetic widget",
        "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Widget"}}},
    }}
    widget_parameter = [{"name": "id", "in": "path", "required": True,
                         "schema": {"type": "string"}}]
    openapi_contract = {
        "openapi": "3.1.0", "info": {"title": "Release smoke fixture", "version": "1"},
        "security": [{"bearer": []}],
        "paths": {
            "/widgets/{id}": {"get": {"operationId": "getWidget",
                "parameters": widget_parameter, "responses": widget_response}},
            "/broken/{id}": {"get": {"operationId": "getBroken",
                "parameters": widget_parameter, "responses": widget_response}},
            "/empty": {"head": {"operationId": "headEmpty",
                "responses": {"204": {"description": "No body"}}}},
            "/widgets": {"post": {"operationId": "createWidget",
                "responses": {"201": {"description": "Created"}}}},
        },
        "components": {
            "securitySchemes": {"bearer": {"type": "http", "scheme": "bearer"}},
            "schemas": {"Widget": {"type": "object", "required": ["id", "name"],
                "properties": {"id": {"type": "string"}, "name": {"type": "string"}}}},
        },
    }

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_):
            pass

        def do_GET(self):
            self.respond()

        def do_POST(self):
            self.respond()

        def do_HEAD(self):
            self.respond()

        def respond(self):
            body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
            with lock:
                requests.append((self.command, self.path, body))
            if self.path == "/slow":
                time.sleep(0.3)
            elif self.path == "/duration":
                time.sleep(0.01)
            payload = b'{"ok":true}'
            status = 503 if self.path == "/failure" else 200
            if self.path == "/openapi.json":
                payload = json.dumps(openapi_contract).encode()
            elif self.path.startswith(workload_query_path + "?"):
                matched = self.path == workload_query_wire
                status = 200 if matched else 400
                payload = json.dumps({"matched": matched, "private": self.path}).encode()
            elif self.path.startswith("/tenant-cases/"):
                cookie = self.headers.get("Cookie")
                with lock:
                    tenant_reads.append((self.command, self.path, cookie))
                    # Six two-reader runs and one unaffected read in the blocked-prerequisite run.
                    over_budget = len(tenant_reads) > 13
                requested = tenant_routes.get(self.path)
                identity = tenant_identities.get(cookie)
                if over_budget or requested is None or identity is None:
                    status, payload = 400, b'{"error":"unexpected synthetic tenant read"}'
                else:
                    payload = json.dumps({
                        "id": tenant_fixtures[requested]["case"],
                        "tenants": tenant_fixtures[identity]["tenants"][::-1],
                    }).encode()
            elif self.path.startswith("/suite-cookie/"):
                cookie_headers = self.headers.get_all("Cookie", [])
                with lock:
                    suite_cookie_headers.append((self.path, cookie_headers))
                user = next((user for user, value in suite_cookies.items()
                             if cookie_headers == [f"proof={suite_proof}; session={value}"]), None)
                owner = self.path.rsplit("/", 1)[-1]
                status = 401 if user is None else (200 if user == owner else 403)
                payload = json.dumps({"owner": owner, "private": "rusta-cookie-response-secret"}).encode()
            elif self.path == workload_path:
                cookie = self.headers.get("Cookie")
                csrf = self.headers.get("X-CSRF-Token")
                with lock:
                    workload_headers.append((cookie, csrf))
                authenticated = cookie == workload_cookie and csrf == workload_csrf
                status = 200 if authenticated else 401
                payload = json.dumps({
                    "ok": authenticated, "denied": not authenticated,
                    "private": "rusta-workload-response-secret",
                }).encode()
            elif self.path == "/file-headers":
                with lock:
                    file_headers.append(tuple(self.headers.get(name)
                                              for name in ("Authorization", "Cookie", "X-Api-Key")))
            elif self.path == "/workload-write":
                with lock:
                    workload_writes.append((body, self.headers.get("Idempotency-Key")))
            elif self.path.startswith("/api/v1/"):
                authorization = self.headers.get("Authorization")
                with lock:
                    api_headers.append((self.path, authorization))
                if authorization != f"Bearer {api_token}":
                    status, payload = 401, b'{"error":"synthetic unauthorized"}'
                elif self.path == "/api/v1/empty" and self.command == "HEAD":
                    status, payload = 204, b""
                elif self.path == f"/api/v1/widgets/{fixture_id}" and self.command == "GET":
                    payload = json.dumps({"id": fixture_id, "name": "Synthetic widget"}).encode()
                elif self.path == reserved_fixture_path and self.command == "GET":
                    payload = json.dumps({"id": reserved_fixture_id, "name": "Synthetic widget"}).encode()
                elif self.path == f"/api/v1/broken/{fixture_id}" and self.command == "GET":
                    payload = json.dumps({"id": fixture_id, "name": 7,
                                          "private": "rusta-smoke-response-secret"}).encode()
                else:
                    status, payload = 404, b'{"error":"unexpected synthetic route"}'
            try:
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                if self.command != "HEAD":
                    self.wfile.write(payload)
            except (BrokenPipeError, ConnectionResetError):
                pass  # Expected after the client's timeout smoke case.

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    origin = f"http://127.0.0.1:{server.server_port}"
    try:
        with tempfile.TemporaryDirectory(prefix="rusta-release-smoke-") as directory:
            directory = Path(directory)

            def run(arguments, expected=0, stdin="", environment=None):
                env = os.environ.copy()
                if environment:
                    for name, value in environment.items():
                        if value is None:
                            env.pop(name, None)
                        else:
                            env[name] = value
                result = subprocess.run(
                    [str(binary), *arguments], cwd=directory, input=stdin,
                    capture_output=True, text=True, timeout=15, env=env,
                )
                assert result.returncode == expected, (
                    arguments, result.returncode, result.stdout, result.stderr
                )
                return result

            def check_identity(identity):
                assert identity["version"] == version
                assert identity["build_profile"] == "release"
                if args.expected_revision:
                    assert identity["git_revision"] == args.expected_revision
                if args.expected_target:
                    assert identity["target"] == args.expected_target
                if args.require_clean:
                    assert identity["source_dirty"] is False

            def report(name, arguments, expected=0, count=None):
                run([*arguments, "--output", f"{name}.json"], expected)
                document = json.loads((directory / f"{name}.json").read_text())
                assert document["schema_version"] == 1
                assert document["passed"] == (expected == 0)
                check_identity(document["runner"])
                metrics = document["runs"][0]["report"]["metrics"]
                attempted = metrics["attempted"]
                assert attempted > 0
                if count is not None:
                    assert attempted == count
                assert attempted == sum(metrics[key] for key in (
                    "succeeded", "unexpected_status", "timeouts", "transport_errors"
                ))
                assert metrics["complete_responses"] == sum(metrics["status_counts"].values())
                assert metrics["latency"]["samples"] == attempted
                assert 0 < metrics["latency"]["p50_us"] <= metrics["latency"]["p95_us"] <= metrics["latency"]["p99_us"]
                elapsed = metrics["elapsed_secs"]
                assert elapsed > 0 and math.isfinite(elapsed)
                assert math.isclose(metrics["successful_responses_per_sec"], metrics["succeeded"] / elapsed)
                return document, metrics

            assert run(["--version"]).stdout.strip() == f"rusta-pitest {version}"
            run(["--help"])
            run(["catalogue"])
            run(["profile", "sleepapi", "--dry-run"])
            run(["wizard"], stdin="q\n")
            cancelled = run(["wizard", "--output", "cancelled-post.json"],
                            stdin=f'4\n{origin}/wizard?token=wizard-query-marker\n"wizard-body-marker"\n\n\n\n\n')
            assert "Cancelled." in cancelled.stdout and "Query: present (redacted)" in cancelled.stdout
            assert "wizard-query-marker" not in cancelled.stdout and "wizard-body-marker" not in cancelled.stdout
            assert not (directory / "cancelled-post.json").exists()
            for partial in (" ", "\t", "y", "yes"):
                cancelled = run(["wizard"], stdin=f"3\n{origin}/wizard-must-not-run\n\n\n\n{partial}")
                assert "Cancelled." in cancelled.stdout, "partial EOF must cancel final confirmation"
            run(["get", origin, "--requests", "0"], expected=2)
            assert not requests, "preview, cancellation and invalid input must send no traffic"

            demo, metrics = report("demo", ["demo"], count=1)
            assert demo["kind"] == "request" and metrics["status_counts"] == {"200": 1}
            mismatch, metrics = report("demo-mismatch", ["demo", "--expect-status", "204"],
                                       expected=1, count=1)
            assert mismatch["runs"][0]["report"]["workload"]["expect_status"] == 204
            assert metrics["status_counts"] == {"200": 1} and metrics["unexpected_status"] == 1
            print("Demo verified: expected 200 passed; expected 204 received 200 and exited 1. "
                  "Blank wizard POST confirmation sent zero requests and created no report.")

            document, metrics = report("get", ["get", f"{origin}/ok?token=smoke-secret", "-n", "100", "-c", "4"], count=100)
            assert metrics["succeeded"] == 100
            assert "smoke-secret" not in json.dumps(document)
            verdict = run(["get", f"{origin}/ok?token=smoke-secret"]).stdout.splitlines()[0]
            assert verdict.startswith("PASS") and "GET /ok returned 200" in verdict, verdict
            assert "smoke-secret" not in verdict
            _, metrics = report("post", ["post", f"{origin}/echo", "--json", '{"message":"alpha"}', "-n", "3", "-c", "2"], count=3)
            assert metrics["succeeded"] == 3
            posts = [json.loads(body) for method, path, body in requests if method == "POST" and path == "/echo"]
            assert posts == [{"message": "alpha"}] * 3
            _, metrics = report("status", ["get", f"{origin}/failure"], expected=1, count=1)
            assert metrics["unexpected_status"] == 1
            _, metrics = report("expected-status", ["get", f"{origin}/failure", "--expect-status", "503"], count=1)
            assert metrics["succeeded"] == 1
            _, metrics = report("timeout", ["get", f"{origin}/slow", "--timeout-ms", "75"], expected=1, count=1)
            assert metrics["timeouts"] == 1
            _, metrics = report("duration", ["get", f"{origin}/duration", "--duration-secs", "1", "-c", "2"])
            assert metrics["succeeded"] == metrics["attempted"]

            original = (directory / "get.json").read_bytes()
            before = len(requests)
            run(["get", f"{origin}/ok", "--output", "get.json"], expected=1)
            assert len(requests) == before, "existing output must fail before traffic"
            assert (directory / "get.json").read_bytes() == original

            # Fixed-rate runs save a workload report whose verdict must agree
            # with the exit code. The verdicts asserted below do not depend on
            # host speed: a busy runner can make the healthy run inconclusive,
            # never failed, and the paused run is inconclusive by construction.
            def rate_run(name, path, pause_after=None):
                before = len(requests)
                process = subprocess.Popen(
                    [str(binary), "get", f"{origin}{path}", "--rate", "20", "--duration-secs", "2",
                     "--output", f"{name}.json"],
                    cwd=directory, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                )
                try:
                    if pause_after is not None:
                        # Stop the client once its schedule is running, so the
                        # offers due during the pause start more than the 20 ms
                        # start-lag allowance late and become scheduler_late.
                        deadline = time.monotonic() + 10
                        while True:
                            with lock:
                                seen = sum(1 for _, sent, _ in requests[before:] if sent == path)
                            if seen >= pause_after:
                                break
                            assert process.poll() is None and time.monotonic() < deadline, (
                                "fixed-rate run never reached the fixture")
                            time.sleep(0.005)
                        process.send_signal(signal.SIGSTOP)
                        time.sleep(0.5)
                        process.send_signal(signal.SIGCONT)
                    stdout, stderr = process.communicate(timeout=15)
                except BaseException:
                    process.kill()
                    process.communicate()
                    raise
                saved = directory / f"{name}.json"
                assert saved.is_file(), (name, process.returncode, stdout, stderr)
                document = json.loads(saved.read_text())
                verdict = document["verdict"]
                assert process.returncode == {"pass": 0, "fail": 1, "inconclusive": 3}[verdict], (
                    name, verdict, process.returncode, stdout, stderr)
                assert f"Verdict: {verdict.upper()}" in stdout, stdout
                assert document["schema_version"] == 2 and document["kind"] == "workload"
                assert document["passed"] == (verdict == "pass")
                check_identity(document["runner"])
                direct = document["direct"]
                assert (direct["method"], direct["rate_per_sec"], direct["duration_secs"]) == ("GET", 20, 2)
                counts = document["counts"]
                assert counts["offered"] == 40, counts
                assert counts["offered"] == counts["started"] + counts["unsent"]
                assert counts["started"] == counts["completed"] + counts["cancelled"]
                assert counts["completed"] == counts["passed"] + counts["failed"]
                assert counts["in_flight"] == 0 and counts["cancelled"] == 0
                late = document["generator"]["scheduler_late_unsent"]
                assert document["generator"]["limited"] == (late > 0)
                assert counts["reasons"].get("scheduler_late", 0) == late
                with lock:
                    sent = sum(1 for _, seen, _ in requests[before:] if seen == path)
                assert sent == counts["started"], (sent, counts)
                return verdict, counts, late

            verdict, counts, late = rate_run("rate", "/rate")
            assert verdict in ("pass", "inconclusive") and counts["failed"] == 0
            assert counts["unsent"] == late, counts
            verdict, counts, _ = rate_run("rate-failure", "/failure")
            assert verdict == "fail" and counts["failed"] == counts["started"] > 0, counts
            verdict, counts, late = rate_run("rate-paused", "/rate-paused", pause_after=3)
            assert verdict == "inconclusive" and counts["failed"] == 0, counts
            assert late > 0 and counts["unsent"] == late, counts
            print(f"Fixed rate verified: a paused client lost {late} of 40 offers to scheduler_late "
                  "and exited 3; a failing target exited 1.")

            # Header and cookie values read from files, directly or through
            # NAME_FILE, must reach the fixture and never the report or output.
            file_secrets = {"header": "rusta-smoke-header-file-secret",
                            "cookie": "rusta-smoke-cookie-file-secret",
                            "env": "rusta-smoke-env-file-secret"}
            for name, value in file_secrets.items():
                (directory / f"{name}.secret").write_text(f"{value}\r\n")
            file_arguments = ["get", f"{origin}/file-headers",
                              "--header-file", "Authorization=header.secret",
                              "--cookie-file", "session=cookie.secret",
                              "--header-env", "X-Api-Key=RUSTA_SMOKE_API_KEY"]
            file_environment = {"RUSTA_SMOKE_API_KEY": None,
                                "RUSTA_SMOKE_API_KEY_FILE": "env.secret"}
            result = run([*file_arguments, "--output", "file-headers.json"],
                         environment=file_environment)
            assert file_headers == [(file_secrets["header"], f"session={file_secrets['cookie']}",
                                     file_secrets["env"])], file_headers
            saved = (directory / "file-headers.json").read_text()
            assert json.loads(saved)["runs"][0]["report"]["request"]["header_names"] == [
                "authorization", "cookie", "x-api-key"]
            for value in file_secrets.values():
                assert value not in saved and value not in result.stdout + result.stderr
            before = len(requests)
            result = run(file_arguments, expected=2,
                         environment={**file_environment, "RUSTA_SMOKE_API_KEY": "set-too"})
            assert "are both set; set only one" in result.stderr and "set-too" not in result.stderr
            for mistyped in (["rusta-smoke-typed"], ["--timeout-ms", "rusta-smoke-typed"],
                             ["--cookie-env", "session=rusta_smoke_typed"]):
                result = run(["get", f"{origin}/ok", *mistyped], expected=2)
                assert "smoke" not in result.stdout + result.stderr, result.stderr
            assert len(requests) == before, "a refused command must send no traffic"

            # Every run ends with a Result line on stderr naming the run ID
            # that the report and the {run_id} and {time} filenames carry.
            summary = re.compile(r"Result: (PASS|FAIL) \| run (run-\d+-\d+) \| "
                                 r"started \d{4}-\d\d-\d\d \d\d:\d\d:\d\d UTC \| "
                                 r"ended \d{4}-\d\d-\d\d \d\d:\d\d:\d\d UTC")

            def summarized(result, expected):
                last = result.stderr.splitlines()[-1]
                matched = summary.fullmatch(last)
                assert matched and matched.group(1) == expected, result.stderr
                return matched.group(2)

            run_id = summarized(run(["get", f"{origin}/ok", "--output", "run-{run_id}.json"]), "PASS")
            assert json.loads((directory / f"run-{run_id}.json").read_text())["run_id"] == run_id
            run_id = summarized(run(["get", f"{origin}/failure", "--output", "failed-{time}.json"],
                                    expected=1), "FAIL")
            stamped = [path.name for path in directory.glob("failed-*.json")]
            assert len(stamped) == 1 and re.fullmatch(r"failed-\d{8}T\d{6}Z\.json", stamped[0]), stamped
            assert json.loads((directory / stamped[0]).read_text())["run_id"] == run_id
            before = len(requests)
            result = run(["get", f"{origin}/ok", "--output", "run-{date}.json"], expected=2)
            assert "unknown placeholder" in result.stderr and "Result:" not in result.stderr
            assert len(requests) == before and not list(directory.glob("run-{date}*")), (
                "an unknown --output placeholder must fail before traffic")
            print("File secrets and run IDs verified: header, cookie and NAME_FILE values reached "
                  "the fixture only; Result lines matched {run_id} and {time} reports.")

            # Exercise the feature using this exact executable, including when
            # the caller is testing the extracted release archive's binary.
            (directory / "contract.json").write_text(json.dumps(openapi_contract))
            (directory / "contract.yaml").write_text("""openapi: 3.1.0
info: {title: Release smoke fixture, version: "1"}
security: [{bearer: []}]
paths:
  /widgets/{id}:
    get:
      operationId: getWidget
      parameters: [{name: id, in: path, required: true, schema: {type: string}}]
      responses:
        "200":
          description: Synthetic widget
          content:
            application/json:
              schema: {$ref: "#/components/schemas/Widget"}
  /broken/{id}:
    get:
      operationId: getBroken
      parameters: [{name: id, in: path, required: true, schema: {type: string}}]
      responses:
        "200":
          description: Synthetic widget
          content:
            application/json:
              schema: {$ref: "#/components/schemas/Widget"}
  /empty:
    head:
      operationId: headEmpty
      responses: {"204": {description: No body}}
  /widgets:
    post:
      operationId: createWidget
      responses: {"201": {description: Created}}
components:
  securitySchemes:
    bearer: {type: http, scheme: bearer}
  schemas:
    Widget:
      type: object
      required: [id, name]
      properties:
        id: {type: string}
        name: {type: string}
""")
            before = len(requests)
            run(["openapi", "generate", "contract.json", "--out", "suite.json"])
            run(["openapi", "generate", "contract.yaml", "--out", "yaml-suite.json"])
            assert len(requests) == before, "local generation must not call API operations"
            suite = json.loads((directory / "suite.json").read_text())
            yaml_suite = json.loads((directory / "yaml-suite.json").read_text())
            assert suite["suite_version"] == 1
            assert suite["contract"] == yaml_suite["contract"]
            assert suite["cases"] == yaml_suite["cases"]
            assert len(suite["cases"]) == 4
            write_case = next(case for case in suite["cases"] if case["id"] == "createWidget")
            assert write_case["blockers"], "writes must remain visible and blocked"
            original_suite = (directory / "suite.json").read_bytes()
            run(["openapi", "generate", "contract.json", "--out", "suite.json"], expected=1)
            assert (directory / "suite.json").read_bytes() == original_suite
            assert len(requests) == before

            # Explicit byte budgets must be recognized and enforced by this
            # executable, not merely by the source-level integration tests.
            run(["openapi", "generate", "contract.json", "--out", "too-small-input.json",
                 "--max-input-bytes", "1"], expected=1)
            run(["openapi", "generate", "contract.json", "--out", "too-small-suite.json",
                 "--max-suite-bytes", "1"], expected=1)
            assert not (directory / "too-small-input.json").exists()
            assert not (directory / "too-small-suite.json").exists()
            run(["openapi", "generate", "contract.json", "--out", "budget-suite.json",
                 "--max-input-bytes", "8388608", "--max-suite-bytes", "16777216"])
            run(["suite", "run", "budget-suite.json", "--max-input-bytes", "1"], expected=1)
            run(["suite", "run", "budget-suite.json", "--max-input-bytes", "16777216"])
            assert len(requests) == before, "local byte-budget checks must send no traffic"

            # Keep the encoded fixture small while making decoded alias bytes
            # exceed its configured budget. The rejection must precede output.
            alias_marker = "rusta-smoke-decoded-value" * 32
            alias_source = ((directory / "contract.yaml").read_text()
                            + f"x-value: &value '{alias_marker}'\nx-copies:\n"
                            + "  - *value\n" * 16)
            (directory / "aliases.yaml").write_text(alias_source)
            rejected = run(["openapi", "generate", "aliases.yaml",
                            "--out", "aliases-rejected.json", "--max-input-bytes",
                            str(len(alias_source.encode()))], expected=1)
            assert "decoded string and key byte limit" in rejected.stderr
            assert "rusta-smoke-decoded-value" not in rejected.stdout + rejected.stderr
            assert not (directory / "aliases-rejected.json").exists()
            run(["openapi", "generate", "aliases.yaml", "--out", "aliases-accepted.json",
                 "--max-input-bytes", "32768"])
            aliases = json.loads((directory / "aliases-accepted.json").read_text())
            assert aliases["contract"]["x-copies"] == [alias_marker] * 16
            run(["suite", "run", "aliases-accepted.json"])
            assert len(requests) == before, "decoded-budget checks must send no traffic"

            def expanded_definitions(prefix, keyword="allOf"):
                definitions = {"n0": {"type": "object"}}
                for level in range(1, 13):
                    reference = {"$ref": f"{prefix}/n{level - 1}"}
                    children = ([reference, reference] if keyword == "allOf"
                                else {"left": reference, "right": reference})
                    definitions[f"n{level}"] = {keyword: children}
                return definitions

            # A compact shared-reference graph must become a visible blocker,
            # and execution must refuse it before making an API request.
            expanded_contract = {
                "openapi": "3.1.0", "info": {"title": "Schema budget smoke", "version": "1"},
                "paths": {"/must-not-run": {"get": {
                    "operationId": "expandedSchema", "responses": {"200": {
                        "description": "Synthetic object", "content": {"application/json": {
                            "schema": {"$ref": "#/components/schemas/n12"},
                        }},
                    }},
                }}},
                "components": {"schemas": expanded_definitions("#/components/schemas")},
            }
            (directory / "expanded-contract.json").write_text(json.dumps(expanded_contract))
            run(["openapi", "generate", "expanded-contract.json", "--out", "expanded-suite.json"])
            expanded_suite = json.loads((directory / "expanded-suite.json").read_text())
            assert any("schema" in reason for reason in expanded_suite["cases"][0]["blockers"])
            run(["suite", "run", "expanded-suite.json", "--base-url", origin,
                 "--operation", "expandedSchema", "--execute"], expected=1)
            assert len(requests) == before, "expanded OpenAPI schemas must fail before traffic"

            run(["openapi", "generate", f"{origin}/openapi.json", "--out", "url-suite.json"])
            assert len(requests) == before + 1
            assert requests[-1][:2] == ("GET", "/openapi.json")
            assert json.loads((directory / "url-suite.json").read_text())["cases"] == suite["cases"]

            def suite_report(name, arguments, expected=0, environment=None):
                result = run(["suite", "run", "suite.json", *arguments,
                              "--output", f"{name}.json"], expected, environment=environment)
                document = json.loads((directory / f"{name}.json").read_text())
                assert document["schema_version"] == 1 and document["kind"] == "suite"
                check_identity(document["runner"])
                for key in ("source_digest", "contract_digest", "suite_digest"):
                    assert re.fullmatch(r"[0-9a-f]{64}", document[key])
                for secret in (api_token, fixture_id, reserved_fixture_id, "rusta-smoke-response-secret"):
                    assert secret not in json.dumps(document), "suite report disclosed runtime data"
                    assert secret not in result.stdout and secret not in result.stderr
                return document

            before = len(requests)
            preview = suite_report("suite-unbound", [])
            assert preview["mode"] == "preview" and preview["passed"] is None
            assert preview["executed"] is False and preview["counts"]["blocked"] == 4
            target = ["--base-url", f"{origin}/api/v1", "--auth-env", "bearer=RUSTA_SMOKE_API_TOKEN"]
            get_arguments = [*target, "--operation", "getWidget",
                             "--fixture", f"getWidget.path.id={fixture_id}"]
            preview = suite_report("suite-ready", get_arguments)
            assert preview["passed"] is None and preview["ready"] is True
            assert preview["counts"]["ready"] == 1
            assert len(requests) == before, "suite previews must send no traffic"
            run(["suite", "run", "suite.json", *target, "--operation", "createWidget",
                 "--execute"], expected=1,
                environment={"RUSTA_SMOKE_API_TOKEN": api_token})
            assert len(requests) == before, "blocked write execution must send no traffic"

            environment = {"RUSTA_SMOKE_API_TOKEN": api_token}
            success = suite_report("suite-get", [*get_arguments, "--execute"], environment=environment)
            assert success["passed"] is True and success["counts"]["passed"] == 1
            assert success["counts"]["skipped"] == 3 and success["counts"]["total"] == 4
            row = next(case for case in success["cases"] if case["id"] == "getWidget")
            assert row["checks"]["body_schema"] == "passed"
            assert len(requests) == before + 1
            assert requests[-1][:2] == ("GET", f"/api/v1/widgets/{fixture_id}")
            assert api_headers[-1] == (f"/api/v1/widgets/{fixture_id}", f"Bearer {api_token}")

            head = suite_report("suite-head", [*target, "--operation", "headEmpty", "--execute"],
                                environment=environment)
            assert head["passed"] is True and head["counts"]["passed"] == 1
            row = next(case for case in head["cases"] if case["id"] == "headEmpty")
            assert row["checks"]["body_schema"] == "not_applicable"
            reserved = suite_report("suite-reserved-fixture", [*target,
                "--operation", "getWidget", "--fixture", f"getWidget.path.id={reserved_fixture_id}",
                "--execute"], environment=environment)
            assert reserved["passed"] is True
            assert requests[-1][:2] == ("GET", reserved_fixture_path)
            failure = suite_report("suite-schema-failure", [*target, "--operation", "getBroken",
                "--fixture", f"getBroken.path.id={fixture_id}", "--execute"],
                expected=1, environment=environment)
            assert failure["passed"] is False and failure["counts"]["failed"] == 1
            row = next(case for case in failure["cases"] if case["id"] == "getBroken")
            assert row["checks"]["body_schema"] == "failed"
            assert "response_schema_mismatch" in row["reasons"]

            original = (directory / "suite-get.json").read_bytes()
            before = len(requests)
            run(["suite", "run", "suite.json", *get_arguments, "--execute",
                 "--output", "suite-get.json"], expected=1, environment=environment)
            assert len(requests) == before, "existing suite report must fail before traffic"
            assert (directory / "suite-get.json").read_bytes() == original
            assert not any(method == "POST" and path.startswith("/api/")
                           for method, path, _ in requests)

            # Generated suites bind individual cookie values, separately from
            # authored workloads' complete header bindings below.
            cookie_contract = {
                "openapi": "3.1.0", "info": {"title": "Cookie smoke", "version": "1"},
                "security": [{"session": [], "proof": []}],
                "components": {"securitySchemes": {
                    "session": {"type": "apiKey", "in": "cookie", "name": "session"},
                    "proof": {"type": "apiKey", "in": "cookie", "name": "proof"},
                }},
                "paths": {f"/suite-cookie/{user}": {"get": {
                    "operationId": f"cookie{user.title()}", "responses": {
                        "200": {"description": "Owned resource", "content": {"application/json": {
                            "schema": {"type": "object", "required": ["owner"],
                                       "properties": {"owner": {"const": user}}},
                        }}},
                        "401": {"description": "Unknown or revoked session"},
                        "403": {"description": "Another user's resource"},
                    },
                }} for user in suite_cookies},
            }
            (directory / "cookie-contract.json").write_text(json.dumps(cookie_contract))
            run(["openapi", "generate", "cookie-contract.json", "--out", "cookie-suite.json"])
            cookie_target = ["--base-url", origin,
                             "--auth-env", "session=RUSTA_SMOKE_SUITE_COOKIE",
                             "--auth-env", "proof=RUSTA_SMOKE_SUITE_PROOF"]
            cookie_secrets = (*suite_cookies.values(), suite_proof,
                              "rusta-cookie-response-secret", "rusta-cookie-revoked",
                              "rusta-cookie-malformed; injected=value")

            def cookie_report(name, operation, value, expected=0, execute=True):
                cookie_env = {"RUSTA_SMOKE_SUITE_COOKIE": value,
                              "RUSTA_SMOKE_SUITE_PROOF": suite_proof if execute else None}
                result = run(["suite", "run", "cookie-suite.json", *cookie_target,
                              "--operation", operation, *(["--execute"] if execute else []),
                              "--output", f"{name}.json"], expected, environment=cookie_env)
                document = json.loads((directory / f"{name}.json").read_text())
                check_identity(document["runner"])
                assert document["schema_version"] == 1 and document["kind"] == "suite"
                assert document["executed"] is execute
                evidence = result.stdout + result.stderr + json.dumps(document)
                for secret in cookie_secrets:
                    assert secret not in evidence, "cookie report disclosed runtime data"
                    assert secret not in (directory / "cookie-suite.json").read_text()
                for binding in ("RUSTA_SMOKE_SUITE_COOKIE", "RUSTA_SMOKE_SUITE_PROOF"):
                    assert binding not in evidence, "cookie report disclosed a runtime binding"
                return document

            before = len(requests)
            for index, value in enumerate((None, "rusta-cookie-malformed; injected=value")):
                preview = cookie_report(f"cookie-preview-{index}", "cookieAlice", value, execute=False)
                assert preview["ready"] is True and preview["passed"] is None
            assert len(requests) == before, "cookie preview must not read secrets or send traffic"

            for value in (None, "", "rusta-cookie-malformed; injected=value"):
                rejected = run(["suite", "run", "cookie-suite.json", *cookie_target,
                                "--operation", "cookieAlice", "--execute"], expected=1,
                               environment={"RUSTA_SMOKE_SUITE_COOKIE": value,
                                            "RUSTA_SMOKE_SUITE_PROOF": suite_proof})
                for secret in cookie_secrets:
                    assert secret not in rejected.stdout + rejected.stderr
            assert len(requests) == before, "invalid cookie bindings must fail before traffic"

            for user, value in suite_cookies.items():
                success = cookie_report(f"cookie-{user}", f"cookie{user.title()}", value)
                assert success["passed"] is True and success["counts"]["passed"] == 1
                assert success["counts"]["selected"] == 1 and success["counts"]["skipped"] == 1
                assert suite_cookie_headers[-1] == (f"/suite-cookie/{user}",
                                                    [f"proof={suite_proof}; session={value}"])
            for name, value, status in (("revoked", "rusta-cookie-revoked", 401),
                                        ("wrong-user", suite_cookies["bob"], 403)):
                denied = cookie_report(f"cookie-{name}", "cookieAlice", value, expected=1)
                row = next(case for case in denied["cases"] if case["id"] == "cookieAlice")
                assert denied["passed"] is False and denied["counts"]["failed"] == 1
                assert row["status"] == status and row["checks"]["status"] == "failed"
            assert len(requests) == before + 4

            # Exercise the separate workload CLI from the packaged executable.
            # One offered request per group/phase keeps counts exact without a timing
            # or service-capacity claim, while sharing the transport across actors.
            workload = {
                "workload_version": 1,
                "actors": {
                    "authenticated": {"headers_env": {
                        "Cookie": "RUSTA_SMOKE_WORKLOAD_COOKIE",
                        "X-CSRF-Token": "RUSTA_SMOKE_WORKLOAD_CSRF",
                    }},
                    "anonymous": {},
                },
                "requests": {
                    "allowedRead": {
                        "method": "GET", "path": workload_path, "expect_status": 200,
                        "response_schema": {"type": "object", "required": ["ok"],
                                            "properties": {"ok": {"const": True}}},
                    },
                    "deniedRead": {
                        "method": "GET", "path": workload_path, "expect_status": 401,
                        "response_schema": {"type": "object", "required": ["denied"],
                                            "properties": {"denied": {"const": True}}},
                    },
                },
                "groups": {
                    "allowed": {"actors": ["authenticated"], "max_in_flight": 1,
                                "requests": ["allowedRead"]},
                    "denied": {"actors": ["anonymous"], "max_in_flight": 1,
                               "requests": ["deniedRead"]},
                },
                "phases": [{"name": name, "duration_ms": 250,
                            "rates": {"allowed": 1, "denied": 1}}
                           for name in ("first", "second")],
                "max_in_flight": 2, "timeout_ms": 2000,
                "drain_timeout_ms": 2000, "max_start_lag_ms": 500,
                "thresholds": [{"metric": "error_rate", "maximum": 0},
                               {"metric": "unsent_rate", "maximum": 0}],
                "evidence": {"max_records": 8, "max_bytes": 4096},
            }
            (directory / "workload.json").write_text(json.dumps(workload))
            workload_target = ["workload", "run", "workload.json", "--base-url", origin]
            before = len(requests)
            preview_result = run([*workload_target, "--output", "workload-preview.json"],
                                 environment={"RUSTA_SMOKE_WORKLOAD_COOKIE": "",
                                              "RUSTA_SMOKE_WORKLOAD_CSRF": ""})
            preview = json.loads((directory / "workload-preview.json").read_text())
            assert json.loads(preview_result.stdout) == preview
            assert preview["schema_version"] == 2 and preview["kind"] == "workload"
            assert preview["workload_version"] == 1 and preview["mode"] == "preview"
            assert preview["executed"] is False and preview["passed"] is None
            assert preview["verdict"] == "preview"
            assert preview["runtime_secrets_loaded"] is False
            assert preview["planned_requests"] == 4
            check_identity(preview["runner"])
            assert len(requests) == before, "workload preview must send no traffic"

            workload_environment = {"RUSTA_SMOKE_WORKLOAD_COOKIE": workload_cookie,
                                    "RUSTA_SMOKE_WORKLOAD_CSRF": workload_csrf}

            # Check expanded references and cached nonproductive cycles through
            # preview and execution, with setup present to catch early traffic.
            unsupported_schemas = {
                keyword: {"$defs": expanded_definitions("#/$defs", keyword),
                          "$ref": "#/$defs/n12"}
                for keyword in ("allOf", "dependencies")
            }
            unsupported_schemas["cached-cycle"] = {
                "$defs": {
                    "A": {"properties": {"next": {"$ref": "#/$defs/B"}},
                          "allOf": [{"$ref": "#/$defs/B"}]},
                    "B": {"$ref": "#/$defs/A"},
                },
                "$ref": "#/$defs/A",
            }
            for name, schema in unsupported_schemas.items():
                expanded_workload = json.loads(json.dumps(workload))
                expanded_workload["requests"]["deniedRead"]["response_schema"] = schema
                expanded_workload["setup"] = [{"actor": "anonymous", "request": "deniedRead"}]
                filename = f"unsupported-{name}.plan.json"
                (directory / filename).write_text(json.dumps(expanded_workload))
                for execute in (False, True):
                    output = f"unsupported-{name}-{execute}.report.json"
                    arguments = ["workload", "run", filename, "--base-url", origin,
                                 "--operation", "allowedRead", "--operation", "deniedRead",
                                 "--output", output]
                    if execute:
                        arguments.append("--execute")
                    rejected = run(arguments, expected=1, environment=workload_environment)
                    assert "response_schema_unsupported" in rejected.stderr, rejected.stderr
                    assert not (directory / output).exists()
                    assert len(requests) == before, "unsupported schemas must fail before setup or load"

            workload_arguments = [*workload_target, "--operation", "allowedRead",
                                  "--operation", "deniedRead", "--execute",
                                  "--output", "workload-report.json"]
            workload_result = run(workload_arguments, environment=workload_environment)
            workload_report = json.loads((directory / "workload-report.json").read_text())
            assert json.loads(workload_result.stdout) == workload_report
            assert workload_report["schema_version"] == 2
            assert workload_report["kind"] == "workload" and workload_report["workload_version"] == 1
            assert workload_report["mode"] == "execute" and workload_report["executed"] is True
            assert workload_report["passed"] is True and workload_report["verdict"] == "pass"
            assert workload_report["generator"] == {"limited": False, "scheduler_late_unsent": 0}
            check_identity(workload_report["runner"])
            counts = workload_report["counts"]
            for key in ("offered", "started", "completed", "passed", "complete_http_responses"):
                assert counts[key] == 4, (key, counts)
            for key in ("failed", "cancelled", "unsent", "in_flight"):
                assert counts[key] == 0, (key, counts)
            assert workload_report["metrics"]["latency"]["samples"] == 4
            assert all(row["passed"] for row in workload_report["thresholds"])
            assert {row["request"] for row in workload_report["series"]} == {"allowedRead", "deniedRead"}
            assert {row["phase"] for row in workload_report["series"]} == {"first", "second"}
            assert all(row["metrics"]["counts"]["passed"] == 1
                       for row in workload_report["series"])
            evidence = workload_report["evidence"]
            assert evidence["complete"] is True and evidence["captured_records"] == 4
            assert evidence["dropped_records"] == 0
            assert {record["status"] for record in evidence["records"]} == {200, 401}
            assert len(requests) == before + 4
            assert all(method == "GET" and path == workload_path
                       for method, path, _ in requests[before:])
            assert set(workload_headers) == {(workload_cookie, workload_csrf), (None, None)}, (
                "workload actors must retain separate runtime headers", workload_headers
            )
            for secret in (workload_cookie, workload_csrf, workload_path, origin,
                           "RUSTA_SMOKE_WORKLOAD_COOKIE", "RUSTA_SMOKE_WORKLOAD_CSRF",
                           "rusta-workload-response-secret"):
                for document in (preview, workload_report):
                    assert secret not in json.dumps(document), "workload report disclosed runtime data"
                for result in (preview_result, workload_result):
                    assert secret not in result.stdout and secret not in result.stderr
            original = (directory / "workload-report.json").read_bytes()
            before = len(requests)
            run(workload_arguments, expected=1, environment=workload_environment)
            assert len(requests) == before, "existing workload report must fail before traffic"
            assert (directory / "workload-report.json").read_bytes() == original

            def workload_case(name, plan, expected=0, extra=(), environment=None):
                filename = f"{name}.plan.json"
                (directory / filename).write_text(json.dumps(plan))
                arguments = ["workload", "run", filename, "--base-url", origin,
                             "--execute", "--output", f"{name}.report.json"]
                for operation in plan["requests"]:
                    arguments.extend(["--operation", operation])
                result = run([*arguments, *extra], expected, environment=environment)
                document = json.loads((directory / f"{name}.report.json").read_text())
                assert document["schema_version"] == 2 and document["kind"] == "workload"
                assert document["passed"] == (expected == 0)
                assert document["verdict"] == ("pass" if expected == 0 else "fail")
                check_identity(document["runner"])
                counts = document["counts"]
                assert counts["offered"] == counts["started"] + counts["unsent"]
                assert counts["started"] == counts["completed"] + counts["cancelled"]
                assert counts["completed"] == counts["passed"] + counts["failed"]
                assert counts["in_flight"] == 0
                return result, document

            query_plan = {
                "workload_version": 1, "actors": {"reader": {}},
                "requests": {
                    "ready": {"method": "GET", "path": "/workload-query-ready", "query": [],
                              "expect_status": 200},
                    "search": {"method": "GET", "path": workload_query_path,
                               "query": workload_query_pairs, "expect_status": 200,
                               "response_schema": {"type": "object", "required": ["matched"],
                                                   "properties": {"matched": {"const": True}}}},
                },
                "groups": {"reads": {"actors": ["reader"], "max_in_flight": 1,
                                     "requests": ["search"]}},
                "setup": [{"actor": "reader", "request": "ready"}],
                "phases": [{"name": "query", "duration_ms": 100, "rates": {"reads": 1}}],
                "max_in_flight": 1, "max_start_lag_ms": 500,
                "timeout_ms": 2000, "drain_timeout_ms": 2000,
            }
            (directory / "query-preview.plan.json").write_text(json.dumps(query_plan))
            before = len(requests)
            query_preview_result = run(["workload", "run", "query-preview.plan.json",
                                        "--base-url", origin])
            query_preview = json.loads(query_preview_result.stdout)
            check_identity(query_preview["runner"])
            assert query_preview["schema_version"] == 2 and query_preview["workload_version"] == 1
            assert query_preview["passed"] is None and query_preview["executed"] is False
            assert query_preview["runtime_secrets_loaded"] is False
            assert len(requests) == before, "query preview must send no setup or load traffic"
            query_result, query_report = workload_case("workload-query", query_plan)
            assert query_report["counts"]["offered"] == query_report["counts"]["passed"] == 1
            assert [(method, path) for method, path, _ in requests[before:]] == [
                ("GET", "/workload-query-ready"), ("GET", workload_query_wire),
            ]
            query_markers = {pair["name"] for pair in workload_query_pairs}
            query_markers.update(pair["value"] for pair in workload_query_pairs if pair["value"])
            query_markers.update((workload_query_path, workload_query_wire,
                                  "rusta-query-name%20", "rusta-query-value%20"))
            for document, result in ((query_preview, query_preview_result), (query_report, query_result)):
                evidence = json.dumps(document, ensure_ascii=False) + result.stdout + result.stderr
                for marker in query_markers:
                    assert marker not in evidence, "workload report disclosed query data"

            invalid_queries = {
                "null": None,
                "tuple-pair": [["rusta-query-invalid-private", "value-private"]],
                "empty-name": [{"name": "", "value": "rusta-query-invalid-private"}],
                "name-type": [{"name": 7, "value": "rusta-query-invalid-private"}],
                "nested-value": [{"name": "rusta-query-invalid-private", "value": ["nested-private"]}],
                "unknown-field": [{"name": "rusta-query-invalid-private", "value": "value-private",
                                   "extra": "rusta-query-extra-private"}],
                "pair-budget": [{"name": "rusta-query-invalid-private", "value": ""}] * 33,
                "name-budget": [{"name": "rusta-query-invalid-private" + "n" * 128, "value": ""}],
                "value-budget": [{"name": "rusta-query-invalid-private", "value": "v" * 4097}],
                "encoded-budget": [{"name": "rusta-query-invalid-private", "value": "é" * 2048}],
            }
            before = len(requests)
            for name, query in invalid_queries.items():
                invalid = json.loads(json.dumps(query_plan))
                invalid["requests"]["search"]["query"] = query
                filename = f"query-invalid-{name}.plan.json"
                (directory / filename).write_text(json.dumps(invalid))
                for execute in (False, True):
                    output = f"query-invalid-{name}-{execute}.report.json"
                    rejected = run(["workload", "run", filename, "--base-url", origin,
                                    "--operation", "ready", "--operation", "search",
                                    *(["--execute"] if execute else []), "--output", output], expected=1)
                    assert not (directory / output).exists()
                    assert len(requests) == before, "invalid queries must fail before setup or load"
                    for marker in ("rusta-query-invalid-private", "nested-private", "value-private",
                                   "rusta-query-extra-private", "é", "v" * 4097):
                        assert marker not in rejected.stdout + rejected.stderr

            tenant_types = {"case": "string", "view": "string", "tenants": "array"}
            tenant_bindings = {
                actor: {key: f"RUSTA_SMOKE_TENANTS_{actor.upper()}_{key.upper()}"
                        for key in ("cookie", *tenant_types)}
                for actor in tenant_actors
            }
            tenant_environment = {
                bindings[key]: json.dumps(tenant_fixtures[actor][key])
                for actor, bindings in tenant_bindings.items()
                for key in tenant_types
            }
            tenant_markers = {origin, "/tenant-cases/", "rusta-smoke-tenant-"}
            tenant_markers.update(name for bindings in tenant_bindings.values() for name in bindings.values())
            for fixture in tenant_fixtures.values():
                tenant_markers.update((fixture["cookie"], fixture["case"], fixture["view"],
                                       quote(fixture["case"], safe=""), quote(fixture["view"], safe=""),
                                       *fixture["tenants"]))

            tenant_plan = {
                "workload_version": 1,
                "actors": {
                    actor: {
                        "headers_env": {"Cookie": bindings["cookie"]},
                        "fixtures": {key: {"env": bindings[key], "type": kind}
                                     for key, kind in tenant_types.items()},
                    }
                    for actor, bindings in tenant_bindings.items()
                },
                "requests": {"read": {
                    "method": "GET",
                    "path": {"segments": ["tenant-cases", {"fixture": "case"}]},
                    "query": [{"name": "view", "value": {"fixture": "view"}}],
                    "expect_status": 200,
                    "response_schema": {
                        "type": "object", "required": ["id", "tenants"],
                        "properties": {"id": {"type": "string"},
                                       "tenants": {"type": "array", "items": {"type": "string"}}},
                    },
                    "expect_fields": [
                        {"pointer": "/id", "equals": {"fixture": "case"}},
                        {"pointer": "/tenants", "equals_set": {"fixture": "tenants"}},
                    ],
                }},
                "groups": {actor: {"actors": [actor], "max_in_flight": 1, "requests": ["read"]}
                           for actor in tenant_actors},
                "phases": [{"name": "read", "duration_ms": 500,
                            "rates": {actor: 1 for actor in tenant_actors}}],
                "max_in_flight": 2, "max_start_lag_ms": 500,
                "timeout_ms": 2000, "drain_timeout_ms": 2000,
            }

            def check_tenant_output(result, filename):
                saved = (directory / filename).read_bytes()
                assert saved == result.stdout.encode()
                for marker in tenant_markers:
                    assert marker not in result.stdout + result.stderr, "tenant fixture data leaked"

            reader_a, reader_b = tenant_actors
            report_checks = ["--report-check", f"{reader_a}/read", "--report-check", f"{reader_b}/read"]

            def check_tenant_verdict(document, overall, states):
                expected = {"verdict": overall, "checks": [
                    {"actor": actor, "operation": "read", "verdict": state,
                     "matched": int(state == "pass"), "mismatched": int(state == "fail")}
                    for actor, state in zip(tenant_actors, states)
                ]}
                assert document["check_verdict"] == expected, document["check_verdict"]

            (directory / "tenant-preview.plan.json").write_text(json.dumps(tenant_plan))
            before = len(requests)
            preview_result = run(["workload", "run", "tenant-preview.plan.json", "--base-url", origin,
                                  "--operation", "read", *report_checks, "--output", "tenant-preview.json"],
                                 environment={name: None for bindings in tenant_bindings.values()
                                              for name in bindings.values()})
            check_tenant_output(preview_result, "tenant-preview.json")
            preview = json.loads(preview_result.stdout)
            check_identity(preview["runner"])
            assert preview["schema_version"] == 2 and preview["kind"] == "workload"
            assert preview["executed"] is False and preview["runtime_secrets_loaded"] is False
            assert preview["passed"] is None and preview["planned_requests"] == 2
            assert len(requests) == before, "tenant preview must send no traffic"
            check_tenant_verdict(preview, "preview", ("preview", "preview"))

            for name, identities, passing, selected, budgeted in (
                ("matching", (reader_a, reader_b), {reader_a, reader_b}, True, False),
                ("reused", (reader_b, reader_b), {reader_b}, True, False),
                ("swapped", (reader_b, reader_a), set(), False, False),
                ("schema-only", (reader_b, reader_a), {reader_a, reader_b}, False, False),
                ("budgeted-default", (reader_b, reader_b), {reader_b}, False, True),
                ("budgeted-selected", (reader_b, reader_b), {reader_b}, True, True),
            ):
                # Keep each actor's fixture values fixed and change only the
                # credentials for the wrong-identity controls.
                environment = dict(tenant_environment)
                for actor, identity in zip(tenant_actors, identities):
                    environment[tenant_bindings[actor]["cookie"]] = tenant_fixtures[identity]["cookie"]
                plan = deepcopy(tenant_plan)
                if name == "schema-only":
                    del plan["requests"]["read"]["expect_fields"]
                if budgeted:
                    plan["thresholds"] = [{"metric": "error_rate", "maximum": 0.5}]
                before, before_tenant = len(requests), len(tenant_reads)
                case_name = f"tenant-{name}"
                result, document = workload_case(case_name, plan,
                    expected=int(len(passing) != 2 and not budgeted), environment=environment,
                    extra=report_checks if selected else ())
                check_tenant_output(result, f"{case_name}.report.json")
                seen = tenant_reads[before_tenant:]
                assert len(requests) == before + 2 and len(seen) == 2
                assert set(seen) == {
                    ("GET", tenant_targets[actor], tenant_fixtures[identity]["cookie"])
                    for actor, identity in zip(tenant_actors, identities)
                }, "each actor must send its own path and query with the selected credential"
                counts = document["counts"]
                if selected:
                    states = ["pass" if actor in passing else "fail" for actor in tenant_actors]
                    check_tenant_verdict(document, "fail" if "fail" in states else "pass", states)
                else:
                    assert "check_verdict" not in document
                assert counts["offered"] == counts["complete_http_responses"] == 2
                assert counts["passed"] == len(passing) and counts["failed"] == 2 - len(passing)
                evidence = document["evidence"]
                assert evidence["complete"] and evidence["captured_records"] == 2
                records = evidence["records"]
                assert len(records) == 2 and {row["actor"] for row in records} == set(tenant_actors)
                for row in records:
                    assert row["operation"] == "read" and row["status"] == 200
                    passed = row["actor"] in passing
                    assert row["outcome"] == ("passed" if passed else "failed")
                    assert row["reason"] == ("passed" if passed else "response_field_mismatch")

            # The failed prerequisite prevents reader_b's selected check from reaching HTTP.
            blocked = deepcopy(tenant_plan)
            blocked["requests"]["gate"] = {"method": "GET", "path": "/failure", "expect_status": 200}
            blocked["groups"][reader_b] = {"actors": [reader_b], "max_in_flight": 1,
                                          "sequence": [{"request": "gate"}, {"request": "read"}]}
            blocked["thresholds"] = [{"metric": "error_rate", "maximum": 0.5},
                                     {"metric": "unsent_rate", "maximum": 0.5}]
            environment = dict(tenant_environment)
            for actor in tenant_actors:
                environment[tenant_bindings[actor]["cookie"]] = tenant_fixtures[actor]["cookie"]
            before = len(requests)
            result, document = workload_case("tenant-unmeasured", blocked, extra=report_checks,
                                             environment=environment)
            check_tenant_output(result, "tenant-unmeasured.report.json")
            check_tenant_verdict(document, "unmeasured", ("pass", "unmeasured"))
            assert sorted((method, path) for method, path, _ in requests[before:]) == sorted([
                ("GET", tenant_targets[reader_a]), ("GET", "/failure")
            ])

            write_key = "rusta-smoke-immutable-idempotency-secret"
            write_body = b"immutable\x00rusta-smoke-body-secret\xff\n"
            write_plan = {
                "workload_version": 1, "actors": {"writer": {}},
                "requests": {"write": {
                    "method": "POST", "path": "/workload-write",
                    "body_file": "runtime-body-secret.bin",
                    "content_type": "application/octet-stream",
                    "idempotency_key_env": "RUSTA_SMOKE_WRITE_KEY", "expect_status": 200,
                }},
                "groups": {"writes": {"actors": ["writer"], "max_in_flight": 1,
                    "sequence": [{"request": "write"}, {"request": "write", "replay_of": 0}]}},
                "phases": [{"name": "replay", "duration_ms": 100, "rates": {"writes": 1}}],
                "max_in_flight": 1, "max_start_lag_ms": 500,
                "timeout_ms": 2000, "drain_timeout_ms": 2000,
            }
            (directory / "write-preview.plan.json").write_text(json.dumps(write_plan))
            before = len(requests)
            preview = json.loads(run(["workload", "run", "write-preview.plan.json"]).stdout)
            assert preview["requires_write_opt_in"] is True
            assert preview["runtime_secrets_loaded"] is False
            run(["workload", "run", "write-preview.plan.json", "--execute",
                 "--base-url", origin, "--operation", "write"], expected=1)
            assert len(requests) == before, "unapproved writes must fail before traffic"
            (directory / "runtime-body-secret.bin").write_bytes(write_body)
            result, replay = workload_case("workload-replay", write_plan,
                extra=("--allow-writes",), environment={"RUSTA_SMOKE_WRITE_KEY": write_key})
            assert replay["counts"]["offered"] == replay["counts"]["passed"] == 2
            assert replay["sequence_counts"]["offered"] == replay["sequence_counts"]["passed"] == 1
            assert workload_writes == [(write_body, write_key), (write_body, write_key)]
            for secret in (write_key, "rusta-smoke-body-secret", "runtime-body-secret.bin",
                           "RUSTA_SMOKE_WRITE_KEY", "/workload-write"):
                assert secret not in json.dumps(replay)
                assert secret not in result.stdout and secret not in result.stderr

            failed_threshold = json.loads(json.dumps(workload))
            failed_threshold["phases"] = [{"name": "threshold", "duration_ms": 100,
                                           "rates": {"allowed": 1, "denied": 1}}]
            # A zero maximum fails for every positive measured duration; this
            # checks the exit contract without asserting a host speed target.
            failed_threshold["thresholds"] = [{"metric": "max_ms", "maximum": 0}]
            _, failed = workload_case("workload-threshold-failure", failed_threshold,
                                      expected=1, environment=workload_environment)
            assert failed["counts"]["failed"] == 0
            assert failed["thresholds"][0]["reason"] == "maximum_exceeded"

            bounded_capture = json.loads(json.dumps(failed_threshold))
            bounded_capture["thresholds"] = [{"metric": "error_rate", "maximum": 0},
                                             {"metric": "unsent_rate", "maximum": 0}]
            bounded_capture["evidence"] = {"max_records": 1, "max_bytes": 4096}
            _, bounded = workload_case("workload-capture-limit", bounded_capture,
                                       environment=workload_environment)
            assert bounded["counts"]["offered"] == bounded["counts"]["passed"] == 2
            assert bounded["evidence"]["captured_records"] == 1
            assert bounded["evidence"]["dropped_records"] == 1
            assert bounded["evidence"]["complete"] is False
            assert bounded["evidence"]["retention"] == "prefix_until_first_limit"
    finally:
        server.shutdown()
        server.server_close()
        worker.join(timeout=2)
    print(f"Release smoke passed: {version}; GET, POST, duration, statuses, timeout, JSON accounting, OpenAPI JSON/YAML/URL generation and byte limits, decoded alias budgets, expanded schema preflight, previews, authenticated GET/HEAD, cookie bindings/isolation/denial, reserved path data, partial-EOF cancellation, schema failure, workload actors/phases/denial/accounting, structured query encoding/preflight/redaction, private per-actor tenant fixtures, First Signal verdicts and exit parity, fixed-rate verdicts and exit codes, header/cookie file secrets, Result lines and output placeholders, write opt-in/replay, thresholds/capture loss, redaction and output preservation")


if __name__ == "__main__":
    main()
