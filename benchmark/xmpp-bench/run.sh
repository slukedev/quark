#!/usr/bin/env bash
# Runs the same scenarios against both benchmark servers and appends JSON lines to
# results/<timestamp>.jsonl. Run ./setup.sh first.
#
#   ./run.sh                 # full suite, both servers
#   SERVERS=quark ./run.sh   # one server
#   REPEAT=3 ./run.sh        # repeat each scenario
#   SCENARIOS="latency idle-5000" ./run.sh   # only these scenarios
set -euo pipefail
cd "$(dirname "$0")"

LOADGEN_CPUS=${LOADGEN_CPUS:-6-11}  # keep away from the server's cores
SERVERS=${SERVERS:-"ejabberd ejabberd-sqlite ejabberd-noarch quark quark-noarch prosody prosody-noarch"}
REPEAT=${REPEAT:-1}
SCENARIOS=${SCENARIOS:-"login-c50 login-c200 latency tput-50x1 tput-100x10 tput-500x10 idle-5000"}
OUT=${OUT:-results/$(date +%Y%m%d-%H%M%S).jsonl}
mkdir -p results

target() { # variant -> "container domain"
  case $1 in
    ejabberd*) echo "bench-$1 ejabberd.bench" ;;
    quark*)    echo "bench-$1 quark.bench" ;;
    prosody*)  echo "bench-$1 prosody.bench" ;;
  esac
}

# Only the server being measured runs; the others are paused so they can't steal CPU.
focus() {
  for c in $(docker ps -a --filter name=bench- --format '{{.Names}}'); do
    if [ "$c" = "bench-$1" ]; then docker unpause "$c" >/dev/null 2>&1 || true
    else docker pause "$c" >/dev/null 2>&1 || true; fi
  done
}
trap 'for c in $(docker ps -a --filter name=bench- --format "{{.Names}}"); do docker unpause "$c" >/dev/null 2>&1 || true; done' EXIT

# Samples the server container's CPU% and memory every second while a scenario runs.
sample() { # container label
  while :; do
    docker stats --no-stream --format '{{.CPUPerc}} {{.MemUsage}}' "$1" 2>/dev/null \
      | awk -v l="$2" '{gsub("%","",$1); print l, $1, $2}'
  done
}

summarize_stats() { # file -> json fragment
  python3 - "$1" <<'PY'
import sys, re
cpu, mem = [], []
units = {"B":1/2**20, "KiB":1/1024, "MiB":1, "GiB":1024}
for line in open(sys.argv[1]):
    p = line.split()
    if len(p) < 3: continue
    try: cpu.append(float(p[1]))
    except ValueError: continue
    m = re.match(r"([\d.]+)(\w+)", p[2])
    if m: mem.append(float(m.group(1)) * units.get(m.group(2), 1))
if not cpu: print("{}"); sys.exit()
print('{"cpu_avg_pct":%.1f,"cpu_max_pct":%.1f,"mem_max_mib":%.1f}' % (sum(cpu)/len(cpu), max(cpu), max(mem)))
PY
}

bench() { # server label args...
  local server=$1 label=$2; shift 2
  case " $SCENARIOS " in *" $label "*) ;; *) return 0 ;; esac
  read -r container domain <<<"$(target "$server")"
  local stats; stats=$(mktemp)
  local before; before=$(docker stats --no-stream --format '{{.MemUsage}}' "$container" | awk '{print $1}')
  sample "$container" "$label" >"$stats" & local sp=$!
  local line
  line=$(docker run --rm --network xmppbench --cpuset-cpus "$LOADGEN_CPUS" --ulimit nofile=200000:200000 \
           xmppbench:local -addr "$container:5222" -domain "$domain" -label "$server/$label" "$@")
  kill $sp 2>/dev/null; wait $sp 2>/dev/null || true
  local s; s=$(summarize_stats "$stats"); rm -f "$stats"
  # merge server resource stats into the loadgen's JSON line
  python3 -c 'import json,sys; a=json.loads(sys.argv[1]); a["server"]=json.loads(sys.argv[2]); a["server"]["mem_before"]=sys.argv[3]; print(json.dumps(a))' "$line" "$s" "$before" | tee -a "$OUT"
  sleep 5 # let the server settle between scenarios
}

for r in $(seq "$REPEAT"); do
  for s in $SERVERS; do
    echo "== $s (round $r)" >&2
    focus "$s"; sleep 3
    # Sign-in rate and latency: 2000 full sign-ins, 50 and 200 at a time.
    bench "$s" login-c50   -scenario login -users 2000 -concurrency 50
    bench "$s" login-c200  -scenario login -users 2000 -concurrency 200
    # One-to-one message latency at light load: 10 pairs, 1 message in flight each.
    bench "$s" latency     -scenario msg -pairs 10   -window 1  -duration 20s
    # Throughput: 50 pairs x 1, 100 pairs x 10, 500 pairs x 10 in flight.
    bench "$s" tput-50x1   -scenario msg -pairs 50   -window 1  -duration 30s
    bench "$s" tput-100x10 -scenario msg -pairs 100  -window 10 -duration 30s
    bench "$s" tput-500x10 -scenario msg -pairs 500  -window 10 -duration 30s
    # Memory with 5000 idle signed-in clients (read mem_max_mib).
    bench "$s" idle-5000   -scenario idle -users 5000 -concurrency 200 -duration 20s
  done
done

echo "results: $OUT" >&2
python3 report.py "$OUT"
