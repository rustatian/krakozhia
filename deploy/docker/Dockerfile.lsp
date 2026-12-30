ARG RUST_VERSION=1.101.0

FROM registry.fedoraproject.org/fedora-minimal:45 AS rust-build
WORKDIR /src
ENV CARGO_HOME=/usr/local/cargo

# hadolint ignore=DL3041
RUN microdnf install -y --setopt=install_weak_deps=0 \
      rust cargo gcc gcc-c++ make cmake pkgconf-pkg-config protobuf-compiler protobuf-devel \
 && microdnf clean all \
 && rm -rf /var/cache/dnf /var/cache/libdnf5

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=cargo-target-lsp-f45,target=/src/target \
    cargo build --locked --release -p krakozhia-lsp --bin krakozhia-lsp \
 && mkdir -p /out \
 && install -m 0755 /src/target/release/krakozhia-lsp /out/krakozhia-lsp

FROM registry.fedoraproject.org/fedora-minimal:45 AS rust-toolchain
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
ARG RUST_VERSION
ARG RUST_DIST_DATE=2026-12-24
ARG RUST_SHA256=1ca5a637c974ee38f38baf6d2bc697d87dc9c221579982d00b44a179f67a8858
ARG RUST_SRC_SHA256=3b07a7dead424a5f21ed8a09e5b6547180db934f1236b89ad3cd72a2df677256

# hadolint ignore=DL3041
RUN microdnf install -y --setopt=install_weak_deps=0 ca-certificates tar xz findutils \
 && microdnf clean all \
 && rm -rf /var/cache/dnf /var/cache/libdnf5

WORKDIR /tmp/rust-dist
RUN curl -fsSL "https://static.rust-lang.org/dist/${RUST_DIST_DATE}/rust-${RUST_VERSION}-x86_64-unknown-linux-gnu.tar.xz" -o /tmp/rust.tar.xz \
 && echo "${RUST_SHA256}  /tmp/rust.tar.xz" | sha256sum -c - \
 && tar -xJf /tmp/rust.tar.xz -C /tmp/rust-dist \
 && "/tmp/rust-dist/rust-${RUST_VERSION}-x86_64-unknown-linux-gnu/install.sh" \
      --prefix=/opt/rust \
      --disable-ldconfig \
      --components=rustc,rust-std-x86_64-unknown-linux-gnu,cargo,clippy-preview,rustfmt-preview,rust-analyzer-preview \
 && curl -fsSL "https://static.rust-lang.org/dist/${RUST_DIST_DATE}/rust-src-${RUST_VERSION}.tar.xz" -o /tmp/rust-src.tar.xz \
 && echo "${RUST_SRC_SHA256}  /tmp/rust-src.tar.xz" | sha256sum -c - \
 && tar -xJf /tmp/rust-src.tar.xz -C /tmp/rust-dist \
 && "/tmp/rust-dist/rust-src-${RUST_VERSION}/install.sh" \
      --prefix=/opt/rust \
      --disable-ldconfig \
 && find /tmp/rust-dist -mindepth 1 -delete \
 && rm -f /tmp/rust.tar.xz /tmp/rust-src.tar.xz

FROM registry.fedoraproject.org/fedora-minimal:45 AS php-zts
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
ARG PHP_VERSION=8.6.1
ARG PHP_SHA256=0f10e14e6ba8727db99623ec63f71db63f7057bb64553b6da5b6332673cb95dd

# Use openssl3-devel because Fedora 45 openssl-devel ships OpenSSL 4 while PHP 8.6 links OpenSSL 3.5.
# hadolint ignore=DL3041
RUN microdnf install -y --setopt=install_weak_deps=0 \
      gcc gcc-c++ make tar xz findutils autoconf bison re2c pkgconf-pkg-config \
      openssl3-devel libcurl-devel libxml2-devel zlib-ng-compat-devel \
      sqlite-devel libffi-devel gettext-devel libicu-devel libpq-devel \
      libsodium-devel pcre2-devel \
 && microdnf clean all \
 && rm -rf /var/cache/dnf /var/cache/libdnf5

WORKDIR /tmp/php-src
RUN curl -fsSL "https://www.php.net/distributions/php-${PHP_VERSION}.tar.xz" -o /tmp/php.tar.xz \
 && echo "${PHP_SHA256}  /tmp/php.tar.xz" | sha256sum -c - \
 && tar -xJf /tmp/php.tar.xz --strip-components=1 -C /tmp/php-src \
 && ./configure \
      --prefix=/opt/php-zts \
      --enable-embed=shared \
      --enable-zts \
      --disable-zend-signals \
      --disable-all \
      --disable-cgi \
      --disable-phpdbg \
      --without-pear \
      --enable-session \
      --enable-filter \
      --enable-opcache \
      --with-pcre-jit \
      --enable-mbstring \
      --disable-mbregex \
      --enable-tokenizer \
      --enable-ctype \
      --enable-fileinfo \
      --enable-posix \
      --enable-phar \
      --with-openssl \
      --with-curl \
      --with-zlib \
      --with-libxml \
      --enable-dom \
      --enable-xml \
      --enable-simplexml \
      --enable-xmlreader \
      --enable-xmlwriter \
      --enable-pdo \
      --with-pdo-sqlite \
      --with-pdo-pgsql \
      --with-pgsql \
      --with-sqlite3 \
      --with-iconv \
      --enable-calendar \
      --enable-exif \
      --enable-ftp \
      --enable-sockets \
      --enable-shmop \
      --enable-sysvmsg \
      --enable-sysvsem \
      --enable-sysvshm \
      --with-ffi \
      --with-gettext \
      --enable-bcmath \
      --enable-intl \
      --with-sodium \
 && make -j"$(nproc)" \
 && make install \
 && test -f /opt/php-zts/lib/libphp.so \
 && /opt/php-zts/bin/php-config --includes \
 && grep -qx '#define ZTS 1' /opt/php-zts/include/php/main/php_config.h \
 && LD_LIBRARY_PATH=/opt/php-zts/lib /opt/php-zts/bin/php -r 'exit(PHP_ZTS === true ? 0 : 1);' \
 && find /tmp/php-src -mindepth 1 -delete \
 && rm -f /tmp/php.tar.xz

FROM registry.fedoraproject.org/fedora-minimal:45 AS tools
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
ARG GO_VERSION=1.27.5
ARG GO_SHA256=174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91
ARG GOPLS_VERSION=v0.25.0
ARG GOLANGCI_LINT_VERSION=2.16.0
ARG GOLANGCI_LINT_SHA256=9bb2f6f4a1d527a30f4dbf185efcb6435e86578f3bef62eb0a476467ca15e758
ARG ACTIONLINT_VERSION=1.7.12
ARG ACTIONLINT_SHA256=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
ARG KUBECONFORM_VERSION=0.8.0
ARG KUBECONFORM_SHA256=9bc2bffbf71f261128533edaf912153948b7ff238f9a531ae6d34466ec287883
ARG AST_GREP_VERSION=0.51.4
ARG AST_GREP_SHA256=d45e3e09868fe7feda84a8d3ea507529c651b5a251e4a39b628a4030180b02e1
ARG OXLINT_VERSION=1.100.0
ARG OXLINT_SHA256=accb79054af9ada953d475453ec1dc465cce36e07e8c7e2c2e32017fe20e87d0
ARG HADOLINT_VERSION=2.19.0
ARG HADOLINT_SHA256=be87c92c3ffa61ebaaa241784b133250fdc024f3c15c3b86a02137d967af599c
ARG RUFF_VERSION=0.17.8
ARG RUFF_SHA256=eb8f0373b712c82e328f85665d1db98ca3442c7e3a7bf6ba64bc9cbaaf94d5d5
ARG PNPM_VERSION=10.34.10
ARG PNPM_SHA256=e1e379211d52c551571212c14ec5def5de6634ca3833e522088ae0ef9b796bc9
ARG TYPESCRIPT_VERSION=7.1.2
ARG TYPESCRIPT_SHA256=872601793d27fede54afa4842ee90c697f2c7406e08481a67b78ed0e8474a79a
ARG TYPESCRIPT_LINUX_X64_SHA256=aebf2043dea481bfe914e5c5243c3cd988ab3b390a412340de0f96583938e866

# hadolint ignore=DL3041
RUN microdnf install -y --setopt=install_weak_deps=0 ca-certificates git tar gzip unzip \
 && microdnf clean all \
 && rm -rf /var/cache/dnf /var/cache/libdnf5 \
 && mkdir -p /out/bin /opt/node-tools/pnpm /opt/node-tools/node_modules/typescript /opt/node-tools/node_modules/@typescript/typescript-linux-x64

ENV GOTOOLCHAIN=local \
    GOPATH=/go \
    GOCACHE=/root/.cache/go-build \
    GOBIN=/out/bin

RUN --mount=type=cache,id=go-mod-lsp,target=/go/pkg/mod \
    --mount=type=cache,id=go-build-lsp,target=/root/.cache/go-build \
    curl -fsSL "https://go.dev/dl/go${GO_VERSION}.linux-amd64.tar.gz" -o /tmp/go.tar.gz \
 && echo "${GO_SHA256}  /tmp/go.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/go.tar.gz -C /usr/local \
 && rm -f /tmp/go.tar.gz \
 && /usr/local/go/bin/go install "golang.org/x/tools/gopls@${GOPLS_VERSION}" \
 && curl -fsSL "https://github.com/golangci/golangci-lint/releases/download/v${GOLANGCI_LINT_VERSION}/golangci-lint-${GOLANGCI_LINT_VERSION}-linux-amd64.tar.gz" -o /tmp/golangci-lint.tar.gz \
 && echo "${GOLANGCI_LINT_SHA256}  /tmp/golangci-lint.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/golangci-lint.tar.gz -C /tmp "golangci-lint-${GOLANGCI_LINT_VERSION}-linux-amd64/golangci-lint" \
 && install -m 0755 "/tmp/golangci-lint-${GOLANGCI_LINT_VERSION}-linux-amd64/golangci-lint" /out/bin/golangci-lint \
 && rm -rf /tmp/golangci-lint.tar.gz "/tmp/golangci-lint-${GOLANGCI_LINT_VERSION}-linux-amd64" \
 && curl -fsSL "https://github.com/rhysd/actionlint/releases/download/v${ACTIONLINT_VERSION}/actionlint_${ACTIONLINT_VERSION}_linux_amd64.tar.gz" -o /tmp/actionlint.tar.gz \
 && echo "${ACTIONLINT_SHA256}  /tmp/actionlint.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/actionlint.tar.gz -C /tmp actionlint \
 && install -m 0755 /tmp/actionlint /out/bin/actionlint \
 && rm -f /tmp/actionlint.tar.gz /tmp/actionlint \
 && curl -fsSL "https://github.com/yannh/kubeconform/releases/download/v${KUBECONFORM_VERSION}/kubeconform-linux-amd64.tar.gz" -o /tmp/kubeconform.tar.gz \
 && echo "${KUBECONFORM_SHA256}  /tmp/kubeconform.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/kubeconform.tar.gz -C /tmp kubeconform \
 && install -m 0755 /tmp/kubeconform /out/bin/kubeconform \
 && rm -f /tmp/kubeconform.tar.gz /tmp/kubeconform \
 && curl -fsSL "https://github.com/ast-grep/ast-grep/releases/download/${AST_GREP_VERSION}/app-x86_64-unknown-linux-gnu.zip" -o /tmp/ast-grep.zip \
 && echo "${AST_GREP_SHA256}  /tmp/ast-grep.zip" | sha256sum -c - \
 && unzip -q /tmp/ast-grep.zip ast-grep -d /tmp \
 && install -m 0755 /tmp/ast-grep /out/bin/ast-grep \
 && rm -f /tmp/ast-grep.zip /tmp/ast-grep \
 && curl -fsSL "https://github.com/oxc-project/oxc/releases/download/oxlint_v${OXLINT_VERSION}/oxlint-x86_64-unknown-linux-gnu.tar.gz" -o /tmp/oxlint.tar.gz \
 && echo "${OXLINT_SHA256}  /tmp/oxlint.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/oxlint.tar.gz -C /tmp oxlint-x86_64-unknown-linux-gnu \
 && install -m 0755 /tmp/oxlint-x86_64-unknown-linux-gnu /out/bin/oxlint \
 && rm -f /tmp/oxlint.tar.gz /tmp/oxlint-x86_64-unknown-linux-gnu \
 && curl -fsSL "https://github.com/hadolint/hadolint/releases/download/v${HADOLINT_VERSION}/hadolint-linux-x86_64" -o /tmp/hadolint \
 && echo "${HADOLINT_SHA256}  /tmp/hadolint" | sha256sum -c - \
 && install -m 0755 /tmp/hadolint /out/bin/hadolint \
 && rm -f /tmp/hadolint \
 && curl -fsSL "https://github.com/astral-sh/ruff/releases/download/${RUFF_VERSION}/ruff-x86_64-unknown-linux-gnu.tar.gz" -o /tmp/ruff.tar.gz \
 && echo "${RUFF_SHA256}  /tmp/ruff.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/ruff.tar.gz -C /tmp ruff-x86_64-unknown-linux-gnu/ruff \
 && install -m 0755 /tmp/ruff-x86_64-unknown-linux-gnu/ruff /out/bin/ruff \
 && rm -rf /tmp/ruff.tar.gz /tmp/ruff-x86_64-unknown-linux-gnu \
 && curl -fsSL "https://registry.npmjs.org/pnpm/-/pnpm-${PNPM_VERSION}.tgz" -o /tmp/pnpm.tgz \
 && echo "${PNPM_SHA256}  /tmp/pnpm.tgz" | sha256sum -c - \
 && tar -xzf /tmp/pnpm.tgz --strip-components=1 -C /opt/node-tools/pnpm \
 && chmod 0755 /opt/node-tools/pnpm/bin/pnpm.cjs /opt/node-tools/pnpm/bin/pnpx.cjs \
 && rm -f /tmp/pnpm.tgz \
 && curl -fsSL "https://registry.npmjs.org/typescript/-/typescript-${TYPESCRIPT_VERSION}.tgz" -o /tmp/typescript.tgz \
 && echo "${TYPESCRIPT_SHA256}  /tmp/typescript.tgz" | sha256sum -c - \
 && tar -xzf /tmp/typescript.tgz --strip-components=1 -C /opt/node-tools/node_modules/typescript \
 && chmod 0755 /opt/node-tools/node_modules/typescript/bin/tsc \
 && rm -f /tmp/typescript.tgz \
 && curl -fsSL "https://registry.npmjs.org/@typescript/typescript-linux-x64/-/typescript-linux-x64-${TYPESCRIPT_VERSION}.tgz" -o /tmp/typescript-linux-x64.tgz \
 && echo "${TYPESCRIPT_LINUX_X64_SHA256}  /tmp/typescript-linux-x64.tgz" | sha256sum -c - \
 && tar -xzf /tmp/typescript-linux-x64.tgz --strip-components=1 -C /opt/node-tools/node_modules/@typescript/typescript-linux-x64 \
 && chmod 0755 /opt/node-tools/node_modules/@typescript/typescript-linux-x64/lib/tsc \
 && rm -f /tmp/typescript-linux-x64.tgz

FROM registry.fedoraproject.org/fedora-minimal:45
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
ARG RUST_VERSION

# hadolint ignore=DL3041
RUN microdnf install -y --setopt=install_weak_deps=0 \
      ca-certificates git tini ShellCheck shadow-utils findutils diffutils which tar gzip xz \
      clang clang-devel clang-libs clang-tools-extra gcc gcc-c++ make cmake mold \
      pkgconf-pkg-config protobuf-compiler protobuf-devel \
      openssl3-libs libcurl libxml2 zlib-ng-compat sqlite-libs libffi gettext-libs \
      libicu libpq libsodium pcre2 \
      nodejs26 nodejs26-npm \
      swift-lang \
 && microdnf clean all \
 && rm -rf /var/cache/dnf /var/cache/libdnf5 \
 && for pair in node:node-26 npm:npm-26 npx:npx-26; do \
      target="${pair%%:*}"; \
      src="${pair##*:}"; \
      if [ ! -e "/usr/bin/${target}" ] && [ -x "/usr/bin/${src}" ]; then \
        ln -s "/usr/bin/${src}" "/usr/local/bin/${target}"; \
      fi; \
    done

COPY --from=rust-build /out/krakozhia-lsp /usr/local/bin/krakozhia-lsp
COPY --from=rust-toolchain /opt/rust /opt/rust
COPY --from=php-zts /opt/php-zts /opt/php-zts
COPY --from=tools /usr/local/go /usr/local/go
COPY --from=tools /opt/node-tools /opt/node-tools
COPY --from=tools /out/bin/ /usr/local/bin/

RUN ln -s /opt/node-tools/pnpm/bin/pnpm.cjs /usr/local/bin/pnpm \
 && ln -s /opt/node-tools/pnpm/bin/pnpx.cjs /usr/local/bin/pnpx \
 && ln -s /opt/node-tools/node_modules/typescript/bin/tsc /usr/local/bin/tsc \
 && printf '%s\n' /opt/php-zts/lib /opt/rust/lib > /etc/ld.so.conf.d/krakozhia-lsp.conf \
 && ldconfig \
 && groupadd --gid 65532 lsp \
 && useradd --uid 65532 --gid 65532 --home-dir /cache/home --no-create-home --shell /bin/sh lsp \
 && mkdir -p /cache /cache/home \
 && chown -R 65532:65532 /cache \
 && chmod 0700 /cache /cache/home

ENV PATH=/opt/rust/bin:/usr/local/go/bin:/opt/php-zts/bin:/usr/local/bin:/usr/bin:/bin \
    HOME=/cache/home \
    XDG_CACHE_HOME=/cache/xdg-cache \
    XDG_CONFIG_HOME=/cache/xdg-config \
    XDG_DATA_HOME=/cache/xdg-data \
    npm_config_cache=/cache/npm \
    GOLANGCI_LINT_CACHE=/cache/golangci-lint \
    RUFF_CACHE_DIR=/cache/ruff \
    TMPDIR=/tmp \
    GOTOOLCHAIN=local \
    PHP_CONFIG=/opt/php-zts/bin/php-config \
    LIBCLANG_PATH=/usr/lib64 \
    KRAKOZHIA_LISTEN=0.0.0.0:8090 \
    KRAKOZHIA_LSP_CACHE_DIR=/cache \
    KRAKOZHIA_LSP_ALLOW_ROOTS=/opt/rust/lib/rustlib/src/rust/library:/usr/local/go/src

USER 65532:65532
WORKDIR /cache

RUN test -x /usr/local/bin/krakozhia-lsp \
 && lsp_ldd="$(ldd /usr/local/bin/krakozhia-lsp)" \
 && ! grep -Fq 'not found' <<< "${lsp_ldd}" \
 && php_ldd="$(ldd /opt/php-zts/lib/libphp.so)" \
 && ! grep -Fq 'not found' <<< "${php_ldd}" \
 && rustc_ver="$(rustc --version)" \
 && printf '%s\n' "${rustc_ver}" \
 && grep -Fq "${RUST_VERSION}" <<< "${rustc_ver}" \
 && cargo --version \
 && cargo clippy --version \
 && rustfmt --version \
 && rust-analyzer --version \
 && test -d /opt/rust/lib/rustlib/src/rust/library \
 && go version \
 && gopls version \
 && golangci-lint --version \
 && node --version \
 && npm --version \
 && pnpm --version \
 && tsc --version \
 && oxlint --version \
 && clang --version \
 && clangd --version \
 && clang-tidy --version \
 && mold --version \
 && cmake --version \
 && swift --version \
 && swift format --version \
 && sourcekit-lsp --help >/dev/null \
 && ruff --version \
 && shellcheck --version \
 && actionlint -version \
 && kubeconform -v \
 && hadolint --version \
 && ast-grep --version \
 && /opt/php-zts/bin/php-config --version \
 && /opt/php-zts/bin/php-config --includes \
 && read -ra php_inc <<< "$(/opt/php-zts/bin/php-config --includes)" \
 && php_macros="$(clang -dM -E "${php_inc[@]}" /opt/php-zts/include/php/main/php_main.h)" \
 && grep -qx '#define PHP_ZTS 1' <<< "${php_macros}" \
 && /opt/php-zts/bin/php -r 'exit(PHP_ZTS === true ? 0 : 1);'

EXPOSE 8090
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/krakozhia-lsp"]
