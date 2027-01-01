#!/bin/sh
set -eu

export SQL_PLUGIN=postgres12
export SQL_HOST=postgres
export SQL_PORT=5432
export SQL_USER=temporal
export SQL_PASSWORD="$TEMPORAL_DB_PASSWORD"

init_db_schema() {
  db="$1"
  schema_dir="$2"

  if out=$(temporal-sql-tool --database "$db" setup-schema -v 0.0 2>&1); then
    printf '%s\n' "$out"
  else
    case "$out" in
      *"already exists"*)
        printf 'schema already initialized for %s, continuing to update-schema\n' "$db"
        ;;
      *)
        printf '%s\n' "$out" >&2
        exit 1
        ;;
    esac
  fi

  temporal-sql-tool --database "$db" update-schema -d "$schema_dir"
}

init_db_schema temporal /etc/temporal/schema/postgresql/v12/temporal/versioned
init_db_schema temporal_visibility /etc/temporal/schema/postgresql/v12/visibility/versioned
