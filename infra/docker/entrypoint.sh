#!/bin/sh
# Container entrypoint: one process tree, one volume.
#
#   1. initialize PGDATA with the bundled PostgreSQL `initdb` when it is empty
#   2. start the pgrust server on 127.0.0.1:5439 (Unix socket too)
#   3. wait until it accepts connections, create the database once
#   4. run `cafeflow db setup` (migrations + demo seed, idempotent)
#   5. run the API/SPA process in the foreground
#
# Both processes run as uid 1000, so a named volume or a bind mount that the
# host already owns works without a root chown at run time.
#
# Set CAFEFLOW_AUTO_SETUP=0 to keep the schema under external control.
set -eu

PGBIN=/usr/lib/postgresql/18/bin
PGRUST_BIN=/usr/local/bin/pgrust-postgres

PGDATA="${PGDATA:-/app/data/pg}"
PGPORT="${CAFEFLOW_PG_PORT:-5439}"
PGUSER="${CAFEFLOW_DB_USER:-cafeflow}"
PGDATABASE="${CAFEFLOW_DB_NAME:-cafeflow}"
SOCKET_DIR="${CAFEFLOW_PG_SOCKET:-/app/data/pg-sock}"

: "${CAFEFLOW_DB_PASSWORD:?CAFEFLOW_DB_PASSWORD را تنظیم کنید (رمز داخلی پایگاه داده).}"

export PGRUST_PGSHAREDIR="${PGRUST_PGSHAREDIR:-/usr/share/postgresql/18}"
export PGRUST_TZDIR="${PGRUST_TZDIR:-/usr/share/zoneinfo}"
export PGHOST=127.0.0.1
export PGPORT
export PGUSER
export PGPASSWORD="$CAFEFLOW_DB_PASSWORD"

# pgrust needs a large stack for deep query plans, same as its own image.
ulimit -s 65520 2>/dev/null || true
export RUST_MIN_STACK="${RUST_MIN_STACK:-33554432}"

mkdir -p "$PGDATA" "$SOCKET_DIR"

# Docker's default /dev/shm is 64 MB. pgrust's parallel workers need more, and
# without it busy days fail with "could not map dynamic shared memory segment".
shm_mb=$(df -m /dev/shm 2>/dev/null | awk 'NR==2 {print $2}')
if [ -n "${shm_mb:-}" ] && [ "$shm_mb" -lt 256 ]; then
  echo "[db] هشدار: /dev/shm فقط ${shm_mb}MB است؛ کانتینر را با --shm-size=1g اجرا کنید." >&2
fi

psql_admin() {
  "$PGBIN/psql" -w -X -q -tA "$@"
}

if [ ! -f "$PGDATA/PG_VERSION" ]; then
  echo "[db] ساخت پایگاه داده در $PGDATA"
  umask 077
  pwfile="${TMPDIR:-/tmp}/cafeflow-initpw"
  printf '%s' "$CAFEFLOW_DB_PASSWORD" > "$pwfile"
  "$PGBIN/initdb" -D "$PGDATA" -U "$PGUSER" --pwfile="$pwfile" \
    --auth-local=trust --auth-host=scram-sha-256 \
    --encoding=UTF8 --no-locale >/dev/null
  rm -f "$pwfile"
fi

echo "[db] اجرای pgrust روی 127.0.0.1:$PGPORT"
"$PGRUST_BIN" -D "$PGDATA" -k "$SOCKET_DIR" -p "$PGPORT" \
  -c listen_addresses=127.0.0.1 \
  -c io_method=sync \
  -c max_stack_depth=60000 &
PG_PID=$!

stop_database() {
  kill -INT "$PG_PID" 2>/dev/null || true
  wait "$PG_PID" 2>/dev/null || true
}

attempt=0
until psql_admin -d postgres -c 'SELECT 1' >/dev/null 2>&1; do
  attempt=$((attempt + 1))
  if [ "$attempt" -gt 60 ]; then
    echo "[db] pgrust در ۶۰ ثانیه آماده نشد." >&2
    stop_database
    exit 1
  fi
  sleep 1
done

if [ -z "$(psql_admin -d postgres -c "SELECT 1 FROM pg_database WHERE datname = '$PGDATABASE'")" ]; then
  echo "[db] ساخت دیتابیس $PGDATABASE"
  psql_admin -d postgres -c "CREATE DATABASE \"$PGDATABASE\"" >/dev/null
fi

# Encode the password before it goes into a URL.
url_password=$(printf '%s' "$CAFEFLOW_DB_PASSWORD" | sed -e 's|%|%25|g' -e 's|/|%2F|g' -e 's|:|%3A|g' \
  -e 's|@|%40|g' -e 's|#|%23|g' -e 's|?|%3F|g' -e 's|&|%26|g' -e 's|+|%2B|g' -e 's| |%20|g')
export DATABASE_URL="postgresql://$PGUSER:$url_password@127.0.0.1:$PGPORT/$PGDATABASE"

# `docker exec cafeflow db backup` starts a second process that does not
# inherit this shell, so the URL is kept next to the app. dotenvy reads /app/.env
# (the working directory) and never overrides an explicit environment value.
printf 'DATABASE_URL=%s\n' "$DATABASE_URL" > /app/.env
chmod 600 /app/.env

if [ "${CAFEFLOW_AUTO_SETUP:-1}" = "1" ] && [ "${1:-serve}" = "serve" ]; then
  cafeflow db setup || echo "[db] هشدار: آماده‌سازی خودکار پایگاه داده کامل نشد." >&2
fi

cafeflow "$@" &
APP_PID=$!

shutdown() {
  kill -TERM "$APP_PID" 2>/dev/null || true
  wait "$APP_PID" 2>/dev/null || true
  stop_database
  exit 0
}
trap shutdown INT TERM

status=0
wait "$APP_PID" || status=$?
stop_database
exit "$status"
