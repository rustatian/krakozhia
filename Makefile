.PHONY: build-push install sync-skills test

REGISTRY ?= registry.lab.rustatian.me/krakozhia
BUILDER ?= wodka
PLATFORM ?= linux/amd64
GIT_SHA = $(shell git rev-parse --short HEAD)
TAG ?= sha-$(GIT_SHA)

build-push:
	docker buildx build --builder $(BUILDER) --platform $(PLATFORM) -f Dockerfile -t $(REGISTRY)/server:$(TAG) --push .
	docker buildx build --builder $(BUILDER) --platform $(PLATFORM) -f deploy/docker/Dockerfile.worker-agy -t $(REGISTRY)/worker-agy:$(TAG) --push .
	docker buildx build --builder $(BUILDER) --platform $(PLATFORM) -f deploy/docker/Dockerfile.worker-codex -t $(REGISTRY)/worker-codex:$(TAG) --push .

install:
	cargo install --path crates/cli
	cargo install --path crates/ktui

sync-skills:
	sh kb/sync-review-skills.sh

test:
	cargo fmt --check
	cargo clippy --workspace --all-targets -- -D warnings
	cargo test --workspace
	python3 -m unittest discover -s kb/hooks -p 'test_*.py' -v
