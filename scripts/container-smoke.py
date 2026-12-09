#!/usr/bin/env python3
"""Exercise a locally built rusta-pitest container image.

Every container runs with networking disabled, a read-only root filesystem and
no capabilities. Nothing is pulled, published or sent outside the container.
"""

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import time

HARDENING = ["--pull=never", "--network", "none", "--read-only", "--cap-drop=ALL",
             "--security-opt=no-new-privileges"]
BINARY = "/usr/local/bin/rusta-pitest"
ENTRYPOINT = ["/usr/local/bin/tini", "-s", "--", BINARY]
REQUIRED_FILES = {
    "usr/local/bin/rusta-pitest",
    "usr/local/bin/tini",
    "usr/share/doc/rusta-pitest/LICENSE",
    "usr/share/doc/rusta-pitest/THIRD-PARTY-NOTICES.txt",
    "usr/share/doc/rusta-pitest/THIRD-PARTY-MANIFEST.json",
    "usr/share/doc/rusta-pitest/RUST-STDLIB-LICENSE.html",
    "usr/share/doc/tini/copyright",
    "etc/ssl/certs/ca-certificates.crt",
    "work/examples/workload.json",
}
SHELLS = {"sh", "bash", "dash", "ash", "busybox"}


def require(condition, message):
    if not condition:
        raise SystemExit(f"container smoke failed: {message}")


def docker(*args, timeout=120):
    return subprocess.run(["docker", *args], capture_output=True, text=True, timeout=timeout)


def checked(*args, timeout=120):
    result = docker(*args, timeout=timeout)
    require(result.returncode == 0, f"docker {' '.join(args[:2])}: {result.stderr.strip()}")
    return result.stdout.strip()


def stop(container):
    """Stop a detached container; return the seconds it took and its exit code."""
    try:
        started = time.monotonic()
        checked("stop", "-t", "20", container)
        seconds = time.monotonic() - started
        return seconds, json.loads(checked("inspect", container))[0]["State"]["ExitCode"]
    finally:
        docker("rm", "--force", container)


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
        manifest = (Path(__file__).resolve().parents[1] / "Cargo.toml").read_text()
        package = manifest.split("[package]", 1)[1].split("\n[", 1)[0]
        version = re.search(r'^version\s*=\s*"([^"\n]+)"\s*$', package, re.MULTILINE).group(1)

    def run(*cli_args, options=()):
        return docker("run", "--rm", *HARDENING, *options, image, *cli_args)

    config = json.loads(checked("image", "inspect", image))[0]["Config"]
    require(config["User"] == "65532:65532", f"image user is {config['User']!r}")
    require(config["Entrypoint"] == ENTRYPOINT, f"entrypoint is {config['Entrypoint']!r}")
    require(config["Cmd"] == ["--help"] and config["WorkingDir"] == "/work", "unexpected command or workdir")
    require(config.get("StopSignal") == "SIGINT", "stop signal is not SIGINT")

    # The runtime has no shell, so list the filesystem from a stopped container.
    container = checked("create", "--pull=never", image)
    try:
        exported = subprocess.run(["docker", "export", container], capture_output=True, timeout=120, check=True)
    finally:
        checked("rm", container)
    with tarfile.open(fileobj=io.BytesIO(exported.stdout)) as filesystem:
        members = {(member.name[2:] if member.name.startswith("./") else member.name): member
                   for member in filesystem.getmembers()}
    files = {name for name, member in members.items() if member.isfile()}
    require(REQUIRED_FILES <= files, f"missing files: {sorted(REQUIRED_FILES - files)}")
    shells = sorted(name for name in members if name.rsplit("/", 1)[-1] in SHELLS)
    require(not shells, f"runtime unexpectedly has a shell: {shells}")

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

        # A stop is an interrupt. An open-loop run handles it: it cancels the
        # remaining offers and still writes its report. Port 9 on the
        # container's own loopback refuses connections, so each request fails.
        container = checked("run", "--detach", *HARDENING, *mount, image, "get", "http://127.0.0.1:9/",
                            "--rate", "1", "--duration-secs", "30", "--output", "interrupted.json")
        time.sleep(2)
        seconds, exit_code = stop(container)
        interrupted = Path(folder) / "interrupted.json"
        require(seconds < 10 and exit_code == 1, f"interrupted run: stop took {seconds:.1f}s, exit {exit_code}")
        require(interrupted.is_file() and json.loads(interrupted.read_text())["interrupted"] is True,
                "an interrupted run did not save its report")

    # The wizard waits on stdin and installs no signal handler. As PID 1 it
    # would ignore the stop until Docker kills it; behind tini it ends at once.
    container = checked("run", "--detach", "--interactive", *HARDENING, image, "wizard")
    time.sleep(1)
    seconds, exit_code = stop(container)
    require(seconds < 10 and exit_code == 130, f"waiting wizard: stop took {seconds:.1f}s, exit {exit_code}")

    print(f"Container smoke passed for {image}: rusta-pitest {version} "
          f"{runner['target']} revision={runner['git_revision']}")


if __name__ == "__main__":
    main()
