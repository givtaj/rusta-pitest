#!/usr/bin/env python3
"""Exercise a locally built rusta-pitest container image.

Every container runs with a read-only root filesystem and no capabilities.
All but one also run with networking disabled; that one reaches only a
listener this script opens on this machine's loopback address. Nothing is
pulled or published.
"""

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import re
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import threading
import time

HARDENING = ["--pull=never", "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges"]
OFFLINE = [*HARDENING, "--network", "none"]
BINARY = "/usr/local/bin/rusta-pitest"
ENTRYPOINT = ["/usr/bin/tini", "-s", "--", BINARY]
REQUIRED_FILES = {
    "usr/local/bin/rusta-pitest",
    "usr/bin/tini",
    "usr/share/doc/rusta-pitest/LICENSE",
    "usr/share/doc/rusta-pitest/THIRD-PARTY-NOTICES.txt",
    "usr/share/doc/rusta-pitest/THIRD-PARTY-MANIFEST.json",
    "usr/share/doc/rusta-pitest/RUST-STDLIB-LICENSE.html",
    "usr/share/doc/tini/copyright",
    "var/lib/dpkg/status.d/tini",
    "etc/ssl/certs/ca-certificates.crt",
}
SHELLS = {"sh", "bash", "dash", "ash", "busybox"}
ROOT = Path(__file__).resolve().parents[1]
STARTED = []


def require(condition, message):
    if not condition:
        # Printed here, not on exit, so that it shows before the cleanup runs.
        print(f"container smoke failed: {message}", file=sys.stderr, flush=True)
        raise SystemExit(1)


def docker(*args, timeout=120, text=True):
    try:
        return subprocess.run(["docker", *args], capture_output=True, text=text, timeout=timeout)
    except subprocess.TimeoutExpired:
        require(False, f"docker {args[0]} did not finish in {timeout} s")
    except FileNotFoundError:
        require(False, "the docker command was not found")


def checked(*args):
    result = docker(*args)
    require(result.returncode == 0, f"docker {args[0]}: {result.stderr.strip()}")
    return result.stdout.strip()


def named():
    """Name the next container so that the cleanup at the end can remove it."""
    STARTED.append(f"rusta-smoke-{os.getpid()}-{len(STARTED)}")
    return ["--name", STARTED[-1]]


def start(*args):
    """Start a detached container that is allowed 30 seconds to stop; return its name."""
    checked("run", "--detach", *named(), "--stop-timeout", "30", *args)
    return STARTED[-1]


def stop(container):
    """Run a plain `docker stop`; return the seconds it took and the exit code."""
    started = time.monotonic()
    checked("stop", container)
    seconds = time.monotonic() - started
    return seconds, json.loads(checked("inspect", container))[0]["State"]["ExitCode"]


class SilentListener:
    """Accept connections on this machine's loopback address and never answer."""

    def __init__(self):
        self.server = socket.create_server(("127.0.0.1", 0))
        self.port = self.server.getsockname()[1]
        self.connections = []
        self.reached = threading.Event()
        threading.Thread(target=self.accept, daemon=True).start()

    def accept(self):
        while True:
            try:
                connection, _ = self.server.accept()
            except OSError:
                return
            self.connections.append(connection)
            self.reached.set()


def host_loopback():
    """Return the `docker run` options and host name that reach this machine's loopback."""
    engine = checked("info", "--format", "{{.OperatingSystem}}")
    if platform.system() == "Linux" and "Docker Desktop" not in engine:
        return ["--network", "host"], "127.0.0.1"
    return [], "host.docker.internal"


def committed_examples():
    """Return the examples an image build takes: those of the commit, or those on disk without Git."""
    def git(*args, text):
        return subprocess.run(["git", "-C", str(ROOT), *args], capture_output=True, text=text)

    try:
        # Ask Git only when this checkout is the repository, not a folder inside another one.
        prefix = git("rev-parse", "--show-prefix", text=True)
        if prefix.returncode == 0 and not prefix.stdout.strip():
            archive = git("archive", "HEAD", "examples", text=False)
            if archive.returncode == 0:
                with tarfile.open(fileobj=io.BytesIO(archive.stdout)) as tree:
                    return {member.name: tree.extractfile(member).read()
                            for member in tree.getmembers() if member.isfile()}
    except OSError:
        pass
    return {path.relative_to(ROOT).as_posix(): path.read_bytes()
            for path in (ROOT / "examples").rglob("*") if path.is_file() and path.name != ".DS_Store"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image")
    parser.add_argument("--expected-version")
    parser.add_argument("--expected-revision")
    parser.add_argument("--require-clean", action="store_true")
    args = parser.parse_args()
    image = args.image
    version = args.expected_version
    if version is None:
        manifest = (ROOT / "Cargo.toml").read_text()
        package = manifest.split("[package]", 1)[1].split("\n[", 1)[0]
        version = re.search(r'^version\s*=\s*"([^"\n]+)"\s*$', package, re.MULTILINE).group(1)

    def run(*cli_args, options=()):
        return docker("run", "--rm", *named(), *OFFLINE, *options, image, *cli_args)

    config = json.loads(checked("image", "inspect", image))[0]["Config"]
    require(config["User"] == "65532:65532", f"image user is {config['User']!r}")
    require(config["Entrypoint"] == ENTRYPOINT, f"entrypoint is {config['Entrypoint']!r}")
    require(config["Cmd"] == ["--help"] and config["WorkingDir"] == "/work", "unexpected command or workdir")
    require(config.get("StopSignal") == "SIGINT", "stop signal is not SIGINT")

    # The runtime has no shell, so list the filesystem from a stopped container.
    checked("create", *named(), "--pull=never", image)
    exported = docker("export", STARTED[-1], text=False)
    require(exported.returncode == 0, f"docker export: {exported.stderr.decode(errors='replace').strip()}")
    with tarfile.open(fileobj=io.BytesIO(exported.stdout)) as filesystem:
        members = {(member.name[2:] if member.name.startswith("./") else member.name): member
                   for member in filesystem.getmembers()}
        bundled = {name[len("work/"):]: filesystem.extractfile(member).read()
                   for name, member in members.items() if member.isfile() and name.startswith("work/")}
    files = {name for name, member in members.items() if member.isfile()}
    require(REQUIRED_FILES <= files, f"missing files: {sorted(REQUIRED_FILES - files)}")
    shells = sorted(name for name in members if name.rsplit("/", 1)[-1] in SHELLS)
    require(not shells, f"runtime unexpectedly has a shell: {shells}")
    # The working directory holds the committed examples and nothing else.
    examples = committed_examples()
    require(bundled.keys() == examples.keys(),
            f"bundled examples: missing {sorted(examples.keys() - bundled.keys())}, "
            f"unexpected {sorted(bundled.keys() - examples.keys())}")
    changed = sorted(name for name in examples if bundled[name] != examples[name])
    require(not changed, f"bundled examples differ from this checkout: {changed}")

    default = run()
    require(default.returncode == 0 and "Usage:" in default.stdout, "default command did not print help")
    reported = run("--version")
    require(reported.stdout.strip() == f"rusta-pitest {version}", f"version is {reported.stdout.strip()!r}")

    passing = run("demo")
    require(passing.returncode == 0 and passing.stdout.startswith("PASS"), f"demo: {passing.stdout}{passing.stderr}")
    failing = run("demo", "--expect-status", "204")
    require(failing.returncode == 1 and failing.stdout.startswith("FAIL"), "demo mismatch did not exit 1")
    # Under Docker's own init the bundled tini is not PID 1 and must stay quiet.
    nested = run("demo", options=["--init"])
    require(nested.returncode == 0 and "tini" not in nested.stderr.lower(), f"demo under --init: {nested.stderr}")

    preview = run("workload", "run", "examples/workload.json")
    require(preview.returncode == 0, f"bundled workload preview: {preview.stderr}")
    plan = json.loads(preview.stdout)
    require(plan["executed"] is False and plan["passed"] is None and plan["planned_requests"] == 32,
            "bundled workload preview changed")

    # A mounted folder, written as the calling user, keeps reports on the host.
    with tempfile.TemporaryDirectory(prefix="rusta-container-smoke-") as folder:
        mount = ["--user", f"{os.getuid()}:{os.getgid()}", "--volume", f"{folder}:/work"]
        saved = run("demo", "--output", "report.json", options=mount)
        path = Path(folder) / "report.json"
        require(saved.returncode == 0 and path.is_file(), f"report was not saved: {saved.stderr}")
        require(path.stat().st_uid == os.getuid(), "report is not owned by the calling user")
        report = json.loads(path.read_text())
        runner = report["runner"]
        require(report["passed"] is True and runner["version"] == version, "unexpected report")
        require(runner["target"].endswith("-unknown-linux-gnu"), f"target is {runner['target']!r}")
        if args.expected_revision:
            require(runner["git_revision"] == args.expected_revision, f"revision is {runner['git_revision']!r}")
        if args.require_clean:
            require(runner["source_dirty"] is False, "image was built from modified sources")
        before = hashlib.sha256(path.read_bytes()).hexdigest()
        again = run("demo", "--output", "report.json", options=mount)
        require(again.returncode != 0 and hashlib.sha256(path.read_bytes()).hexdigest() == before,
                "an existing report was not preserved")

        # A stop is an interrupt, and an open-loop run answers it with a drain:
        # it offers nothing more, waits for the requests in flight and still
        # writes its report. The listener never answers, so each request stays
        # in flight for its 5-second timeout and the stop has to outlast it.
        listener = SilentListener()
        network, host = host_loopback()
        container = start(*HARDENING, *network, *mount, image, "get", f"http://{host}:{listener.port}/",
                          "--rate", "1", "--duration-secs", "60", "--output", "interrupted.json")
        if not listener.reached.wait(15):
            output = docker("logs", container)
            require(False, f"the run did not reach {host}:{listener.port} on this machine, so no drain was "
                           f"tested: {(output.stdout + output.stderr).strip() or 'no output from the run'}")
        time.sleep(1)
        seconds, exit_code = stop(container)
        require(exit_code == 1 and seconds < 20, f"draining run: stop took {seconds:.1f}s, exit {exit_code}")
        interrupted = Path(folder) / "interrupted.json"
        require(interrupted.is_file(), "an interrupted run did not save its report")
        drained = json.loads(interrupted.read_text())
        require(drained["interrupted"] is True, "the report of a stopped run is not marked interrupted")
        # A request in flight ends at its own timeout or, at the latest, when the drain does.
        reasons = drained["counts"]["reasons"]
        require(seconds >= 2 and reasons.get("timeout", 0) + reasons.get("drain_timeout", 0) >= 1,
                f"the stop did not wait for a request in flight: it took {seconds:.1f}s with {reasons}")

    # The wizard waits on stdin and installs no signal handler. As PID 1 it
    # would ignore the stop until Docker kills it; behind tini it ends at once.
    container = start("--interactive", *OFFLINE, image, "wizard")
    time.sleep(1)
    seconds, exit_code = stop(container)
    require(seconds < 10 and exit_code == 130, f"waiting wizard: stop took {seconds:.1f}s, exit {exit_code}")

    print(f"Container smoke passed for {image}: rusta-pitest {version} "
          f"{runner['target']} revision={runner['git_revision']}")


if __name__ == "__main__":
    # A termination or hang-up also has to reach the cleanup below.
    for number in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, lambda received, frame: sys.exit(128 + received))
    try:
        main()
    finally:
        if STARTED:
            try:
                subprocess.run(["docker", "rm", "--force", *STARTED], capture_output=True, timeout=60)
            except (OSError, subprocess.TimeoutExpired):
                print(f"could not remove containers: {' '.join(STARTED)}", file=sys.stderr)
