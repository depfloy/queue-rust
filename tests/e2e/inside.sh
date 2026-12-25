#!/usr/bin/env bash
# Runs inside the E2E runner container (started by run.sh). Do not run on the host.
#
# 1. Scaffolds a Laravel Rust app from the official skeleton (github.com/laravel/rust, pinned SHA),
#    which is what `laravel new --rust` downloads.
# 2. Applies the documented customer steps: SQLite instead of PostgreSQL (docs/installation.md),
#    `cargo add --path` for this crate (docs/packages.md) and the one registration line.
# 3. Runs every check listed in tests/e2e/FAILURE-MODES.md against SQLite (database driver) and
#    the Redis container, with the app's real `queue:work`.
set -uo pipefail

SRC=/src/depfloy-queue-rust
TOOLS="$SRC/tests/e2e/tools"
CHECK="python3 $TOOLS/check.py"
SKELETON_SHA=512cd521b257ad16b81d60acba84300e070cf78d
APP=/work/app
BIN=/target/debug/laravel-rust-skeleton
T=/tmp/dq
mkdir -p "$T" /work
: "${RESULT_LOG:=/results/local.log}"
PASSES=0
FAILS=0

log() { printf '%s\n' "$*" | tee -a "$RESULT_LOG"; }
pass() { log "PASS $1 $2"; PASSES=$((PASSES + 1)); }
fail() { log "FAIL $1 $2"; FAILS=$((FAILS + 1)); }
expect() { # expect ID DESC <test command...>
  local id="$1" desc="$2"; shift 2
  if "$@"; then pass "$id" "$desc"; else fail "$id" "$desc"; fi
}
check() { # check <check.py sub-command and args>
  local out rc
  out="$($CHECK "$@" 2>&1)"; rc=$?
  log "$out"
  if [[ $rc -eq 0 ]]; then PASSES=$((PASSES + 1)); else FAILS=$((FAILS + 1)); fi
}
lines() { if [[ -f "$1" ]]; then grep -c . "$1"; else echo 0; fi; }
no_text() { ! grep -qiE "$1" "${@:2}" 2>/dev/null; }
finish() {
  log ""
  log "RESULT: $PASSES passed, $FAILS failed"
  if [[ $FAILS -gt 0 || $PASSES -eq 0 ]]; then exit 1; fi
  exit 0
}
abort() { fail "$1" "$2"; finish; }

log "== depfloy-queue Rust E2E, $(date -u +%FT%TZ)"
log "toolchain: $(rustc --version), $(cargo --version)"

# ---------------------------------------------------------------------------------------------
# Scaffold
# ---------------------------------------------------------------------------------------------
rm -rf "$APP"
git init -q "$APP" && cd "$APP" || abort F0 "create app dir"
git remote add origin https://github.com/laravel/rust.git
git fetch -q --depth 1 origin "$SKELETON_SHA" && git checkout -q FETCH_HEAD || abort F0 "fetch skeleton $SKELETON_SHA"
log "skeleton: github.com/laravel/rust@$SKELETON_SHA"

# SQLite per docs/installation.md, the other two for the failed jobs checks; `sqs` dropped because no check uses it (saves compile time).
sed -i 's/features = \["database-postgres", "redis", "sqs"\]/features = ["database-sqlite", "database-postgres", "database-mysql", "redis"]/' Cargo.toml
grep -q '"database-sqlite", "database-postgres"' Cargo.toml || abort F0 "switch skeleton to database-sqlite"

# Install the crate the documented way, then the one registration line in src/app.rs.
cargo add -q --path "$SRC" >/dev/null 2>&1 || abort F1 "cargo add --path depfloy-queue"
if [[ "${E2E_CONTROL:-0}" == 1 ]]; then
  log "CONTROL RUN: provider NOT registered; the S and W checks below must fail"
else
python3 - <<'PY' || abort F2 "insert provider registration"
import re
path = "src/app.rs"
source = open(path).read()
needle = "    Application::configure()\n"
assert needle in source, "Application::configure() not found"
source = source.replace(needle, needle + "        .with_providers(|providers| {\n"
                        "            providers.add(depfloy_queue::DepfloyQueueServiceProvider);\n"
                        "            providers.add(crate::e2e::E2eProvider); // test only\n"
                        "        })\n", 1)
open(path, "w").write(source)
PY
fi
# E2E-only jobs and dispatch command (not something a customer adds).
cp "$SRC/tests/e2e/fixture/e2e.rs" src/e2e.rs && printf 'pub mod e2e;\n' >> src/lib.rs
log "customer-visible changes to the skeleton:"
git diff -- Cargo.toml src/app.rs | sed 's/^/    /' | tee -a "$RESULT_LOG" >/dev/null

# The crate alone, with only its declared features (inside the app, Cargo unifies features).
# laravel-rust 0.2.0 compiles its `database` feature only together with a driver, so one is named.
rm -rf /work/crate && cp -r "$SRC" /work/crate && rm -rf /work/crate/target /work/crate/Cargo.lock
if (cd /work/crate && cargo check --quiet --features laravel-rust/database-sqlite 2>"$T/crate-check.err"); then
  pass F1 "crate compiles on its own (with one database driver)"
  expect F1 "crate compiles without warnings" test ! -s "$T/crate-check.err"
else
  fail F1 "crate compiles on its own (with one database driver)"
fi
if (cd /work/crate && cargo check --quiet --no-default-features 2>"$T/crate-check-nodb.err") && [[ ! -s "$T/crate-check-nodb.err" ]]; then
  pass F1 "crate compiles without the database feature, no warnings"
else
  fail F1 "crate compiles without the database feature, no warnings"
fi
cat "$T/crate-check-nodb.err" >> "$T/crate-check.err"
sed 's/^/    /' "$T/crate-check.err" | tee -a "$RESULT_LOG" >/dev/null
log "building (cold build takes a few minutes; cached in volumes afterwards)"
BUILD_START=$(date +%s)
if ! cargo build 2>"$T/build.err"; then
  tail -60 "$T/build.err" | sed 's/^/    /' | tee -a "$RESULT_LOG"
  abort F1 "app with depfloy-queue compiles"
fi
pass F1 "app with depfloy-queue compiles ($(( $(date +%s) - BUILD_START )) s)"
LARAVEL_VERSION=$(awk '/^name = "laravel-rust"$/{getline; print $3}' Cargo.lock | tr -d '"')
log "resolved laravel-rust: $LARAVEL_VERSION"

# ---------------------------------------------------------------------------------------------
# App environment
# ---------------------------------------------------------------------------------------------
"$BIN" key:generate </dev/null >"$T/key.out" 2>&1 || abort F4 "key:generate"
set_env() { # set_env KEY VALUE (in .env)
  sed -i "/^$1=/d" .env
  printf '%s=%s\n' "$1" "$2" >> .env
}
unset_env() { sed -i "/^$1=/d" .env; }
set_env DB_CONNECTION sqlite
set_env DATABASE_URL 'sqlite://storage/app/database.sqlite?mode=rwc'
set_env REDIS_URL redis://redis:6379
set_env QUEUE_CONNECTION database
mkdir -p storage/app
unset DEPFLOY_QUEUE_SOCKET DEPFLOY_QUEUE_WATCH

if "$BIN" migrate </dev/null >"$T/migrate.out" 2>&1; then pass F4 "migrate runs with the provider registered"
else sed 's/^/    /' "$T/migrate.out" | tee -a "$RESULT_LOG"; abort F4 "migrate runs with the provider registered"; fi

for _ in $(seq 1 30); do
  python3 -c 'import socket; socket.create_connection(("redis", 6379), 1)' 2>/dev/null && break
  sleep 1
done

dispatch() { "$BIN" e2e:dispatch "$@" </dev/null >>"$T/dispatch.out" 2>&1 || fail D0 "e2e:dispatch $*"; }
stats() { # stats NAME args... -> $T/NAME.out, $T/NAME.err, returns exit code
  local name="$1"; shift
  timeout 30 "$BIN" depfloy:queue-stats "$@" </dev/null >"$T/$name.out" 2>"$T/$name.err"
}
age_max() { echo $(( ($(date +%s) - $1 + 2) * 1000 )); }

# shellcheck source=failed-jobs.sh
. "$SRC/tests/e2e/failed-jobs.sh"
[[ "${ONLY:-}" == failed ]] && finish

# ---------------------------------------------------------------------------------------------
# Snapshot command (§1)
# ---------------------------------------------------------------------------------------------
stats s1 --once; rc=$?
expect S1 "--once exits 0 (got $rc)" test "$rc" -eq 0
expect S1 "--once prints exactly one stdout line" test "$(lines "$T/s1.out")" -eq 1
check schema S1 "$T/s1.out" snapshot
check rows S1 "$T/s1.out" '[{"connection":"database","queue":"default","driver":"database","supported":true,"pending":0,"delayed":0,"reserved":0,"age_null":true}]'

T0=$(date +%s)
dispatch succeeds --count 5 --connection database --queue default
dispatch succeeds --count 3 --connection database --queue default --delay 3600
sleep 3
stats s2 --once
check rows S2 "$T/s2.out" "[{\"connection\":\"database\",\"queue\":\"default\",\"supported\":true,\"pending\":5,\"delayed\":3,\"reserved\":0,\"age_min\":2000,\"age_max\":$(age_max "$T0")}]"
check schema S2 "$T/s2.out" snapshot

T1=$(date +%s)
dispatch succeeds --count 4 --connection redis --queue emails
dispatch succeeds --count 2 --connection redis --queue emails --delay 3600
sleep 3
set_env DEPFLOY_QUEUE_WATCH redis:emails
stats s3 --once
unset_env DEPFLOY_QUEUE_WATCH
check schema S3 "$T/s3.out" snapshot
check rows S3 "$T/s3.out" "[{\"connection\":\"database\",\"queue\":\"default\",\"pending\":5,\"delayed\":3,\"reserved\":0,\"supported\":true},{\"connection\":\"redis\",\"queue\":\"emails\",\"driver\":\"redis\",\"supported\":true,\"pending\":4,\"delayed\":2,\"reserved\":0,\"age_min\":2000,\"age_max\":$(age_max "$T1")}]"
log "    S3 line: $(cat "$T/s3.out")"

stats s4 --once --queues=database:empty
check rows S4 "$T/s4.out" '[{"connection":"database","queue":"default","pending":5,"supported":true},{"connection":"database","queue":"empty","supported":true,"pending":0,"delayed":0,"reserved":0,"age_null":true}]'
check schema S4 "$T/s4.out" snapshot

stats s5 --once '--queues= emails, redis:emails ,database:default,redis:emails'
check rows S5 "$T/s5.out" '[{"connection":"database","queue":"default","pending":5,"supported":true},{"connection":"database","queue":"emails","pending":0,"supported":true},{"connection":"redis","queue":"emails","pending":4,"delayed":2,"supported":true}]'
check schema S5 "$T/s5.out" snapshot

S6_START=$(date +%s)
REDIS_URL=redis://10.255.255.1:6379 stats s6 --once --queues=nope:default,sync:default,redis:default; rc=$?
S6_SECS=$(( $(date +%s) - S6_START ))
expect S6 "unreachable/undefined/sync queues: exit 0 (got $rc)" test "$rc" -eq 0
expect S6 "finishes within 20 s with a dead Redis (took ${S6_SECS}s)" test "$S6_SECS" -le 20
check schema S6 "$T/s6.out" snapshot
check rows S6 "$T/s6.out" '[{"connection":"database","queue":"default","supported":true,"pending":5},{"connection":"nope","queue":"default","supported":false},{"connection":"sync","queue":"default","supported":false},{"connection":"redis","queue":"default","supported":false,"reason_excludes":["redis://","10.255.255.1"]}]'
log "    S6 line: $(cat "$T/s6.out")"

# Driver error branch: Redis host resolves but the port is closed (fails fast, no timeout).
REDIS_URL=redis://redis:6390 stats s6b --once --queues=redis:default; rc=$?
expect S6 "closed Redis port: exit 0 (got $rc)" test "$rc" -eq 0
check schema S6 "$T/s6b.out" snapshot
check rows S6 "$T/s6b.out" '[{"connection":"database","queue":"default","supported":true,"pending":5},{"connection":"redis","queue":"default","supported":false,"reason_excludes":["redis://","6390"]}]'
expect S6 "closed Redis port: reason is the fixed category 'driver error'" grep -q '"reason":"driver error"' "$T/s6b.out"
expect S6 "closed Redis port: the driver error goes to stderr" grep -q 'depfloy:queue-stats: redis:default' "$T/s6b.err"

interval_check() { # interval_check ID SIGNAL
  local id="$1" sig="$2" pid rc waited=0
  "$BIN" depfloy:queue-stats --interval=1 </dev/null >"$T/$id.out" 2>"$T/$id.err" &
  pid=$!
  sleep 3.5
  kill "-$sig" "$pid"
  while kill -0 "$pid" 2>/dev/null && [[ $waited -lt 50 ]]; do sleep 0.1; waited=$((waited + 1)); done
  if kill -0 "$pid" 2>/dev/null; then kill -KILL "$pid"; fi
  wait "$pid"; rc=$?
  expect "$id" "--interval=1 exits 0 within 5 s of SIG$sig (got $rc after $((waited / 10)).$((waited % 10)) s)" test "$rc" -eq 0
  expect "$id" "--interval=1 printed 2..6 lines in 3.5 s (got $(lines "$T/$id.out"))" \
    bash -c "n=\$(grep -c . '$T/$id.out'); [[ \$n -ge 2 && \$n -le 6 ]]"
  check schema "$id" "$T/$id.out" snapshot
}
interval_check S7 TERM
interval_check S8 INT

timeout 15 bash -c "'$BIN' depfloy:queue-stats --interval=1 </dev/null 2>'$T/s9.err' | head -n 1 >'$T/s9.out'"; rc=$?
expect S9 "--interval exits once its reader closes stdout (pipeline rc $rc, 124 = hung)" test "$rc" -ne 124
expect S9 "no panic when stdout is closed" no_text 'panicked' "$T/s9.err"
check schema S9 "$T/s9.out" snapshot

for f in s1 s2 s3 s4 s5 s6 s6b S7 S8; do
  expect S-l "$f: stderr has no panic" no_text 'panicked' "$T/$f.err"
done

# ---------------------------------------------------------------------------------------------
# Job datagrams (§2)
# ---------------------------------------------------------------------------------------------
SINK_PID=
start_sink() { # start_sink PATH OUT [MODE]
  rm -f "$2" "$2.ready"
  python3 "$TOOLS/sink.py" "$@" &
  SINK_PID=$!
  for _ in $(seq 1 50); do [[ -f "$2.ready" ]] && return 0; sleep 0.1; done
  fail H0 "sink $1 did not start"
}
stop_sink() { kill -TERM "$SINK_PID" 2>/dev/null; wait "$SINK_PID" 2>/dev/null; }

WORKER_PID=
start_worker() { # start_worker NAME CONNECTION QUEUE [env assignments...]
  local name="$1" connection="$2" queue="$3"; shift 3
  env "$@" "$BIN" queue:work "$connection" --queue "$queue" --sleep 1 </dev/null \
    >"$T/$name.wout" 2>"$T/$name.werr" &
  WORKER_PID=$!
}
wait_lines() { # wait_lines FILE COUNT SECONDS
  local waited=0
  while [[ $(lines "$1") -lt $2 && $waited -lt $(( $3 * 10 )) ]]; do sleep 0.1; waited=$((waited + 1)); done
}
stop_worker() { # stop_worker -> WORKER_RC
  kill -TERM "$WORKER_PID" 2>/dev/null
  local waited=0
  while kill -0 "$WORKER_PID" 2>/dev/null && [[ $waited -lt 150 ]]; do sleep 0.1; waited=$((waited + 1)); done
  kill -KILL "$WORKER_PID" 2>/dev/null
  wait "$WORKER_PID"; WORKER_RC=$?
}
worker_clean() { # worker_clean ID NAME
  expect "$1" "worker exits 0 (got $WORKER_RC)" test "$WORKER_RC" -eq 0
  expect "$1" "worker output has no panic" no_text 'panicked' "$T/$2.wout" "$T/$2.werr"
}

# W1-W3: every outcome on the database driver, receiver reading.
dispatch succeeds --count 2 --connection database --queue w1
dispatch flaky --connection database --queue w1
dispatch fails --connection database --queue w1
dispatch releases --connection database --queue w1
dispatch deletes --connection database --queue w1
dispatch long --connection database --queue w1
start_sink "$T/w1.sock" "$T/w1.dgrams"
start_worker w1 database w1 "DEPFLOY_QUEUE_SOCKET=$T/w1.sock" "E2E_RAN_LOG=$T/w1.ran"
W1_PID=$WORKER_PID
wait_lines "$T/w1.dgrams" 10 90
sleep 2 # catch extra datagrams
stop_worker; stop_sink
worker_clean W1 w1
check schema W1 "$T/w1.dgrams" job
check jobs W1 "$T/w1.dgrams" '[
  {"job":"E2eSucceeds","outcome":"succeeded","attempt":1,"count":2},
  {"job":"E2eFlaky","outcome":"released","attempt":1},
  {"job":"E2eFlaky","outcome":"succeeded","attempt":2},
  {"job":"E2eAlwaysFails","outcome":"released","attempt":1},
  {"job":"E2eAlwaysFails","outcome":"failed","attempt":2,"exception":"E2eBoom"},
  {"job":"E2eReleases","outcome":"released","attempt":1},
  {"job":"E2eReleases","outcome":"succeeded","attempt":2},
  {"job":"E2eDeletes","outcome":"discarded","attempt":1},
  {"job":"LONG","outcome":"succeeded","attempt":1}
]' "$W1_PID" database w1
check hygiene W2 "$T/w1.dgrams"
log "    W1 datagrams as received:"; sed 's/^/      /' "$T/w1.dgrams" | tee -a "$RESULT_LOG" >/dev/null

# W4-W7: the socket is unusable; jobs must run anyway, without delay and without log noise.
no_socket_case() { # no_socket_case ID NAME QUEUE JOBS TIMEOUT [env...]
  local id="$1" name="$2" queue="$3" jobs="$4" limit="$5" started; shift 5
  rm -f "$T/$name.ran"
  dispatch succeeds --count "$jobs" --connection database --queue "$queue"
  started=$(date +%s)
  timeout "$limit" env "$@" "E2E_RAN_LOG=$T/$name.ran" "$BIN" queue:work database --queue "$queue" \
    --stop-when-empty </dev/null >"$T/$name.wout" 2>"$T/$name.werr"
  WORKER_RC=$?
  worker_clean "$id" "$name"
  expect "$id" "all $jobs jobs ran ($(lines "$T/$name.ran")) in $(( $(date +%s) - started )) s (limit ${limit}s)" \
    test "$(lines "$T/$name.ran")" -eq "$jobs"
  expect "$id" "worker output does not mention depfloy" no_text 'depfloy' "$T/$name.wout" "$T/$name.werr"
}
no_socket_case W4 w4 w4 3 60 -u DEPFLOY_QUEUE_SOCKET
no_socket_case W4 w4b w4b 3 60 DEPFLOY_QUEUE_SOCKET=
no_socket_case W5 w5 w5 3 60 "DEPFLOY_QUEUE_SOCKET=$T/missing.sock"
python3 "$TOOLS/sink.py" "$T/stale.sock" "$T/stale.out" --stale
expect W6 "stale socket file exists with nobody bound" test -S "$T/stale.sock"
no_socket_case W6 w6 w6 3 60 "DEPFLOY_QUEUE_SOCKET=$T/stale.sock"
printf 'not a socket\n' > "$T/regular.file"
no_socket_case W6 w6b w6b 3 60 "DEPFLOY_QUEUE_SOCKET=$T/regular.file"

start_sink "$T/full.sock" "$T/w7.dgrams" --no-read
no_socket_case W7 w7 w7 300 180 "DEPFLOY_QUEUE_SOCKET=$T/full.sock"
stop_sink
check count W7 "$T/w7.dgrams" 1 299
check schema W7 "$T/w7.dgrams" job
check hygiene W7 "$T/w7.dgrams"
log "    W7 receiver drained $(lines "$T/w7.dgrams") of 300 datagrams (rest dropped by the layer)"

# W8: Redis driver, socket path from the app's .env instead of the process environment.
set_env DEPFLOY_QUEUE_SOCKET "$T/w8.sock"
dispatch succeeds --count 2 --connection redis --queue w8
start_sink "$T/w8.sock" "$T/w8.dgrams"
start_worker w8 redis w8 "E2E_RAN_LOG=$T/w8.ran"
W8_PID=$WORKER_PID
wait_lines "$T/w8.dgrams" 2 60
sleep 1
stop_worker; stop_sink
unset_env DEPFLOY_QUEUE_SOCKET
worker_clean W8 w8
check schema W8 "$T/w8.dgrams" job
check hygiene W8 "$T/w8.dgrams"
check jobs W8 "$T/w8.dgrams" '[{"job":"E2eSucceeds","outcome":"succeeded","attempt":1,"count":2}]' "$W8_PID" redis w8

# W9: the receiver is replaced mid-run (manager restart): the layer must not cache a dead socket.
start_sink "$T/w9.sock" "$T/w9a.dgrams"
start_worker w9 redis w9 "DEPFLOY_QUEUE_SOCKET=$T/w9.sock" "E2E_RAN_LOG=$T/w9.ran"
W9_PID=$WORKER_PID
dispatch succeeds --count 2 --connection redis --queue w9
wait_lines "$T/w9a.dgrams" 2 60
stop_sink
start_sink "$T/w9.sock" "$T/w9b.dgrams"
dispatch succeeds --count 2 --connection redis --queue w9
wait_lines "$T/w9b.dgrams" 2 60
sleep 1
stop_worker; stop_sink
worker_clean W9 w9
check count W9 "$T/w9a.dgrams" 2 2
check count W9 "$T/w9b.dgrams" 2 2
check schema W9 "$T/w9a.dgrams" job
check schema W9 "$T/w9b.dgrams" job
check hygiene W9 "$T/w9a.dgrams"
check hygiene W9 "$T/w9b.dgrams"
check jobs W9 "$T/w9b.dgrams" '[{"job":"E2eSucceeds","outcome":"succeeded","attempt":1,"count":2}]' "$W9_PID" redis w9

finish
