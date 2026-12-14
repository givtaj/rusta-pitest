# Build rusta-pitest from this checkout and package it on a minimal glibc base.
#
#   docker build -t rusta-pitest .
#   docker run --rm rusta-pitest demo
#
# See docs/docker.md for mounts, networking and report files.

ARG RUST_IMAGE=rust:1-slim-trixie
ARG RUNTIME_IMAGE=gcr.io/distroless/cc-debian13:nonroot

FROM ${RUST_IMAGE} AS build

# git lets build.rs record the source revision and lets the build read the
# committed examples; python3 runs the notice generator. tini becomes PID 1 so
# Ctrl-C and `docker stop` reach the CLI with their normal meaning. rust-docs
# supplies the standard library license notice; the rest of that component,
# about 900 MB of HTML, is removed again here.
RUN apt-get update \
    && apt-get install --yes --no-install-recommends git python3 tini \
    && rm -rf /var/lib/apt/lists/* \
    && rustup component add rust-docs \
    && rm -rf "$(rustc --print sysroot)/share/doc/rust/html"

# Optional: limit parallel rustc jobs with --build-arg CARGO_BUILD_JOBS=4.
ARG CARGO_BUILD_JOBS

# The build context is mounted read-only for this step and is never stored in
# a layer. build.rs records the Git revision when the context is a full
# checkout (a .git directory); otherwise reports carry `git_revision: null`.
#
# The examples come first, so that a checkout Git cannot read stops the build
# before the compile. When the binary records a revision they are the ones
# committed in it, whatever the working tree holds. Without a revision they
# are the files the context has under examples/. LICENSE and the inputs of the
# notices are always read from the context as they are.
#
# tini keeps its Debian path and copyright file, and its package record goes
# where the runtime base keeps its own, so image scanners can identify it.
WORKDIR /src
RUN --mount=type=bind,target=/src \
    --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    export CARGO_TARGET_DIR=/tmp/target \
    && mkdir -p /out/work \
    && if git rev-parse --verify --quiet HEAD >/dev/null 2>&1; then \
           git -c core.autocrlf=false archive --output=/tmp/examples.tar HEAD examples \
           && tar -x -f /tmp/examples.tar -C /out/work; \
       else \
           cp -R examples /out/work/; \
       fi \
    && mkdir -p /out/work/reports \
    && chmod -R u=rwX,go=rX /out/work \
    && cargo build --locked --release \
    && python3 scripts/generate-notices.py --output-dir /tmp/notices \
    && python3 scripts/generate-notices.py --output-dir /tmp/notices --check --offline \
    && install -D -m 0755 /tmp/target/release/rusta-pitest /out/usr/local/bin/rusta-pitest \
    && install -D -m 0644 -t /out/usr/share/doc/rusta-pitest \
        LICENSE \
        /tmp/notices/THIRD-PARTY-NOTICES.txt \
        /tmp/notices/THIRD-PARTY-MANIFEST.json \
        /tmp/notices/RUST-STDLIB-LICENSE.html \
    && install -D -m 0755 /usr/bin/tini /out/usr/bin/tini \
    && install -D -m 0644 /usr/share/doc/tini/copyright /out/usr/share/doc/tini/copyright \
    && mkdir -p /out/var/lib/dpkg/status.d \
    && dpkg-query --status tini > /out/var/lib/dpkg/status.d/tini \
    && rm -rf /tmp/target /tmp/notices /tmp/examples.tar

FROM ${RUNTIME_IMAGE}

COPY --from=build /out/usr/ /usr/
COPY --from=build /out/var/ /var/
# The bundled examples sit in the working directory, so README commands such
# as `workload run examples/workload.json` work unchanged. Mounting your own
# folder at /work replaces them. The empty reports folder belongs to the
# image's user, so a named volume mounted there starts out writable.
COPY --from=build --chown=65532:65532 /out/work/ /work/
WORKDIR /work

LABEL org.opencontainers.image.title="rusta-pitest" \
      org.opencontainers.image.description="A small CLI for testing and benchmarking HTTP APIs" \
      org.opencontainers.image.source="https://github.com/givtaj/rusta-pitest" \
      org.opencontainers.image.licenses="Apache-2.0"

USER 65532:65532
# Fail the build, not the first run, if the binaries cannot start on this base
# image, for example when RUNTIME_IMAGE has an older C library.
RUN ["/usr/bin/tini", "-s", "--", "/usr/local/bin/rusta-pitest", "--version"]
# Workload, capacity and --rate runs treat an interrupt as stop early and report.
STOPSIGNAL SIGINT
# -s keeps tini quiet when it is not PID 1, as under `docker run --init`.
ENTRYPOINT ["/usr/bin/tini", "-s", "--", "/usr/local/bin/rusta-pitest"]
# With no arguments the CLI opens an interactive wizard; show help instead.
CMD ["--help"]
