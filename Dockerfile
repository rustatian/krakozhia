FROM docker.io/library/rust:1.100-bookworm AS build
WORKDIR /src

RUN apt-get update \
 && apt-get install -y --no-install-recommends cmake libprotobuf-dev pkg-config protobuf-compiler \
 && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=cargo-target-server,target=/src/target \
    cargo build --locked --release -p krakozhia-server --bin krakozhia-server \
 && mkdir -p /out \
 && install -m 0755 /src/target/release/krakozhia-server /out/krakozhia-server

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /out/krakozhia-server /krakozhia-server

ENV KRAKOZHIA_LISTEN=0.0.0.0:8080

USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/krakozhia-server"]
