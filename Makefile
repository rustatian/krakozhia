.PHONY: deploy up redeploy wait-healthy sync-skills workers tui down logs test

HEALTH_URL = http://127.0.0.1:8080/healthz

deploy:
	$(MAKE) up
	$(MAKE) wait-healthy
	go install .
	$(MAKE) sync-skills
	cargo install --path tui

redeploy:
	docker compose up -d --build krakozhia
	$(MAKE) wait-healthy
	go install .
	$(MAKE) sync-skills
	cargo install --path tui

up:
	docker compose up -d --build

wait-healthy:
	@i=0; \
	while [ "$$i" -lt 30 ]; do \
		if curl -fsS "$(HEALTH_URL)" >/dev/null 2>&1; then \
			exit 0; \
		fi; \
		i=$$((i + 1)); \
		sleep 1; \
	done; \
	printf 'krakozhia server did not become healthy at %s\n' "$(HEALTH_URL)" >&2; \
	exit 1

sync-skills:
	sh kb/sync-review-skills.sh

workers:
	sh scripts/start-workers.sh

tui:
	krakozhia-tui

down:
	docker compose down

logs:
	docker compose logs -f

test:
	go vet ./...
	golangci-lint run
	GOOS=windows GOARCH=amd64 golangci-lint run
	go test -race ./...
	cargo fmt --manifest-path tui/Cargo.toml --check
	cargo clippy --manifest-path tui/Cargo.toml --all-targets -- -D warnings
	cargo test --manifest-path tui/Cargo.toml
	python3 -m unittest discover -s kb/hooks -p 'test_*.py' -v
