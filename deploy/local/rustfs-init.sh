#!/bin/sh
set -eu

RC_CONFIG_DIR=$(mktemp -d /tmp/rc-init.XXXXXX)
cleanup() {
  rm -rf "$RC_CONFIG_DIR"
}
on_signal() {
  code="$1"
  cleanup
  exit "$code"
}
trap cleanup EXIT
trap 'on_signal 129' HUP
trap 'on_signal 130' INT
trap 'on_signal 143' TERM

ak=$(tr -d '\r\n' < /run/secrets/rustfs_access_key | jq -sRr @uri)
sk=$(tr -d '\r\n' < /run/secrets/rustfs_secret_key | jq -sRr @uri)
export RC_CONFIG_DIR
export RC_HOST_local="http://${ak}:${sk}@rustfs:9000"

/usr/bin/rc bucket create --ignore-existing local/krakozhia >/dev/null

rules_json=$(/usr/bin/rc bucket lifecycle rule list --json local/krakozhia 2>/dev/null || printf '{}')
if printf '%s' "$rules_json" | jq -e '
  (.rules // []) | any(.status == "Enabled" and .prefix == "reviews/" and .expiration.days == 365)
' >/dev/null; then
  echo "rustfs lifecycle rule for reviews/ (365d) already present"
else
  /usr/bin/rc bucket lifecycle rule add --prefix "reviews/" --expiry-days 365 local/krakozhia
fi
