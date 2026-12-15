# The plexus CNI image for the kind check, built from a pinned commit of the
# plexus repository: test/kind/run.sh streams `git archive` of that commit,
# with this file added, as the build context. It compiles the agent and the
# plugin as static musl executables the way plexus's own dev container does,
# then packages them as plexus's deploy/image/Dockerfile does.
FROM rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS build
SHELL ["/bin/sh", "-eu", "-c"]
RUN printf '%s\n' \
        'Types: deb' \
        'URIs: https://snapshot.debian.org/archive/debian/20261201T000000Z' \
        'Suites: trixie trixie-updates' \
        'Components: main' \
        'Signed-By: /usr/share/keyrings/debian-archive-keyring.pgp' \
        > /etc/apt/sources.list.d/debian.sources \
    && printf 'Acquire::Check-Valid-Until "false";\n' > /etc/apt/apt.conf.d/99snapshot
# clang and libbpf's headers compile the agent's eBPF programs.
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends clang libbpf-dev musl-tools \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN target="$(uname -m)-unknown-linux-musl" \
    && rustup target add "$target" \
    && CC_aarch64_unknown_linux_musl=musl-gcc CC_x86_64_unknown_linux_musl=musl-gcc \
        cargo build --release --locked --target "$target" --bin plexus-agent --bin plexus-cni \
    && mkdir /out \
    && cp "target/$target/release/plexus-agent" "target/$target/release/plexus-cni" /out/

FROM alpine:3.25.0@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc
RUN apk add --no-cache nftables=1.1.7-r1
COPY --from=build /out/plexus-agent /out/plexus-cni /usr/local/bin/
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/plexus-agent"]
