.PHONY: build-push install sync-skills test

REGISTRY ?= registry.lab.rustatian.me/krakozhia
BUILDER ?= wodka
PLATFORM ?= linux/amd64
GIT_SHA = $(shell git rev-parse --short HEAD)
TAG ?= sha-$(GIT_SHA)

build-push:
	docker buildx build --builder $(BUILDER) --platform $(PLATFORM) -f Dockerfile --target kb -t $(REGISTRY)/kb:$(TAG) --push .
	docker buildx build --builder $(BUILDER) --platform $(PLATFORM) -f Dockerfile --target workflow -t $(REGISTRY)/workflow:$(TAG) --push .
	docker buildx build --builder $(BUILDER) --platform $(PLATFORM) -f deploy/docker/Dockerfile.worker -t $(REGISTRY)/worker:$(TAG) --push .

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
