.PHONY: build-push build-push-kb build-push-workflow build-push-worker build-push-lsp install install-cli install-ktui sync-skills test

REGISTRY ?= registry.lab.rustatian.me/krakozhia
BUILDER ?= wodka
PLATFORM ?= linux/amd64
GIT_TAG := $(shell git describe --tags --exact-match 2>/dev/null)
GIT_SHA := $(shell git rev-parse --short HEAD)
TAG ?= $(if $(GIT_TAG),$(GIT_TAG),sha-$(GIT_SHA))

build-push: build-push-kb build-push-workflow build-push-worker build-push-lsp

build-push-kb:
	docker buildx build --builder $(BUILDER) --platform $(PLATFORM) -f Dockerfile --target kb -t $(REGISTRY)/kb:$(TAG) --push .

build-push-workflow:
	docker buildx build --builder $(BUILDER) --platform $(PLATFORM) -f Dockerfile --target workflow -t $(REGISTRY)/workflow:$(TAG) --push .

build-push-worker:
	docker buildx build --builder $(BUILDER) --platform $(PLATFORM) -f deploy/docker/Dockerfile.worker -t $(REGISTRY)/worker:$(TAG) --push .

build-push-lsp:
	docker buildx build --builder $(BUILDER) --platform $(PLATFORM) -f deploy/docker/Dockerfile.lsp -t $(REGISTRY)/lsp:$(TAG) --push .

install: install-cli install-ktui

install-cli:
	cargo install --path crates/cli

install-ktui:
	cargo install --path crates/ktui

sync-skills:
	sh review-skills/sync.sh

test:
	cargo fmt --check
	cargo clippy --workspace --all-targets -- -D warnings
	cargo test --workspace
