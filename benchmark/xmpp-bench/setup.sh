#!/usr/bin/env bash
# Starts the benchmark servers on an isolated Docker network and creates the test users.
# Production ejabberd/Quark are not touched. Every server gets the same CPU cores and
# memory cap; run.sh pauses all but the one being measured.
#
#   ./setup.sh                       # all variants, 5000 users each
#   USERS=2000 ./setup.sh
#   VARIANTS="ejabberd quark" ./setup.sh
#
# Variants:
#   ejabberd          stock ejabberd.yml (Mnesia, message archive on), host + shaper changed
#   ejabberd-sqlite   same, all data in SQLite (WAL mode, like Quark's database)
#   ejabberd-noarch   same as ejabberd, mod_mam removed (no message archive)
#   quark             stock Quark (history kept 3 months)
#   quark-noarch      Quark with history "off"
#   prosody           stock Prosody image (internal file storage), message archive (mod_mam) on,
#                     c2s rate limit lifted (stock: 10kb/s per client)
#   prosody-noarch    same, no message archive
set -euo pipefail
cd "$(dirname "$0")"

USERS=${USERS:-5000}
SERVER_CPUS=${SERVER_CPUS:-0-3}
SERVER_MEM=${SERVER_MEM:-4g}
EJABBERD_IMAGE=${EJABBERD_IMAGE:-ghcr.io/processone/ejabberd:latest}
QUARK_IMAGE=${QUARK_IMAGE:-ghcr.io/slukedev/quark:edge}
PROSODY_IMAGE=${PROSODY_IMAGE:-prosodyim/prosody:13.0}
VARIANTS=${VARIANTS:-"ejabberd ejabberd-sqlite ejabberd-noarch quark quark-noarch prosody prosody-noarch"}
LIMITS=(--network xmppbench --cpuset-cpus "$SERVER_CPUS" --memory "$SERVER_MEM" --ulimit nofile=200000:200000)

docker network create xmppbench >/dev/null 2>&1 || true
docker build -q -t xmppbench:local loadgen >/dev/null
docker pull -q "$EJABBERD_IMAGE" >/dev/null
docker pull -q "$QUARK_IMAGE" >/dev/null
docker pull -q "$PROSODY_IMAGE" >/dev/null

ejabberd() { # name config [sqlite]
  local name=bench-$1 conf=$2 vol=bench-$1-db
  docker rm -f "$name" >/dev/null 2>&1 || true
  docker volume rm -f "$vol" >/dev/null 2>&1 || true
  docker volume create "$vol" >/dev/null
  if [ "${3:-}" = sqlite ]; then
    # journal_mode=WAL is stored in the file, so create it before ejabberd does.
    docker run --rm --user 0 -v "$vol:/d" keinos/sqlite3 sqlite3 /d/ejabberd.db "PRAGMA journal_mode=WAL;" >/dev/null
  fi
  docker run --rm -v "$vol:/d" alpine chown -R 9000:9000 /d
  # The image sometimes starts before its ../sockets dir exists (listener fails with enoent);
  # a tmpfs there makes it always present.
  docker run -d --name "$name" "${LIMITS[@]}" -v "$vol:/opt/ejabberd/database" \
    --tmpfs /opt/ejabberd/sockets:uid=9000,gid=9000,mode=0700 \
    -v "$PWD/servers/ejabberd/$conf:/opt/ejabberd/conf/ejabberd.yml:ro" "$EJABBERD_IMAGE" >/dev/null
  until docker exec "$name" ejabberdctl status >/dev/null 2>&1; do sleep 1; done
  echo "$name up; registering $USERS users"
  docker exec "$name" sh -c "i=1; while [ \$i -le $USERS ]; do ejabberdctl register bench\$i ejabberd.bench benchpass >/dev/null 2>&1; i=\$((i+1)); done"
  echo "$name: $(docker exec "$name" ejabberdctl registered_users ejabberd.bench | wc -l) users"
}

quark() { # name history
  local name=bench-$1 vol=bench-$1-data cfg=bench-$1-cfg
  docker rm -f "$name" >/dev/null 2>&1 || true
  docker volume rm -f "$vol" "$cfg" >/dev/null 2>&1 || true
  docker volume create "$vol" >/dev/null; docker volume create "$cfg" >/dev/null
  docker run --rm -v "$cfg:/c" -v "$PWD/servers/quark/quark.toml:/src.toml:ro" alpine cp /src.toml /c/quark.toml
  docker run -d --name "$name" "${LIMITS[@]}" -v "$cfg:/etc/quark" -v "$vol:/var/lib/quark" "$QUARK_IMAGE" >/dev/null
  until echo '{"cmd":"status"}' | docker exec -i "$name" quark ctl >/dev/null 2>&1; do sleep 1; done
  # settings.set takes the whole settings object: read it, change history, write it back.
  local settings
  settings=$(echo '{"cmd":"settings.get","args":{"host":"quark.bench"}}' | docker exec -i "$name" quark ctl)
  python3 -c 'import json,sys; v=json.loads(sys.argv[1])["value"]; v["history"]=sys.argv[2]; print(json.dumps({"cmd":"settings.set","args":{"host":"quark.bench","settings":v}}))' "$settings" "$2" \
    | docker exec -i "$name" quark ctl >/dev/null
  echo "$name up (history $2); creating $USERS users"
  docker exec "$name" sh -c "i=1; while [ \$i -le $USERS ]; do echo '{\"cmd\":\"account.create\",\"args\":{\"host\":\"quark.bench\",\"user\":\"bench'\$i'\",\"password\":\"benchpass\"}}' | quark ctl >/dev/null; i=\$((i+1)); done"
}

prosody() { # name archive(yes|no)
  local name=bench-$1 certs=bench-$1-certs data=bench-$1-data
  docker rm -f "$name" >/dev/null 2>&1 || true
  docker volume rm -f "$certs" "$data" >/dev/null 2>&1 || true
  docker volume create "$certs" >/dev/null; docker volume create "$data" >/dev/null
  # self-signed certificate, readable by the prosody user (uid 100)
  docker run --rm -v "$certs:/c" alpine sh -c 'apk add -q openssl >/dev/null &&
    openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=prosody.bench" \
      -addext "subjectAltName=DNS:prosody.bench" -keyout /c/prosody.bench.key -out /c/prosody.bench.crt 2>/dev/null &&
    chown 100:102 /c/* && chmod 640 /c/prosody.bench.key'
  docker run --rm -v "$data:/d" alpine chown 100:102 /d
  local env=(-e PROSODY_VIRTUAL_HOSTS=prosody.bench -e PROSODY_C2S_RATE_LIMIT=100mb/s)
  [ "$2" = yes ] && env+=(-e PROSODY_RETENTION_DAYS=7)   # this is what enables mod_mam in the image
  # Start prosody directly as its user: the image's entrypoint uses runuser, whose PAM limits
  # drop the open-files soft limit to 1024 (Prosody then fails past ~1000 clients).
  docker run -d --name "$name" "${LIMITS[@]}" "${env[@]}" --user 100:102 --entrypoint /usr/bin/tini \
    -v "$certs:/etc/prosody/certs" -v "$data:/var/lib/prosody" "$PROSODY_IMAGE" -- prosody -F >/dev/null
  until docker exec "$name" prosodyctl shell <<<'server:version()' 2>/dev/null | grep -q 'administration console'; do sleep 1; done
  echo "$name up (archive $2); creating $USERS users"
  # one admin-shell session for all users (one prosodyctl per user would take ~25 min)
  for i in $(seq 1 "$USERS"); do echo "user:create(\"bench$i@prosody.bench\",\"benchpass\")"; done \
    | docker exec -i "$name" prosodyctl shell >/dev/null
}

for v in $VARIANTS; do
  case $v in
    ejabberd)        ejabberd ejabberd ejabberd.yml ;;
    ejabberd-sqlite) ejabberd ejabberd-sqlite ejabberd-sqlite.yml sqlite ;;
    ejabberd-noarch) ejabberd ejabberd-noarch ejabberd-noarchive.yml ;;
    quark)           quark quark 3m ;;
    quark-noarch)    quark quark-noarch off ;;
    prosody)         prosody prosody yes ;;
    prosody-noarch)  prosody prosody-noarch no ;;
    *) echo "unknown variant $v" >&2; exit 2 ;;
  esac
done
echo "ready: $(docker ps --filter name=bench- --format '{{.Names}}' | tr '\n' ' ')"
