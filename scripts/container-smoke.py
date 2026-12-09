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


def require(condition, message):
    if not condition:
        raise SystemExit(f"container smoke failed: {message}")


def docker(*args, timeout=120):
    return subprocess.run(["docker", *args], capture_output=True, text=True, timeout=timeout)


def checked(*args, timeout=120):
    result = docker(*args, timeout=timeout)
    require(result.returncode == 0, f"docker {' '.join(args[:2])}: {result.stderr.strip()}")
    return result.stdout.strip()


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
    require(config["Entrypoint"] == ["/usr/local/bin/tini", "--", BINARY], "unexpected entrypoint")
    require(config["Cmd"] == ["--help"] and config["WorkingDir"] == "/work", "unexpected command or workdir")
    require(config.get("StopSignal") == "SIGINT", "stop signal is not SIGINT")

    # The runtime has no shell, so list the filesystem from a stopped container.
    container = checked("create", "--pull=never", image)
    try:
        exported = subprocess.run(["docker", "export", container], capture_output=True, timeout=120, check=True)
    finally:
        checked("rm", container)
    with tarfile.open(fileobj=io.BytesIO(exported.stdout)) as filesystem:
        files = {member.name for member in filesystem.getmembers() if member.isfile()}
    require(REQUIRED_FILES <= files, f"missing files: {sorted(REQUIRED_FILES - files)}")
    require(not any(name.endswith(("/sh", "/bash")) for name in files), "runtime unexpectedly has a shell")

    default = run()
    require(default.returncode == 0 and "Usage:" in default.stdout, "default command did not print help")
    reported = run("--version")
    require(reported.stdout.strip() == f"rusta-pitest {version}", f"version is {reported.stdout.strip()!r}")

    passing = run("demo")
    require(passing.returncode == 0 and passing.stdout.startswith("PASS"), f"demo: {passing.stdout}{passing.stderr}")
    failing = run("demo", "--expect-status", "204")
    require(failing.returncode == 1 and failing.stdout.startswith("FAIL"), "demo mismatch did not exit 1")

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

    # Port 9 on the container's own loopback refuses connections. The timed run
    # would last 30 seconds; a stop must end it promptly through tini.
    container = checked("run", "--detach", *HARDENING, image, "get", "http://127.0.0.1:9/", "--duration-secs", "30")
    try:
        time.sleep(1)
        started = time.monotonic()
        checked("stop", "--time", "20", container)
        seconds = time.monotonic() - started
        state = json.loads(checked("inspect", container))[0]["State"]
    finally:
        docker("rm", "--force", container)
    require(seconds < 5 and state["ExitCode"] == 130, f"stop took {seconds:.1f}s, exit {state['ExitCode']}")

    print(f"Container smoke passed for {image}: rusta-pitest {version} "
          f"{runner['target']} revision={runner['git_revision']}")


if __name__ == "__main__":
    main()
