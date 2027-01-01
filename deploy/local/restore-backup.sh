#!/bin/sh
set -eu

REPO_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BACKUP_DIR="${1:-$HOME/Downloads/migration-backup-2026-12-30}"
SECRETS_JSON="$BACKUP_DIR/cluster/secrets/ns-krakozhia-secrets.json"
PG_DUMP="$BACKUP_DIR/cluster/postgres/krakozhia.dump"
S3_SRC="$BACKUP_DIR/cluster/rustfs/s3-objects/krakozhia"
S3_LIST="$BACKUP_DIR/cluster/rustfs/s3-object-list.txt"
IMAGES_TAR="$BACKUP_DIR/cluster/images/krakozhia-live-images.tar.zst"
IMAGES_TXT="$BACKUP_DIR/cluster/images/krakozhia-live-images.txt"

cd "$REPO_ROOT"

for req in "$SECRETS_JSON" "$PG_DUMP" "$S3_SRC" "$S3_LIST"; do
  if [ ! -e "$req" ]; then
    echo "missing required backup path: $req" >&2
    exit 1
  fi
done

echo "==> Extracting secrets into .secrets/, .env, and ~/.config/krakozhia/"
python3 - "$REPO_ROOT" "$SECRETS_JSON" <<'PY'
import base64
import json
import os
import pathlib
import secrets
import sys

repo_root = pathlib.Path(sys.argv[1])
secrets_json = pathlib.Path(sys.argv[2])
config_dir = pathlib.Path(os.environ.get("XDG_CONFIG_HOME") or (pathlib.Path.home() / ".config")) / "krakozhia"
secrets_dir = repo_root / ".secrets"
env_path = repo_root / ".env"

data = json.loads(secrets_json.read_text())
by_name = {item["metadata"]["name"]: item.get("data") or {} for item in data.get("items", [])}

def decode_key(secret_name: str, key: str) -> bytes:
    raw = by_name.get(secret_name, {}).get(key)
    if raw is None:
        raise SystemExit(f"missing {secret_name}.{key} in backup secrets")
    return base64.b64decode(raw)

def write_file(path: pathlib.Path, content: bytes, mode: int) -> None:
    path.write_bytes(content)
    os.chmod(path, mode)

secrets_dir.mkdir(parents=True, exist_ok=True)
os.chmod(secrets_dir, 0o700)
config_dir.mkdir(parents=True, exist_ok=True)
os.chmod(config_dir, 0o700)

rustfs_ak = decode_key("rustfs-credentials", "RUSTFS_ACCESS_KEY")
rustfs_sk = decode_key("rustfs-credentials", "RUSTFS_SECRET_KEY")
agy_oauth = decode_key("krakozhia-agy-oauth", "antigravity-oauth-token")
gemini_key = decode_key("krakozhia-gemini", "GEMINI_API_KEY").decode("utf-8").strip()

# Parent .secrets/ is 0700 on host; 0444 lets non-root container UIDs (10001, 65532) read mounted secrets.
write_file(secrets_dir / "rustfs-access-key", rustfs_ak, 0o444)
write_file(secrets_dir / "rustfs-secret-key", rustfs_sk, 0o444)
write_file(secrets_dir / "antigravity-oauth-token", agy_oauth, 0o444)

write_file(config_dir / "s3-access-key", rustfs_ak, 0o600)
write_file(config_dir / "s3-secret-key", rustfs_sk, 0o600)

env_values = {}
if env_path.exists():
    for line in env_path.read_text().splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or "=" not in stripped:
            continue
        k, v = stripped.split("=", 1)
        env_values[k.strip()] = v

for key in ("POSTGRES_PASSWORD", "KRAKOZHIA_DB_PASSWORD", "TEMPORAL_DB_PASSWORD"):
    if not env_values.get(key) or env_values[key] == "change-me":
        env_values[key] = secrets.token_hex(24)

env_values["GEMINI_API_KEY"] = gemini_key
env_values.setdefault("KRAKOZHIA_WORKER_REPLICAS", "6")
env_values.setdefault("KRAKOZHIA_LSP_MAX_JOBS", "12")
env_values.setdefault("KRAKOZHIA_TEMPORAL_SHARDS", "4")

ordered_keys = [
    "POSTGRES_PASSWORD",
    "KRAKOZHIA_DB_PASSWORD",
    "TEMPORAL_DB_PASSWORD",
    "GEMINI_API_KEY",
    "KRAKOZHIA_WORKER_REPLICAS",
    "KRAKOZHIA_LSP_MAX_JOBS",
    "KRAKOZHIA_TEMPORAL_SHARDS",
]
extras = [k for k in env_values if k not in ordered_keys]
lines = [f"{k}={env_values[k]}" for k in ordered_keys + extras]
write_file(env_path, ("\n".join(lines) + "\n").encode("utf-8"), 0o600)
PY

if [ -f "$IMAGES_TAR" ] && [ -f "$IMAGES_TXT" ]; then
  echo "==> Loading prebuilt krakozhia images from backup"
  zstdcat "$IMAGES_TAR" | docker load
  while IFS= read -r img; do
    [ -n "$img" ] || continue
    case "$img" in
      */kb:*) docker tag "$img" krakozhia-kb:local ;;
      */workflow:*) docker tag "$img" krakozhia-workflow:local ;;
      */worker:*) docker tag "$img" krakozhia-worker:local ;;
      */lsp:*) docker tag "$img" krakozhia-lsp:local ;;
      *) echo "skipping unrecognized image tag: $img" ;;
    esac
  done < "$IMAGES_TXT"
fi

echo "==> Starting postgres and restoring krakozhia database"
docker compose up -d --wait postgres
docker compose stop kb workflow >/dev/null 2>&1 || true

revoke_superuser() {
  docker compose exec -T postgres psql -v ON_ERROR_STOP=1 -U postgres -d postgres \
    -c 'ALTER ROLE krakozhia NOSUPERUSER;' >/dev/null 2>&1 || true
}
trap revoke_superuser EXIT

docker compose exec -T postgres psql -v ON_ERROR_STOP=1 -U postgres -d postgres <<'EOSQL'
SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = 'krakozhia' AND pid <> pg_backend_pid();
DROP DATABASE IF EXISTS krakozhia;
CREATE DATABASE krakozhia WITH OWNER krakozhia ENCODING 'UTF8' LC_COLLATE 'C' LC_CTYPE 'C' TEMPLATE template0;
ALTER ROLE krakozhia SUPERUSER;
EOSQL

docker compose exec -T postgres pg_restore \
  -U postgres \
  --no-owner \
  --no-privileges \
  --role=krakozhia \
  --exit-on-error \
  -d krakozhia < "$PG_DUMP"

revoke_superuser
trap - EXIT

echo "==> Verifying krakozhia database row counts and role privileges"
docker compose exec -T postgres psql -v ON_ERROR_STOP=1 -U postgres -d krakozhia <<'EOSQL'
SELECT rolname, rolsuper FROM pg_roles WHERE rolname = 'krakozhia';
SELECT table_name, (xpath('/row/cnt/text()', query_to_xml(format('SELECT count(*) AS cnt FROM %I.%I', table_schema, table_name), false, true, '')))[1]::text::int AS row_count
FROM information_schema.tables
WHERE table_schema = 'public' AND table_type = 'BASE TABLE'
ORDER BY table_name;
EOSQL

echo "==> Starting rustfs and mirroring S3 objects"
docker compose up -d --wait rustfs
rustfs_cid=$(docker compose ps -q rustfs)
docker_net=$(docker inspect -f '{{range $k, $v := .NetworkSettings.Networks}}{{$k}}{{"\n"}}{{end}}' "$rustfs_cid" | head -n 1)

rc_env_file=$(mktemp)
chmod 0600 "$rc_env_file"
cleanup_rc_env() {
  rm -f "$rc_env_file"
}
trap cleanup_rc_env EXIT

python3 - "$REPO_ROOT/.secrets" "$rc_env_file" <<'PY'
import pathlib
import sys
import urllib.parse

secrets_dir = pathlib.Path(sys.argv[1])
env_file = pathlib.Path(sys.argv[2])
ak = urllib.parse.quote((secrets_dir / "rustfs-access-key").read_text().strip(), safe="")
sk = urllib.parse.quote((secrets_dir / "rustfs-secret-key").read_text().strip(), safe="")
env_file.write_text(f"RC_HOST_local=http://{ak}:{sk}@rustfs:9000\nRC_CONFIG_DIR=/tmp/rc\n")
PY

expected_count=$(grep -c . "$S3_LIST")
actual_count=$(docker run --rm \
  --network "$docker_net" \
  --user "$(id -u):$(id -g)" \
  --env-file "$rc_env_file" \
  --tmpfs /tmp:size=64m \
  -v "$S3_SRC:/backup:ro" \
  --entrypoint /bin/sh \
  ghcr.io/rustfs/rustfs:1.1.0 \
  -ec '
    /usr/bin/rc bucket create --ignore-existing local/krakozhia >/dev/null
    /usr/bin/rc mirror /backup/ local/krakozhia/ --overwrite --summary >&2
    /usr/bin/rc object list -r --json --summarize local/krakozhia/
  ' | python3 -c 'import json, sys; print(json.load(sys.stdin)["summary"]["total_objects"])')
rm -f "$rc_env_file"
trap - EXIT

actual_count=$(printf '%s' "$actual_count" | tr -d '[:space:]')
echo "RustFS object count: actual=$actual_count expected=$expected_count"
if [ "$actual_count" != "$expected_count" ]; then
  echo "WARNING: RustFS object count mismatch (actual=$actual_count expected=$expected_count)" >&2
  exit 1
fi

echo "==> Starting full local stack"
docker compose up -d
