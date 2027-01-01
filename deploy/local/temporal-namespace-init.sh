#!/bin/sh
set -eu

addr="${TEMPORAL_ADDRESS:-temporal:7233}"
i=0
until temporal operator cluster health --address "$addr" >/dev/null 2>&1; do
  i=$((i + 1))
  if [ "$i" -ge 60 ]; then
    echo "timed out waiting for Temporal at $addr" >&2
    exit 1
  fi
  sleep 1
done

if temporal operator namespace describe --address "$addr" default >/dev/null 2>&1; then
  temporal operator namespace update --address "$addr" --retention 7d default
else
  temporal operator namespace create --address "$addr" --retention 7d default
fi
