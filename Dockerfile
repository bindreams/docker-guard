# syntax=docker/dockerfile:1

# The proxy and the policies it ships with: one static binary, `linux/amd64` on any build machine.
FROM --platform=linux/amd64 rust:1.100.1@sha256:d8efef4176c256ac3b3a94cb964ce570e37906df5a818b4e8a0993a886b5932f AS build
WORKDIR /src
# Installs the toolchain the file names, ahead of the sources, so that a change of them does not fetch it again.
COPY rust-toolchain.toml .
RUN rustup target add x86_64-unknown-linux-musl
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN cargo build --release --locked --target x86_64-unknown-linux-musl

FROM --platform=linux/amd64 scratch
LABEL org.opencontainers.image.source="https://github.com/bindreams/docker-guard"
LABEL org.opencontainers.image.licenses="AGPL-3.0-only"
LABEL org.opencontainers.image.description="A proxy in front of the Docker socket that lets a client make exactly the requests its policy file lists"
COPY --from=build /src/target/x86_64-unknown-linux-musl/release/docker-guard /docker-guard
COPY policies/traefik.yaml /policies/traefik.yaml
USER 65532:65532
ENTRYPOINT ["/docker-guard"]
