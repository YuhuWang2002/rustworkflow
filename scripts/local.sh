#!/usr/bin/env bash
# Local development only. Owns its database, never uses an existing PG cluster.
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077
[[ ${RF_LOCAL_INSTANCE:-demo} =~ ^[a-zA-Z0-9_-]+$ ]] || exit 1
root=$PWD/.local/${RF_LOCAL_INSTANCE:-demo}
bin=${RF_LOCAL_BIN:-$PWD/target/release/rustflow}
mkdir -p "$root"
config=$root/env
cmd=${1:-up}
if [[ ! -f $config && $cmd == up ]]; then
  cat > "$config.tmp" <<VARS
PGPORT=${RF_LOCAL_PGPORT:-55449}
HTTP_PORT=${RF_LOCAL_PORT:-17868}
ADMIN_PASS=$(openssl rand -hex 24)
META_PASS=$(openssl rand -hex 24)
TARGET_PASS=$(openssl rand -hex 24)
N8N_API_KEY=$(openssl rand -hex 32)
N8N_ENCRYPTION_KEY=$(openssl rand -hex 32)
RUSTFLOW_WEBHOOK_KEY=$(openssl rand -hex 24)
VARS
  mv "$config.tmp" "$config"
fi
[[ -f $config ]] || { echo "Run scripts/local.sh up first" >&2; exit 1; }
if [[ $cmd == up ]] && ! grep -q '^REDIS_PORT=' "$config"; then
  cat >>"$config" <<VARS
REDIS_PORT=${RF_LOCAL_REDIS_PORT:-16389}
BROKER_PORT=${RF_LOCAL_BROKER_PORT:-17869}
QUEUE_BULL_REDIS_PASSWORD=$(openssl rand -hex 32)
N8N_RUNNERS_AUTH_TOKEN=$(openssl rand -hex 32)
VARS
fi
# shellcheck disable=SC1090
source "$config"
if [[ $cmd == key ]]; then printf '%s\n' "$N8N_API_KEY"; exit; fi
if [[ $cmd == webhook-key ]]; then printf '%s\n' "$RUSTFLOW_WEBHOOK_KEY"; exit; fi
[[ $PGPORT =~ ^[0-9]+$ && $HTTP_PORT =~ ^[0-9]+$ ]] || exit 1
unset REDIS_URL
export PATH="$PWD/.local/redis/bin:$PATH"
export QUEUE_BULL_REDIS_PORT=$REDIS_PORT QUEUE_BULL_REDIS_HOST=127.0.0.1 QUEUE_BULL_REDIS_PASSWORD
export QUEUE_BULL_PREFIX=rustflow_local QUEUE_BULL_REDIS_DB=0
export DATABASE_URL="postgresql://rfmeta:$META_PASS@127.0.0.1:$PGPORT/rustflow?sslmode=disable"
export N8N_ENCRYPTION_KEY
export PGHOST=127.0.0.1 PGPORT no_proxy=127.0.0.1 NO_PROXY=127.0.0.1
base=http://127.0.0.1:$HTTP_PORT
if [[ -d $PWD/.local/pg/usr/lib/postgresql/16/bin ]]; then
  export PATH="$PWD/.local/pg/usr/lib/postgresql/16/bin:$PATH"
  export LD_LIBRARY_PATH="$PWD/.local/pg/usr/lib/x86_64-linux-gnu:${LD_LIBRARY_PATH:-}"
elif command -v pg_config >/dev/null; then
  export PATH="$(pg_config --bindir):$PATH"
fi
for tool in pg_ctl initdb psql redis-server redis-cli; do
  command -v "$tool" >/dev/null || { echo "Missing dependency ($tool)" >&2; exit 1; }
done
redis_local() {
  REDISCLI_AUTH=$QUEUE_BULL_REDIS_PASSWORD timeout 2 redis-cli -h 127.0.0.1 -p "$REDIS_PORT" "$@"
}
start_redis() {
  if [[ -s $root/redis.pid && $(redis_local PING 2>/dev/null) == PONG ]]; then return; fi
  mkdir -p "$root/redis"
  cat >"$root/redis.conf" <<CONF
bind 127.0.0.1
port $REDIS_PORT
protected-mode yes
requirepass $QUEUE_BULL_REDIS_PASSWORD
appendonly yes
appendfsync everysec
maxmemory-policy noeviction
dir "$root/redis"
pidfile "$root/redis.pid"
logfile "$root/redis.log"
daemonize yes
CONF
  redis-server "$root/redis.conf"
  for _ in {1..50}; do
    if [[ -s $root/redis.pid && $(redis_local PING 2>/dev/null) == PONG ]]; then return; fi
    sleep 0.1
  done
  echo "Check $root/redis.log" >&2
  exit 1
}
pg_running() { pg_ctl -D "$root/db" status >/dev/null 2>&1; }
start_db() {
  if [[ ! -s $root/db/PG_VERSION ]]; then
    printf '%s\n' "$ADMIN_PASS" >"$root/init-pass"
    initdb -D "$root/db" --no-instructions -U rfadmin -A scram-sha-256 \
      --locale=C --encoding=UTF8 --pwfile="$root/init-pass" >/dev/null
    rm "$root/init-pass"
    cat >>"$root/db/postgresql.conf" <<PG
listen_addresses = '127.0.0.1'
port = $PGPORT
unix_socket_directories = ''
jit = off
PG
  fi
  if ! pg_running; then
    pg_ctl -w -D "$root/db" -l "$root/postgres.log" -o "-p $PGPORT" start
  fi
  if [[ ! -e $root/roles-ready ]]; then
    PGPASSWORD=$ADMIN_PASS psql -X -v ON_ERROR_STOP=1 -U rfadmin -d postgres <<SQL
SELECT 'CREATE ROLE rfmeta LOGIN PASSWORD ''$META_PASS''' WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname='rfmeta') \gexec
SELECT 'CREATE ROLE rfdata LOGIN PASSWORD ''$TARGET_PASS''' WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname='rfdata') \gexec
SELECT 'CREATE DATABASE rustflow OWNER rfmeta' WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname='rustflow') \gexec
SELECT 'CREATE DATABASE business OWNER rfdata' WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname='business') \gexec
REVOKE ALL ON DATABASE rustflow FROM PUBLIC;
REVOKE ALL ON DATABASE business FROM PUBLIC;
SQL
    PGPASSWORD=$TARGET_PASS psql -X -v ON_ERROR_STOP=1 -U rfdata -d business \
      -c 'CREATE TABLE IF NOT EXISTS rf_demo_events(event_id text PRIMARY KEY, message text NOT NULL)'
    touch "$root/roles-ready"
  fi
}
running() {
  [[ -s $root/$1.pid ]] || return 1
  local pid
  pid=$(cat "$root/$1.pid")
  [[ $pid =~ ^[0-9]+$ && $(readlink "/proc/$pid/cwd") == "$PWD" ]] && [[ $(ps -p "$pid" -o comm=) == rustflow && $(ps -p "$pid" -o stat=) != Z* ]]
}
start_role() {
  local name=$1
  shift
  if running "$name"; then return; fi
  if [[ $name == master ]]; then
    N8N_API_KEY=$N8N_API_KEY RUSTFLOW_WEBHOOK_KEY=$RUSTFLOW_WEBHOOK_KEY \
      setsid "$bin" "$@" >>"$root/$name.log" 2>&1 </dev/null &
  elif [[ $name == runner-* ]]; then
    env -i PATH="$PATH" HOME="$HOME" N8N_RUNNERS_AUTH_TOKEN="$N8N_RUNNERS_AUTH_TOKEN" \
      setsid "$bin" "$@" >>"$root/$name.log" 2>&1 </dev/null &
  else
    N8N_RUNNERS_AUTH_TOKEN=$N8N_RUNNERS_AUTH_TOKEN setsid "$bin" "$@" >>"$root/$name.log" 2>&1 </dev/null &
  fi
  echo $! > "$root/$name.pid"
}
stop_role() {
  if running "$1"; then
    kill -TERM "$(cat "$root/$1.pid")"
    for _ in {1..300}; do
      if ! running "$1"; then break; fi
      sleep 0.1
    done
    if running "$1"; then echo "$1 is still draining. Retry down later." >&2; exit 1; fi
  fi
  rm -f "$root/$1.pid"
}
demo() {
  TARGET_PASS=$TARGET_PASS N8N_API_KEY=$N8N_API_KEY python3 scripts/demo.py "$base"
}
case "$cmd" in
  up)
    want="rustflow $(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
    if [[ ! -x $bin ]] || [[ $("$bin" --version) != "$want" ]]; then cargo build --release --locked; fi
    start_db
    start_redis
    start_role master master --bind "127.0.0.1:$HTTP_PORT"
    for _ in {1..60}; do curl --connect-timeout 0.3 -fs "$base/healthz/readiness" >/dev/null && break; sleep 0.2; done
    running master || { echo "Check $root/master.log" >&2; exit 1; }
    for n in 1 2; do
      port=$((BROKER_PORT+n-1))
      start_role "worker-$n" worker --id "local-$n" --concurrency 2 --broker-port "$port"
      for _ in {1..40}; do curl --connect-timeout 0.3 -fs "http://127.0.0.1:$port/healthz" >/dev/null && break; sleep 0.1; done
      running "worker-$n" || { echo "Check $root/worker-$n.log" >&2; exit 1; }
      start_role "runner-$n" task-runner --id "runner-$n" --concurrency 2 --broker-uri "http://127.0.0.1:$port"
    done
    for _ in {1..40}; do
      if curl -fs --config - "$base/api/v1/cluster" <<<"header = \"X-N8N-API-KEY: $N8N_API_KEY\"" |
         python3 -c 'import sys,json; sys.exit(sum(bool(w["runners"]) for w in json.load(sys.stdin)["workers"]) < 2)'; then
        ready=1
        break
      fi
      sleep 0.2
    done
    [[ ${ready:-0} == 1 ]] || { echo "Worker or runner unavailable, check $root logs" >&2; exit 1; }
    if [[ ! -e $root/demo-ready ]]; then demo; touch "$root/demo-ready"; fi
    echo "RustFlow → $base   API Key → ${RF_LOCAL_SCRIPT:-scripts/local.sh} key"
    ;;
  showcase) N8N_API_KEY=$N8N_API_KEY python3 scripts/showcase.py "$base" ;;
  demo) demo ;;
  test)
    pg_running || { echo "Run scripts/local.sh up first" >&2; exit 1; }
    cargo fmt --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo build --locked
    PGUSER=rfdata PGPASSWORD=$TARGET_PASS PGDATABASE=business PGSSLMODE=disable \
      cargo test --locked -- --include-ignored
    test_db="rf_test_$(openssl rand -hex 8)"
    PGPASSWORD=$ADMIN_PASS createdb -U rfadmin -O rfmeta "$test_db"
    trap 'PGPASSWORD=$ADMIN_PASS dropdb -U rfadmin --if-exists "$test_db"; PGPASSWORD=$ADMIN_PASS dropdb -U rfadmin --if-exists "${test_db}_data"' EXIT
    PGPASSWORD=$ADMIN_PASS createdb -U rfadmin -O rfdata "${test_db}_data"
    DATABASE_URL="postgresql://rfmeta:$META_PASS@127.0.0.1:$PGPORT/$test_db?sslmode=disable" \
      TARGET_USER=rfdata TARGET_DB="${test_db}_data" TARGET_PASS=$TARGET_PASS N8N_API_KEY=$N8N_API_KEY \
      RUSTFLOW_BIN="$PWD/target/debug/rustflow" python3 tests/cluster.py
    ;;
  status)
    curl -fsS --config - "$base/api/v1/cluster" <<<"header = \"X-N8N-API-KEY: $N8N_API_KEY\"" | python3 -m json.tool
    ;;
  down)
    for role in master worker-1 worker-2 runner-1 runner-2; do stop_role "$role"; done
    if [[ -s $root/redis.pid && $(redis_local PING 2>/dev/null) == PONG ]]; then redis_local SHUTDOWN; fi
    if pg_running; then pg_ctl -D "$root/db" -m fast -w stop; fi
    ;;
  *) echo "Usage: scripts/local.sh up|status|key|webhook-key|demo|showcase|test|down" >&2; exit 1 ;;
esac
