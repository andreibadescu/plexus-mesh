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
    && apt-get install -y --no-install-recommends curl musl-tools protobuf-compiler xz-utils \
    && rm -rf /var/lib/apt/lists/*
RUN rustup target add "$(uname -m)-unknown-linux-musl"
# cargo-auditable records each binary's crates in it, so the image scans and
# SBOMs list them and check them for known vulnerabilities.
RUN case "$(uname -m)" in \
        aarch64) sum=3a84e9242f1309e519e7eeb941e08c7857ca62ce663913c222a73481120461a5 ;; \
        x86_64) sum=6de0005fc0d414551da45d679bca258565d521ff8ee51c9da10ceed6b957a033 ;; \
        *) echo 'Unsupported architecture' >&2; exit 1 ;; \
    esac \
    && name="cargo-auditable-$(uname -m)-unknown-linux-musl" \
    && curl -fsSL --proto '=https' --tlsv1.2 -o /tmp/auditable.tar.xz \
        "https://github.com/rust-secure-code/cargo-auditable/releases/download/v0.7.8/$name.tar.xz" \
    && printf '%s  /tmp/auditable.tar.xz\n' "$sum" > /tmp/auditable.sha256 \
    && sha256sum -c --quiet /tmp/auditable.sha256 \
    && tar -xJf /tmp/auditable.tar.xz -C /usr/local/cargo/bin --strip-components=1 "$name/cargo-auditable" \
    && rm /tmp/auditable.tar.xz /tmp/auditable.sha256
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN target="$(uname -m)-unknown-linux-musl" \
    && cargo auditable build --release --locked --target "$target" \
        -p plexus-proxy -p plexus-control -p plexus-echo \
    && mkdir /out \
    && cp "target/$target/release/plexus-proxy" "target/$target/release/plexus-control" \
        "target/$target/release/plexus-echo" /out/

# The proxy image also runs the iptables init container, so it needs iptables,
# and the node proxy, which needs nftables and ip. Alpine keeps it to those and
# their few libraries, so the release scan has little to report. Versions are
# pinned: when Alpine replaces one, the build fails instead of changing.
FROM alpine:3.25.0@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc AS proxy
RUN apk add --no-cache iptables=1.8.13-r0 iproute2-minimal=7.3.0-r0 nftables=1.1.7-r1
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
