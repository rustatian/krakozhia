#!/bin/sh
set -eu

REPO_ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
BACKUP_DIR="${1:-$HOME/Downloads/migration-backup-2026-12-30}"
if [ ! -d "$BACKUP_DIR" ]; then
  echo "missing backup directory: $BACKUP_DIR" >&2
  exit 1
fi
BACKUP_DIR=$(CDPATH='' cd -- "$BACKUP_DIR" && pwd)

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
    tmp_path = path.parent / f".{path.name}.tmp-{secrets.token_hex(6)}"
    fd = os.open(tmp_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(content)
            os.fchmod(handle.fileno(), mode)
        os.replace(tmp_path, path)
    except Exception:
        try:
            os.unlink(tmp_path)
        except FileNotFoundError:
            pass
        raise

secrets_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
os.chmod(secrets_dir, 0o700)
config_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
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

echo "==> Starting postgres, syncing role passwords, and restoring krakozhia database"
docker compose up -d --wait postgres
docker compose stop kb workflow >/dev/null 2>&1 || true

docker compose exec -T postgres sh -eu -c '
  psql -v ON_ERROR_STOP=1 -U postgres -d postgres \
    -v pg_pw="$POSTGRES_PASSWORD" \
    -v krakozhia_pw="$KRAKOZHIA_DB_PASSWORD" \
    -v temporal_pw="$TEMPORAL_DB_PASSWORD" <<'\''EOSQL'\''
ALTER ROLE postgres WITH PASSWORD :'\''pg_pw'\'';
ALTER ROLE krakozhia WITH PASSWORD :'\''krakozhia_pw'\'';
ALTER ROLE temporal WITH PASSWORD :'\''temporal_pw'\'';
EOSQL
'

revoke_superuser_best_effort() {
  docker compose exec -T postgres psql -v ON_ERROR_STOP=1 -U postgres -d postgres \
    -c 'ALTER ROLE krakozhia NOSUPERUSER;' >/dev/null 2>&1 || true
}
on_db_signal() {
  code="$1"
  revoke_superuser_best_effort
  exit "$code"
}
trap revoke_superuser_best_effort EXIT
trap 'on_db_signal 129' HUP
trap 'on_db_signal 130' INT
trap 'on_db_signal 143' TERM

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

docker compose exec -T postgres psql -v ON_ERROR_STOP=1 -U postgres -d postgres \
  -c 'ALTER ROLE krakozhia NOSUPERUSER;'
trap - EXIT INT TERM HUP

echo "==> Verifying krakozhia database row counts and role privileges"
docker compose exec -T postgres psql -v ON_ERROR_STOP=1 -U postgres -d krakozhia <<'EOSQL'
DO $$
DECLARE
  is_super boolean;
  tbl text;
  row_cnt bigint;
  required_tables text[] := ARRAY[
    'kb_benchmarks',
    'kb_chunks',
    'kb_documents',
    'kb_projects',
    'kb_review_audits',
    'kb_review_findings',
    'kb_review_revisions',
    'kb_reviews',
    'schema_migrations'
  ];
BEGIN
  SELECT rolsuper INTO is_super FROM pg_roles WHERE rolname = 'krakozhia';
  IF is_super IS NULL THEN
    RAISE EXCEPTION 'role krakozhia is missing';
  END IF;
  IF is_super THEN
    RAISE EXCEPTION 'role krakozhia still has SUPERUSER privilege';
  END IF;
  FOREACH tbl IN ARRAY required_tables LOOP
    IF to_regclass(format('public.%I', tbl)) IS NULL THEN
      RAISE EXCEPTION 'missing required table public.%', tbl;
    END IF;
    EXECUTE format('SELECT count(*) FROM public.%I', tbl) INTO row_cnt;
    IF row_cnt <= 0 THEN
      RAISE EXCEPTION 'required table public.% is empty', tbl;
    END IF;
  END LOOP;
END $$;

SELECT rolname, rolsuper FROM pg_roles WHERE rolname = 'krakozhia';
SELECT table_name, (xpath('/row/cnt/text()', query_to_xml(format('SELECT count(*) AS cnt FROM %I.%I', table_schema, table_name), false, true, '')))[1]::text::int AS row_count
FROM information_schema.tables
WHERE table_schema = 'public' AND table_type = 'BASE TABLE'
ORDER BY table_name;
EOSQL

echo "==> Starting rustfs, initializing bucket lifecycle, and mirroring S3 objects"
docker compose up -d --wait rustfs
docker compose run --rm rustfs-init
rustfs_cid=$(docker compose ps -q rustfs)
docker_net=$(docker inspect -f '{{range $k, $v := .NetworkSettings.Networks}}{{$k}}{{"\n"}}{{end}}' "$rustfs_cid" | head -n 1)

rc_env_file=$(mktemp)
rc_list_file=$(mktemp)
chmod 0600 "$rc_env_file" "$rc_list_file"
cleanup_rc_tmp() {
  rm -f "$rc_env_file" "$rc_list_file"
}
on_rc_signal() {
  code="$1"
  cleanup_rc_tmp
  exit "$code"
}
trap cleanup_rc_tmp EXIT
trap 'on_rc_signal 129' HUP
trap 'on_rc_signal 130' INT
trap 'on_rc_signal 143' TERM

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

docker run --rm \
  --network "$docker_net" \
  --user "$(id -u):$(id -g)" \
  --env-file "$rc_env_file" \
  --tmpfs /tmp:size=64m \
  -v "$S3_SRC:/backup:ro" \
  --entrypoint /bin/sh \
  ghcr.io/rustfs/rustfs:1.1.0 \
  -ec '
    /usr/bin/rc mirror /backup/ local/krakozhia/ --overwrite --remove --summary >&2
    /usr/bin/rc object list -r --json local/krakozhia/
  ' > "$rc_list_file"

python3 - "$S3_SRC" "$S3_LIST" "$rc_list_file" <<'PY'
import json
import pathlib
import sys

s3_src = pathlib.Path(sys.argv[1])
s3_list = pathlib.Path(sys.argv[2])
rc_list_file = pathlib.Path(sys.argv[3])

disk_objects = {
    path.relative_to(s3_src).as_posix(): path.stat().st_size
    for path in s3_src.rglob("*")
    if path.is_file()
}

manifest_objects = {}
for raw_line in s3_list.read_text().splitlines():
    line = raw_line.strip()
    if not line:
        continue
    parts = line.split(None, 3)
    if len(parts) != 4:
        raise SystemExit(f"unexpected s3-object-list.txt line: {raw_line}")
    manifest_objects[parts[3]] = int(parts[2])

payload = json.loads(rc_list_file.read_text())
actual_objects = {
    item["key"]: int(item["size_bytes"])
    for item in payload.get("items", [])
    if not item.get("is_dir", False)
}

if actual_objects != disk_objects:
    missing = sorted(disk_objects.keys() - actual_objects.keys())
    extra = sorted(actual_objects.keys() - disk_objects.keys())
    mismatched = sorted(
        key for key in disk_objects.keys() & actual_objects.keys()
        if disk_objects[key] != actual_objects[key]
    )
    raise SystemExit(
        f"RustFS objects do not match backup directory: "
        f"missing={missing[:5]} extra={extra[:5]} size_mismatch={mismatched[:5]}"
    )

if actual_objects != manifest_objects:
    missing = sorted(manifest_objects.keys() - actual_objects.keys())
    extra = sorted(actual_objects.keys() - manifest_objects.keys())
    mismatched = sorted(
        key for key in manifest_objects.keys() & actual_objects.keys()
        if manifest_objects[key] != actual_objects[key]
    )
    raise SystemExit(
        f"RustFS objects do not match s3-object-list.txt: "
        f"missing={missing[:5]} extra={extra[:5]} size_mismatch={mismatched[:5]}"
    )

print(f"RustFS objects verified: count={len(actual_objects)} bytes={sum(actual_objects.values())}")
PY

cleanup_rc_tmp
trap - EXIT INT TERM HUP

echo "==> Starting full local stack"
docker compose up -d
