#!/bin/sh
set -eu

WORK_ROOT="${KRAKOZHIA_WORK_ROOT:-${XDG_STATE_HOME:-$HOME/.local/state}/krakozhia/worker}"
REPO_ROOTS="${KRAKOZHIA_REPO_ROOTS:-}"

# Append parsed --repo-root flags, then rotate caller arguments behind them to preserve order using POSIX positional parameters.
orig_count=$#
if [ -n "$REPO_ROOTS" ]; then
  remaining="$REPO_ROOTS:"
  while [ -n "$remaining" ]; do
    root="${remaining%%:*}"
    remaining="${remaining#*:}"
    if [ -n "$root" ]; then
      set -- "$@" --repo-root "$root"
    fi
  done
fi

i=0
while [ "$i" -lt "$orig_count" ]; do
  arg="$1"
  shift
  set -- "$@" "$arg"
  i=$((i + 1))
done

exec krakozhia review worker --workflow-worker=false --reviewers agy,codex --work-root "$WORK_ROOT" "$@"
