# Run rusta-pitest in Docker

The `Dockerfile` at the root of the repository builds the CLI from source and
packages it on a small glibc base image. You need Docker Engine 23.0 or later,
or a current Docker Desktop: the build uses BuildKit, their default builder.
Rust is not required on your machine.

No image is published to a registry yet, so you build it locally. The first
build downloads the Rust build image (about 1 GB on disk), compiles the CLI and
takes a few minutes. Later builds reuse those layers.

## Build the image and run the demo

Build directly from GitHub, without cloning.

```sh
docker build -t rusta-pitest https://github.com/givtaj/rusta-pitest.git#main
```

`main` is the development branch. The `Dockerfile` was added after
`v0.1.0-alpha.11`, so no release tag has it yet; once one does, put that tag
after the `#` to build a released version. From a clone of this repository,
run `docker build -t rusta-pitest .` instead.

Run the local HTTP demo. It starts a temporary server inside the container,
sends one `GET /health`, and needs no network.

```sh
docker run --rm rusta-pitest demo
```

```text
PASS — GET /health returned 200 (expected 200)
```

`docker run --rm rusta-pitest demo --expect-status 204` prints `FAIL` and
exits with code `1`. `docker run` returns the CLI's exit code, so the image
works as a pass/fail step in scripts and CI.

Arguments after the image name are the same as for the installed
`rusta-pitest`. Without arguments the image prints `--help`. The image holds
the bundled `examples/` in its working directory, so the README previews work
unchanged.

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
| In another container | `http://SERVICE:PORT` | `--network` naming that container's network |
| On the internet or your LAN | its normal URL | none |

```sh
docker run --rm rusta-pitest get http://host.docker.internal:8000/health --expect-status 200
```

A service that listens only on your machine's loopback address is reachable
through `host.docker.internal` on Docker Desktop and through `--network host`
on Linux.

## Use the wizard and stop a run

The wizard reads your answers from the terminal, so run it with `-it`:
`docker run --rm -it rusta-pitest wizard`.

Ctrl-C and `docker stop` interrupt a run as Ctrl-C does outside Docker. A
workload, a capacity sweep or a `--rate` run stops offering requests, drains
and still writes its report, marked interrupted
([scheduling and bounds](workloads.md#scheduling-and-bounds)). `docker stop`
kills the container 10 seconds after the interrupt. That covers the default
5-second drain; with a longer `drain_timeout_ms` or `--timeout-ms`, allow more
time, for example `docker stop -t 30 NAME`.

## Save reports and read your own files

The container's working directory is `/work`. Mount a folder there to read
your plans and contracts and to keep reports. Pass your user ID so the files
belong to you.

```sh
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/work" \
  rusta-pitest demo --output report.json
```

`report.json` appears in the current folder. As elsewhere, `--output` never
replaces an existing file. Relative paths in arguments resolve inside the
mounted folder, so `workload run my-plan.json` reads `./my-plan.json`.
Mounting your folder hides the bundled examples.

Pass credentials for workloads and suites with `--env NAME` (which forwards
the variable from your shell without writing its value in the command) or
`--env-file`.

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
    build: https://github.com/givtaj/rusta-pitest.git#main
    command: ["get", "http://api:8000/health", "--expect-status", "200"]
    depends_on:
      api:
        condition: service_healthy
```

`docker compose up --exit-code-from check` exits with the check's result and
stops the API afterwards. The health check shown needs `curl` inside your API
image; use whatever probe your image has.

## What the image contains

- `/usr/local/bin/rusta-pitest`, built with `cargo build --locked --release`
  for the build machine's architecture. Docker on Apple silicon and on arm64
  Linux produces a native arm64 image; x86_64 hosts produce amd64.
- [tini](https://github.com/krallin/tini) as the entrypoint, to forward
  signals to the CLI. You do not need `docker run --init`.
- CA certificates for HTTPS, the bundled examples in `/work/examples`, and the
  project license with third-party notices in `/usr/share/doc/rusta-pitest`.
- No shell and no package manager. The process runs as the unprivileged user
  `65532`. The image also runs with `--read-only`, `--cap-drop=ALL` and
  `--network none` when the command needs no network or writable files.

Reports identify the build in `runner`. A build from a clone records the
checkout's `git_revision` and whether its sources were modified. A build from
a Git URL reports `git_revision: null` unless you add
`--build-arg BUILDKIT_CONTEXT_KEEP_GIT_DIR=1`. `runner.target` is
`x86_64-unknown-linux-gnu` or `aarch64-unknown-linux-gnu`.

Useful build arguments:

| Argument | Purpose |
| --- | --- |
| `CARGO_BUILD_JOBS` | Limit parallel compiler jobs, for example `4` on a shared machine |
| `RUST_IMAGE`, `RUNTIME_IMAGE` | Replace or pin the build and runtime base images |

## Limits

- CI builds the image and runs `scripts/container-smoke.py` against it on
  Linux x86_64 for every change. The arm64 build is checked by hand on Docker
  Desktop for Apple silicon.
- The image is not a release artifact. Release archives remain the reference
  builds, and Linux arm64 is outside the
  [supported release platforms](release-policy.md#supported-release-scope).
- Docker Desktop runs containers in a virtual machine and routes traffic to
  your machine through it. Latency and throughput measured this way include
  that overhead. For numbers you intend to compare or publish, run the native
  binary, or run the container on Linux next to the service.
- Running an x86_64 image on an arm64 machine through emulation is slow enough
  to limit the load generator. Build the image on the machine that runs it.
