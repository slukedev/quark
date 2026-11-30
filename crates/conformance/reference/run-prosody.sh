#!/usr/bin/env bash
# Starts a throwaway Prosody with every optional area enabled and runs the
# suite against it. Used to check the suite itself against a known server.
# Needs: prosody (0.12+), openssl. Extra arguments go to the test binary.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"

if (exec 3<>/dev/tcp/127.0.0.1/5222) 2>/dev/null; then
  echo "port 5222 is already in use; stop the other XMPP server first" >&2
  exit 1
fi

work="$(mktemp -d)"
trap 'kill "$(cat "$work/prosody.pid" 2>/dev/null)" 2>/dev/null || true; rm -rf "$work"' EXIT

mkdir -p "$work/data" "$work/certs"
cd "$work/certs"
openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj "/CN=Conformance Test CA" \
  -keyout ca.key -out ca.crt 2>/dev/null
printf 'subjectAltName=DNS:conformance.test,DNS:*.conformance.test\n' > ext.cnf
openssl req -newkey rsa:2048 -nodes -subj "/CN=conformance.test" \
  -keyout conformance.test.key -out srv.csr 2>/dev/null
openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 30 \
  -extfile ext.cnf -out conformance.test.crt 2>/dev/null
cd "$here"

sed "s#@WORK@#$work#g" "$here/prosody.cfg.lua" > "$work/prosody.cfg.lua"
prosody --config "$work/prosody.cfg.lua" > "$work/stdout.log" 2>&1 &
for _ in $(seq 50); do
  (exec 3<>/dev/tcp/127.0.0.1/5222) 2>/dev/null && break
  sleep 0.1
done

export XMPP_DOMAIN=conformance.test XMPP_HOST=127.0.0.1 XMPP_CA_FILE="$work/certs/ca.crt"
export XMPP_DIRECT_TLS_PORT=5223 XMPP_COMPONENT_HOST=127.0.0.1
export XMPP_COMPONENT_NAME=echo.conformance.test XMPP_COMPONENT_SECRET=s3cret-component
cd "$here/.."
cargo test -p xmpp-conformance --no-fail-fast -- "$@"
