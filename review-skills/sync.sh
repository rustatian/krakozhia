#!/bin/sh
set -eu
REPO_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
exec krakozhia skills upload --manifest "$REPO_ROOT/review-skills/manifest.json" "$@"
