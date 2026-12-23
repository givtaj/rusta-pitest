# Run rusta-pitest in Docker

A published image runs the CLI without Rust, a download or a build. You can
also [build the image yourself](#build-your-own-image).

## Use the published image

A maintainer publishes images for Linux x86_64 and arm64 to the GitHub
Container Registry with the
[Container image workflow](../.github/workflows/container.yml). Pulling one
needs no build and no GitHub account.

```sh
docker run --rm ghcr.io/givtaj/rusta-pitest:latest demo
```

| Tag | What it is |
| --- | --- |
| `main` | The development branch as of the last publication, which a maintainer starts by hand |
| `sha-` and 12 characters | One published commit of `main`; it does not move |
| a version, such as `0.1.0-alpha.13` | That release tag; it is never replaced |
| `latest` | The newest published version |

Release tags up to `v0.1.0-alpha.11` have no `Dockerfile`, so versions and
`latest` start with `v0.1.0-alpha.12`. Every
published image passed the same smoke test as a local build on both
architectures, and its reports name the commit it was built from in
`runner.git_revision`.

The rest of this page writes `rusta-pitest` for the image. Either put the full
name in its place, or give the image that short name once:

```sh
docker pull ghcr.io/givtaj/rusta-pitest:latest
docker tag ghcr.io/givtaj/rusta-pitest:latest rusta-pitest
```

## Run the demo

Run the local HTTP demo. It starts a temporary server inside the container,
sends one `GET /health`, and needs no network.

```sh
docker run --rm rusta-pitest demo
```

The output starts with this line, followed by the request statistics:

```text
PASS — GET /health returned 200 (expected 200)
```

`docker run --rm rusta-pitest demo --expect-status 204` prints `FAIL` and
exits with code `1`. `docker run` returns the CLI's exit code, so the image
works as a pass/fail step in scripts and CI.

Keep `--rm` in every command. A run is one check that ends, and without
`--rm` Docker keeps a stopped container for each one, under a new random name
every time. The Run button in Docker Desktop does the same and adds one more
on each click. `docker container prune` removes stopped containers.

Arguments after the image name are the same as for the installed
`rusta-pitest`. Without arguments the image prints `--help`. The image holds
the bundled `examples/` in its working directory, so the README's workload
preview works unchanged.

```sh
docker run --rm rusta-pitest workload run examples/workload.json
```

## Check your own API

Inside a container, `127.0.0.1` is the container itself. How you reach your
service depends on where it runs.

| Your service runs | Use this URL | Extra `docker run` option |
| --- | --- | --- |
| On your machine, with Docker Desktop (macOS, Windows) | `http://host.docker.internal:PORT` | none |
| On your machine, with Docker Engine on Linux | `http://127.0.0.1:PORT` | `--network host` |
| In another container | `http://NAME:PORT` | `--network NETWORK` |
| On the internet or your LAN | its normal URL | none |

```sh
docker run --rm rusta-pitest get http://host.docker.internal:8000/health --expect-status 200
```

A service that listens only on your machine's loopback address is reachable
through `host.docker.internal` on Docker Desktop and through `--network host`
on Linux.

For a service in another container, `NAME` is that container's name or its
Compose service name, and `PORT` is the port it listens on inside its
container, not the port published on your machine. `NETWORK` is a user-defined
network that container is attached to, such as `PROJECT_default` for a Compose
project. Docker's default `bridge` network does not resolve container names.

## Use the wizard

The wizard reads your answers from the terminal, so run it with `-it`:
`docker run --rm -it rusta-pitest wizard`. Without `-it` it gets no input,
prints `Cancelled.` and exits with code `0`.

Builds newer than alpha.13 add wizard choice 0, the demo. It works in a
container as it is: its temporary server runs inside the container too.

Wizard choices 1 and 2 aim at `127.0.0.1` without asking. Choices 5 and 6
offer a `127.0.0.1` address as the default, and so do the `target` and
`profile sleepapi` commands. In a container that address is the container
itself, and the run ends with `Transport errors`. In the wizard, pick one of
choices 3 to 6 and type a URL from the table above instead of pressing Enter;
choices 5 and 6 take only the origin, such as
`http://host.docker.internal:4301`. Give the commands `--base-url` with such
an origin. With `--network host` on Linux the defaults work unchanged.

## Stop a run

Ctrl-C in the terminal that runs `docker run`, and `docker stop`, interrupt a
run as Ctrl-C does outside Docker. A workload, a capacity sweep or a `--rate`
run stops offering requests and waits for the requests in flight
([scheduling and bounds](workloads.md#scheduling-and-bounds)). It then saves
its report, if `--output` is set, and prints its result. Both are marked
interrupted, and the run exits with code `1`. Any other run ends at once with
code `130`.

`docker stop` puts a deadline on that wait and on writing the report. When
its timeout ends, Docker kills the container: the run exits with code `137`,
prints no result and leaves no report. Do not rely on the default timeout.
Docker documents 10 seconds, the Docker daemon can be configured with another
value, and a Docker Desktop install tested for this page allowed about 3
seconds.

The stop timeout has to cover two things. The wait lasts at most the plan's
`drain_timeout_ms`, or `--timeout-ms` for a `--rate` run, both 5 seconds by
default; a capacity sweep waits its `timeout_ms` plus one second. Writing the
report comes after the wait, and into a folder mounted from Docker Desktop it
can take many seconds more ([limits](#limits)). Set a generous timeout such
as 60 seconds; it costs nothing when the run ends sooner.

Give the run a name and a stop timeout when you start it:

```sh
docker run --rm --name check --stop-timeout 60 rusta-pitest get http://host.docker.internal:8000/ --rate 20 --duration-secs 60
```

Or pass the timeout when you stop the run, from a second terminal. `docker ps`
shows the name of a run that you did not name yourself.

```sh
docker stop -t 60 check
```

In Compose, set `stop_grace_period: 60s` on the service.

In alpha.13 and earlier, every signal other than an interrupt ends a run at
once without a report. That includes SIGTERM, which `docker kill -s TERM` and
`timeout` send by default; use `docker kill -s INT` or `timeout -s INT`. In
newer builds, SIGTERM stops a run as Ctrl-C does, except that a run that ends
at once exits with code `143`, not `130`. Other signals, such as SIGHUP, still
end any run at once without a report.

A run with `--output` that Docker kills, or that a signal ends before it
writes its report, leaves a `.rusta-pitest-*.tmp` file next to where the
report would have been. The file is empty or holds the start of a report; it
is never a usable one. Delete it once no run is writing to that folder: a run
in progress keeps such a file there until it finishes. In alpha.13 and earlier,
these names nearly always repeat from run to run in a container, so once 32 of
them have piled up in a folder, `--output` fails with
`could not create a temporary report`. In newer builds each name has a random
part, and leftovers do not stop a later run from saving its report.

## Save reports and read your own files

The container's working directory is `/work`. Mount a folder there to read
your plans and contracts and to keep reports. Without a mount, a report is
written inside the container and is removed with it.

```sh
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/work" \
  rusta-pitest demo --output report.json
```

`report.json` appears in the current folder. `--user` runs the CLI with your
user ID in place of the image's unprivileged user `65532`. Docker Engine on
Linux needs it: without it the CLI cannot write to your folder and `--output`
fails with `Permission denied`. With rootless Docker, use `--user 0:0`
instead: there the container's root is your own user. Docker Desktop gives
the files to you either way, so in PowerShell, which has no `id`, use
`docker run --rm -v "${PWD}:/work" rusta-pitest demo --output report.json`.

As elsewhere, `--output` never replaces an existing file. Relative paths in
arguments resolve inside the mounted folder, so `workload run my-plan.json`
reads `./my-plan.json`. Mounting your folder at `/work` hides the bundled
examples. To keep them, mount it somewhere else and write that path in the
arguments. The README's OpenAPI preview, which saves a suite for a second
command to read, becomes:

```sh
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/out" \
  rusta-pitest openapi generate examples/widgets.openapi.yaml --out /out/widgets.suite.json
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/out" \
  rusta-pitest suite run /out/widgets.suite.json
```

Pass credentials for workloads and suites with `--env NAME` (which forwards
the variable from your shell without writing its value in the command) or
`--env-file`. `docker inspect` shows those values in the container's settings.
To keep a value out of them, mount a file that holds it and set `NAME_FILE` to
the file's path inside the container instead of `NAME`; for `get` and `post`,
`--header-file` and `--cookie-file` read a file directly. The
[Compose example](#keep-a-check-you-can-rerun) does this with a Compose secret.

## Use it in Docker Compose

Add a one-shot service beside the API it checks, and wait for the API's
health check.

```yaml
services:
  api:
    image: your-api
    healthcheck:
      test: ["CMD", "curl", "-f", "http://127.0.0.1:8000/health"]
      interval: 2s
      retries: 15

  check:
    image: ghcr.io/givtaj/rusta-pitest:latest
    command: ["get", "http://api:8000/health", "--expect-status", "200"]
    depends_on:
      api:
        condition: service_healthy
```

`docker compose up --exit-code-from check` exits with the check's result and
stops the API afterwards. The health check shown needs `curl` inside your API
image; use whatever probe your image has. For a workload or a `--rate` run,
give the `check` service `stop_grace_period: 60s`, so that
[stopping it](#stop-a-run) leaves time for the report.

### Keep a check you can rerun

This setup keeps the check as one container that stays listed after it exits,
reruns the same command, keeps every report in a named volume and reads a
credential from a Compose secret instead of an environment variable. It needs
`0.1.0-alpha.13` or later.

```yaml
services:
  api:
    image: your-api
    healthcheck:
      test: ["CMD", "curl", "-f", "http://127.0.0.1:8000/health"]
      interval: 2s
      retries: 15

  check:
    image: ghcr.io/givtaj/rusta-pitest:latest
    command:
      - workload
      - run
      - /plans/orders.json
      - --execute
      - --base-url
      - http://api:8000
      - --operation
      - orders
      - --output
      - reports/orders-{time}.json
    volumes:
      - ./plans:/plans:ro
      - reports:/work/reports
    environment:
      API_COOKIE_FILE: /run/secrets/api_cookie
    secrets:
      - api_cookie
    depends_on:
      api:
        condition: service_healthy
    stop_grace_period: 60s

secrets:
  api_cookie:
    file: ./api_cookie.txt

volumes:
  reports:
```

Next to `compose.yaml`, save the plan as `plans/orders.json`. It sends one
`GET /orders` every 2 seconds for a minute with the cookie from the secret:

```json
{
  "workload_version": 1,
  "actors": {"reader": {"headers_env": {"Cookie": "API_COOKIE"}}},
  "requests": {"orders": {"method": "GET", "path": "/orders", "expect_status": 200}},
  "groups": {"checks": {"actors": ["reader"], "max_in_flight": 1, "requests": ["orders"]}},
  "phases": [{"name": "steady", "duration_ms": 60000, "rates": {"checks": 0.5}}],
  "max_in_flight": 1
}
```

Put the whole `Cookie` value, such as `session=abc123`, in `api_cookie.txt`;
a trailing line break is ignored. `API_COOKIE` itself stays unset: when a
variable is missing, the CLI reads the file that `API_COOKIE_FILE` names, so
container settings show the file's path and never the value. Compose mounts
the file as it is on disk, and the image's user `65532` must be able to read
it. If the run stops with `environment_file_unreadable`, run
`sudo chown 65532 api_cookie.txt` on Linux to keep it private to that user, or
`chmod 644 api_cookie.txt` if every account on the machine may read it. For
`get` or `post`, `--cookie-file session=/run/secrets/api_cookie` reads the
cookie's value from a secret directly, and `--header-file` does the same for a
header.

How each part behaves:

- `docker compose up --exit-code-from check` runs the check and exits with its
  result. Run the same command again to repeat the check: Compose starts the
  same `check` container again, so it stays listed in `docker compose ps -a`
  with its last exit code. A changed `compose.yaml` or a newly pulled image
  replaces the container, and its earlier logs with it.
- `{time}` in `--output` becomes the run's start in UTC, such as
  `orders-20261214T165911Z.json`, so the fixed command saves every run to a
  new file. `{run_id}` works too. Without a placeholder, the second run would
  stop because the report already exists.
- The image has an empty `/work/reports` folder owned by its user, so the named
  volume mounted there starts out writable. Reports stay in the volume when the
  container is removed. To copy them out, from the same folder:
  `docker compose cp check:/work/reports/. ./reports/`. This works while the
  container exists, running or not.
- The container's log keeps every run. Each run ends with a line such as
  `Result: PASS | run run-1797267551250-7 | started 2026-12-14 16:59:11 UTC | ended 2026-12-14 17:00:12 UTC`,
  and the report saved in the volume carries the same `run_id`. To see the
  results of every run kept in the log:
  `docker compose logs --no-log-prefix check | grep '^Result:'`.

## Build your own image

The `Dockerfile` at the root of the repository builds the CLI from source and
packages it on a small glibc base image. Build directly from GitHub, without
cloning.

```sh
docker build -t rusta-pitest https://github.com/givtaj/rusta-pitest.git#main
```

`main` is the development branch. To build a release instead, put its tag
after the `#`; release tags after `v0.1.0-alpha.11` include the `Dockerfile`.
From a clone of this repository, run `docker build -t rusta-pitest .` instead.

The build needs BuildKit, the default builder in Docker Desktop and in Docker
Engine 23.0 or later with the Buildx plugin. If the build stops with
`the --mount option requires BuildKit`, install that plugin. The first build
downloads the Rust build image and compiles the CLI. It takes a few minutes,
needs about 2.5 GB of free disk while it runs and keeps about 1.7 GB
afterwards. Later builds reuse the downloaded images and crates, but any new
commit, and any other change to `.git` or to a file the build reads, compiles
the CLI again.

## What the image contains

- `/usr/local/bin/rusta-pitest`, built with `cargo build --locked --release`
  for the build machine's architecture. Docker on Apple silicon and on arm64
  Linux produces a native arm64 image; x86_64 hosts produce amd64.
- [tini](https://github.com/krallin/tini) from Debian as the entrypoint, to
  forward signals to the CLI. You do not need `docker run --init`.
- CA certificates for HTTPS, the repository's examples in `/work/examples`,
  and the project license with third-party notices for the CLI in
  `/usr/share/doc/rusta-pitest`. tini and the base image's Debian packages
  keep their own license files under `/usr/share/doc/*/copyright`.
- No shell and no package manager. The process runs as the unprivileged user
  `65532`. The image also runs with `--read-only`, `--cap-drop=ALL` and, when
  the command needs no network, `--network none`. Under `--read-only`,
  `--output` needs a mounted folder.

Reports identify the build in `runner`. A build from a clone records the
checkout's `git_revision` and, as `source_dirty`, whether its sources were
modified. Untracked files under `src/` count as modifications, including
files that only your global Git ignore file hides, and a Windows checkout with
CRLF line endings can count as modified too. A build from a Git URL, a linked
worktree or a submodule reports `git_revision: null`; for a Git URL, add
`--build-arg BUILDKIT_CONTEXT_KEEP_GIT_DIR=1` to record the revision.
`runner.target` is `x86_64-unknown-linux-gnu` or `aarch64-unknown-linux-gnu`.
The examples in the image are those of the recorded revision. A build without
a revision takes every file it finds under `examples/`. A clone that borrows
its objects from another repository, made with `git clone --shared` or
`--reference`, does not build: Git in the builder cannot read those objects,
and the build stops before it compiles with `fatal: not a tree object`. Build
from a plain clone or from the Git URL instead.

Useful build arguments:

| Argument | Purpose |
| --- | --- |
| `CARGO_BUILD_JOBS` | Limit parallel compiler jobs, for example `4` on a shared machine |
| `RUST_IMAGE`, `RUNTIME_IMAGE` | Replace or pin the build and runtime base images |

`RUST_IMAGE` has to be a Debian-based image with `rustup`, such as the
official `rust` images. `RUNTIME_IMAGE` needs the C library of the same Debian
release or a newer one; the build runs `rusta-pitest --version` on it and
fails if the binary cannot start. Both defaults are tags that move, and Docker
reuses the copies it already has: add `--pull` to a build to fetch the current
ones, or pass an image with its digest to pin one.

## Limits

- CI builds the image and runs `scripts/container-smoke.py` against it on
  Linux x86_64 and arm64 when a pull request changes the image's build files
  or examples, and before anything is published. Other changes to the CLI
  are not tested in the image until then.
- The published image is a convenience, not a release artifact. Release
  archives remain the reference builds, and Linux arm64 is outside the
  [supported release platforms](release-policy.md#supported-release-scope).
- Docker Desktop runs containers in a virtual machine and routes traffic to
  your machine through it. Latency and throughput measured this way include
  that overhead. For numbers you intend to compare or publish, run the native
  binary, or run the container on Linux next to the service.
- Saving a report to a folder mounted from Docker Desktop is slow. In a test
  for this page a report at the default evidence limits, about 3 MB, took
  about 15 seconds to save there, and under a second inside the container.
  The run has not hung: it prints its result only after the file is saved.
  [A stop](#stop-a-run) has to allow for the save.
- Running an x86_64 image on an arm64 machine through emulation is slow enough
  to limit the load generator. Build the image on the machine that runs it.
