FROM registry.fedoraproject.org/fedora-minimal:45 AS build
WORKDIR /src
ENV CARGO_HOME=/usr/local/cargo

RUN microdnf install -y --setopt=install_weak_deps=0 \
      rust cargo gcc gcc-c++ make cmake pkgconf-pkg-config protobuf-compiler protobuf-devel \
 && microdnf clean all \
 && rm -rf /var/cache/dnf /var/cache/libdnf5

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=cargo-target-services-f45,target=/src/target \
    cargo build --locked --release \
      -p krakozhia-kb --bin krakozhia-kb \
      -p krakozhia-workflow --bin krakozhia-workflow \
 && mkdir -p /out \
 && install -m 0755 /src/target/release/krakozhia-kb /out/krakozhia-kb \
 && install -m 0755 /src/target/release/krakozhia-workflow /out/krakozhia-workflow

FROM registry.fedoraproject.org/fedora-minimal:45 AS kb
RUN groupadd --gid 65532 krakozhia \
 && useradd --uid 65532 --gid 65532 --home-dir /nonexistent --no-create-home --shell /sbin/nologin krakozhia

COPY --from=build /out/krakozhia-kb /krakozhia-kb

ENV KRAKOZHIA_LISTEN=0.0.0.0:8080

USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/krakozhia-kb"]

FROM registry.fedoraproject.org/fedora-minimal:45 AS workflow
RUN groupadd --gid 65532 krakozhia \
 && useradd --uid 65532 --gid 65532 --home-dir /nonexistent --no-create-home --shell /sbin/nologin krakozhia

COPY --from=build /out/krakozhia-workflow /krakozhia-workflow

USER 65532:65532
ENTRYPOINT ["/krakozhia-workflow"]
