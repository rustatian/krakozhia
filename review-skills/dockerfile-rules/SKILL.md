---
name: dockerfile-rules
description: Static review rules for Dockerfiles and .dockerignore files covering pinned base images, multi-stage glibc compatibility, non-root execution, secret handling, signal reaping, and layer hygiene. Use when reviewing Dockerfiles or .dockerignore files.
---

# Dockerfile Review Rules

## Base Images and ABI Compatibility

- Flag mutable `:latest` or floating major-only image tags when reproducible builds are expected.
- Verify multi-stage builds do not compile dynamically linked binaries against a newer glibc or distro than the runtime stage.
- Follow the repository's base-image rule (for example Fedora or Rocky Linux, or Distroless where explicitly required).

## Security and Runtime

- Require a non-root `USER` instruction in final runtime stages (numeric `UID:GID` such as `65532:65532` for Kubernetes `runAsNonRoot: true`).
- Flag secrets passed via `ARG`, `ENV`, or `COPY` into image layers. Require BuildKit `--mount=type=secret` for build-time credentials.
- Require PID 1 signal handling and zombie reaping (`tini` or `--init`) when containers spawn child processes.
- Check that `.dockerignore` excludes `.git`, `.env`, `.env.*`, build outputs, local caches, and credential files.

## Build Reliability and Hygiene

- Flag piped commands (`curl ... | tar`, `wget ... | sh`, and similar) running under default `/bin/sh` without `SHELL ["/bin/bash", "-o", "pipefail", "-c"]` or explicit intermediate error checks.
- Flag downloaded binaries or archives installed without checksum (`sha256sum`) or signature verification.
- Clean package manager caches (`microdnf clean all && rm -rf /var/cache/dnf /var/cache/libdnf5`, or `apt-get` lists) in the same `RUN` layer that installs packages.
- Flag compilers, build toolchains, or package managers left installed in the final runtime stage without a runtime requirement.
