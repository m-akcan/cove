#!/usr/bin/env bash
# Engine micro-benchmarks. Usage:
#   bench/run.sh cove                 # DOCKER_HOST=unix://$HOME/.cove/run/docker.sock
#   bench/run.sh orbstack              # docker --context orbstack
#   bench/run.sh colima                # docker --context colima
# Never switches the current docker context; only creates short-lived
# --rm containers plus one temporary nginx it removes again.
set -euo pipefail
name=${1:?engine name: cove | orbstack | colima}
case "$name" in
  cove) D=(docker -H "unix://$HOME/.cove/run/docker.sock") ;;
  *) D=(docker --context "$name") ;;
esac
IMG=alpine:3.25
PORT=${BENCH_PORT:-18089}
WORK=/private/tmp/cove-bench-$name
rm -rf "$WORK"; mkdir -p "$WORK"

now() { python3 -c 'import time; print(time.perf_counter())'; }
ms() { python3 -c "print(round(($2-$1)*1000))"; }
median() { sort -n | awk '{a[NR]=$1} END{print a[int((NR+1)/2)]}'; }

"${D[@]}" image inspect $IMG >/dev/null 2>&1 || "${D[@]}" pull -q $IMG >/dev/null
"${D[@]}" image inspect nginx:alpine >/dev/null 2>&1 || "${D[@]}" pull -q nginx:alpine >/dev/null

# 1. container start→exit latency
for i in $(seq 1 10); do
  a=$(now); "${D[@]}" run --rm $IMG true; b=$(now); ms $a $b
done | median > "$WORK/run"

# 2. bind mount (host directory) I/O
bind() { "${D[@]}" run --rm -v "$WORK:/w" $IMG sh -c "$1"; }
a=$(now); bind 'dd if=/dev/zero of=/w/big bs=1M count=512 2>/dev/null; sync'; b=$(now)
echo "$(python3 -c "print(round(512/($b-$a)))")" > "$WORK/bind_write"
a=$(now); bind 'cat /w/big > /dev/null'; b=$(now)
echo "$(python3 -c "print(round(512/($b-$a)))")" > "$WORK/bind_read"
rm -f "$WORK/big"
# time measured inside the container (10 ms resolution), so docker-run overhead is excluded
inner() { bind "t0=\$(cut -d' ' -f1 /proc/uptime); $1; t1=\$(cut -d' ' -f1 /proc/uptime); echo \"\$t0 \$t1\" | awk '{print int((\$2-\$1)*1000)}'"; }
inner 'mkdir /w/s && cd /w/s && for d in $(seq 1 20); do mkdir $d; for f in $(seq 1 100); do echo x > $d/$f; done; done' > "$WORK/small_create"
inner 'find /w/s -type f | wc -l >/dev/null; cat /w/s/*/* >/dev/null' > "$WORK/small_read"
inner 'rm -rf /w/s' > "$WORK/small_rm"

# 3. container-local (overlay on the VM disk) write
a=$(now); "${D[@]}" run --rm $IMG sh -c 'dd if=/dev/zero of=/f bs=1M count=512 2>/dev/null; sync'; b=$(now)
echo "$(python3 -c "print(round(512/($b-$a)))")" > "$WORK/disk_write"

# 4. published port: 200 sequential HTTP requests from macOS
cid=$("${D[@]}" run -d --rm -p 127.0.0.1:$PORT:80 nginx:alpine)
for i in $(seq 1 50); do curl -fs -o /dev/null http://127.0.0.1:$PORT/ && break; sleep 0.1; done
a=$(now); for i in $(seq 1 200); do curl -fs -o /dev/null http://127.0.0.1:$PORT/; done; b=$(now)
python3 -c "print(round(($b-$a)*1000/200, 2))" > "$WORK/http"
"${D[@]}" rm -f "$cid" >/dev/null

printf '%-10s run=%sms  bind_write=%sMB/s  bind_read=%sMB/s  2000-files create=%sms read=%sms rm=%sms  disk_write=%sMB/s  http=%sms/req\n' \
  "$name" "$(cat $WORK/run)" "$(cat $WORK/bind_write)" "$(cat $WORK/bind_read)" \
  "$(cat $WORK/small_create)" "$(cat $WORK/small_read)" "$(cat $WORK/small_rm)" \
  "$(cat $WORK/disk_write)" "$(cat $WORK/http)"
rm -rf "$WORK"
