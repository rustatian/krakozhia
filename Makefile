.PHONY: up down ps logs build build-kb build-workflow build-worker build-lsp restore temporal install install-cli install-ktui sync-skills test

BACKUP_DIR ?= $(HOME)/Downloads/migration-backup-2026-12-30

up:
	docker compose up -d

down:
	docker compose down

ps:
	docker compose ps

logs:
	docker compose logs -f

build:
	docker compose build

build-kb:
	docker compose build kb

build-workflow:
	docker compose build workflow

build-worker:
	docker compose build worker

build-lsp:
	docker compose build lsp

restore:
	sh deploy/local/restore-backup.sh "$(BACKUP_DIR)"

temporal:
	docker compose run --rm temporal-admin temporal $(ARGS)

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
