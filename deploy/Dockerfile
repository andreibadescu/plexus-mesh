# Release images for plexus-mesh. Build from the repository root:
#   docker build -f deploy/Dockerfile --target proxy   -t plexus-proxy:dev .
#   docker build -f deploy/Dockerfile --target control -t plexus-control:dev .
#   docker build -f deploy/Dockerfile --target echo    -t plexus-echo:dev .
FROM rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS build
SHELL ["/bin/sh", "-eu", "-c"]
# Debian packages come from a dated snapshot, so rebuilds get the same versions.
RUN printf '%s\n' \
        'Types: deb' \
        'URIs: https://snapshot.debian.org/archive/debian/20261201T000000Z' \
        'Suites: trixie trixie-updates' \
        'Components: main' \
        'Signed-By: /usr/share/keyrings/debian-archive-keyring.pgp' \
        > /etc/apt/sources.list.d/debian.sources \
    && printf 'Acquire::Check-Valid-Until "false";\n' > /etc/apt/apt.conf.d/99snapshot
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends musl-tools protobuf-compiler \
    && rm -rf /var/lib/apt/lists/*
RUN rustup target add "$(uname -m)-unknown-linux-musl"
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN target="$(uname -m)-unknown-linux-musl" \
    && cargo build --release --locked --target "$target" \
        -p plexus-proxy -p plexus-control -p plexus-echo \
    && mkdir /out \
    && cp "target/$target/release/plexus-proxy" "target/$target/release/plexus-control" \
        "target/$target/release/plexus-echo" /out/

# The proxy image also runs the iptables init container, so it needs iptables,
# and the node proxy, which needs nftables and iproute2.
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS proxy
SHELL ["/bin/sh", "-eu", "-c"]
# The slim image has no CA certificates. apt verifies packages against the
# signed Release files, so plain HTTP keeps integrity.
RUN printf '%s\n' \
        'Types: deb' \
        'URIs: http://snapshot.debian.org/archive/debian/20261201T000000Z' \
        'Suites: trixie trixie-updates' \
        'Components: main' \
        'Signed-By: /usr/share/keyrings/debian-archive-keyring.pgp' \
        > /etc/apt/sources.list.d/debian.sources \
    && printf 'Acquire::Check-Valid-Until "false";\n' > /etc/apt/apt.conf.d/99snapshot
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends iptables iproute2 nftables \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/plexus-proxy /usr/local/bin/plexus-proxy
USER 1337:1337
ENTRYPOINT ["/usr/local/bin/plexus-proxy"]

FROM scratch AS control
COPY --from=build /out/plexus-control /plexus-control
USER 65532:65532
ENTRYPOINT ["/plexus-control"]

# Test-only echo server and client.
FROM scratch AS echo
COPY --from=build /out/plexus-echo /plexus-echo
USER 65532:65532
ENTRYPOINT ["/plexus-echo"]
