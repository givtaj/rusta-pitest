# Build rusta-pitest from this checkout and package it on a minimal glibc base.
#
#   docker build -t rusta-pitest .
#   docker run --rm rusta-pitest demo
#
# See docs/docker.md for mounts, networking and report files.

ARG RUST_IMAGE=rust:1-trixie
ARG RUNTIME_IMAGE=gcr.io/distroless/cc-debian13:nonroot

FROM ${RUST_IMAGE} AS build

# tini becomes PID 1 so Ctrl-C and `docker stop` reach the CLI with their
# normal meaning. rust-docs supplies the standard library license notice.
RUN apt-get update \
    && apt-get install --yes --no-install-recommends tini \
    && rm -rf /var/lib/apt/lists/* \
    && rustup component add rust-docs

WORKDIR /src
COPY . .

# Optional: limit parallel rustc jobs with --build-arg CARGO_BUILD_JOBS=4.
ARG CARGO_BUILD_JOBS

# build.rs records the Git revision when the build context is a full checkout
# (a .git directory). Without one, reports carry `git_revision: null`.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    cargo build --locked --release \
    && python3 scripts/generate-notices.py --output-dir target/notices \
    && python3 scripts/generate-notices.py --output-dir target/notices --check --offline \
    && install -D -m 0755 target/release/rusta-pitest /out/usr/local/bin/rusta-pitest \
    && install -D -m 0755 /usr/bin/tini-static /out/usr/local/bin/tini \
    && install -D -m 0644 -t /out/usr/share/doc/rusta-pitest \
        LICENSE \
        target/notices/THIRD-PARTY-NOTICES.txt \
        target/notices/THIRD-PARTY-MANIFEST.json \
        target/notices/RUST-STDLIB-LICENSE.html \
    && install -D -m 0644 /usr/share/doc/tini/copyright /out/usr/share/doc/tini/copyright \
    && mkdir -p /work/examples \
    && cp examples/* /work/examples/

FROM ${RUNTIME_IMAGE}

COPY --from=build /out/ /
# The bundled examples sit in the working directory, so README commands such
# as `workload run examples/workload.json` work unchanged. Mounting your own
# folder at /work replaces them.
COPY --from=build --chown=65532:65532 /work /work
WORKDIR /work

ARG VERSION=""
ARG REVISION=""
LABEL org.opencontainers.image.title="rusta-pitest" \
      org.opencontainers.image.description="A small CLI for testing and benchmarking HTTP APIs" \
      org.opencontainers.image.source="https://github.com/givtaj/rusta-pitest" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}"

USER 65532:65532
# Workload and capacity runs drain cleanly on SIGINT.
STOPSIGNAL SIGINT
ENTRYPOINT ["/usr/local/bin/tini", "--", "/usr/local/bin/rusta-pitest"]
# With no arguments the CLI opens an interactive wizard; show help instead.
CMD ["--help"]
