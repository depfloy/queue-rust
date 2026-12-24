#!/usr/bin/env bash
# End-to-end test for depfloy-queue (Rust layer), entirely inside Docker.
#
#   tests/e2e/run.sh           run the E2E (exit 0 only when every check passes)
#   tests/e2e/run.sh --control negative control: same run without the provider line; must FAIL
#   ONLY=failed tests/e2e/run.sh   only the build and the depfloy:queue-failed checks
#   CONTAINER_PREFIX=name          name prefix instead of dq-rust-e2e
#   tests/e2e/run.sh --purge   remove the cache volumes and the runner image this script creates
#
#   DATABASES="postgres mysql"     databases for the failed jobs checks besides SQLite (empty skips)
#
# Creates, per run: a network and Redis, PostgreSQL and MySQL containers named dq-rust-e2e-*-<run
# id>, removed on exit.
# Kept between runs (so a rerun compiles in seconds, not minutes): image depfloy-queue-rust-e2e,
# volumes depfloy-queue-rust-cargo (CARGO_HOME + cargo build-dir) and depfloy-queue-rust-target.
# Result log: tests/e2e/results/<UTC timestamp>.log
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CRATE="$(cd "$HERE/../.." && pwd)"
IMAGE=depfloy-queue-rust-e2e:1.99.1
VOL_CARGO=depfloy-queue-rust-cargo
VOL_TARGET=depfloy-queue-rust-target

if [[ "${1:-}" == "--purge" ]]; then
  docker volume rm -f "$VOL_CARGO" "$VOL_TARGET" >/dev/null || true
  docker image rm -f "$IMAGE" >/dev/null || true
  echo "removed $VOL_CARGO $VOL_TARGET $IMAGE"
  exit 0
fi

CONTROL=0
if [[ "${1:-}" == "--control" ]]; then CONTROL=1; fi
RUN_ID="$(date -u +%Y%m%dT%H%M%SZ)-$$"
[[ $CONTROL == 1 ]] && RUN_ID="$RUN_ID-control"
NET="${CONTAINER_PREFIX:-dq-rust-e2e}-net-$RUN_ID"
REDIS="${CONTAINER_PREFIX:-dq-rust-e2e}-redis-$RUN_ID"
POSTGRES="${CONTAINER_PREFIX:-dq-rust-e2e}-postgres-$RUN_ID"
MYSQL="${CONTAINER_PREFIX:-dq-rust-e2e}-mysql-$RUN_ID"
DATABASES="${DATABASES-postgres mysql}"
RUNNER="${CONTAINER_PREFIX:-dq-rust-e2e}-runner-$RUN_ID"
mkdir -p "$HERE/results"
LOG="$HERE/results/$RUN_ID.log"

cleanup() {
  docker rm -f -v "$RUNNER" "$REDIS" "$POSTGRES" "$MYSQL" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
}
trap cleanup EXIT INT TERM

docker build -q -t "$IMAGE" "$HERE" >/dev/null
docker volume create "$VOL_CARGO" >/dev/null
docker volume create "$VOL_TARGET" >/dev/null
docker network create "$NET" >/dev/null
docker run -d --name "$REDIS" --network "$NET" --network-alias redis redis:7-alpine >/dev/null
for engine in $DATABASES; do
  case "$engine" in
    postgres) docker run -d --name "$POSTGRES" --network "$NET" --network-alias postgres \
      -e POSTGRES_PASSWORD=e2e -e POSTGRES_DB=e2e postgres:16 >/dev/null ;;
    mysql) docker run -d --name "$MYSQL" --network "$NET" --network-alias mysql \
      -e MYSQL_ROOT_PASSWORD=e2e -e MYSQL_DATABASE=e2e mysql:8.4 >/dev/null ;;
  esac
done

set +e
docker run --name "$RUNNER" --network "$NET" \
  -v "$CRATE:/src/depfloy-queue-rust:ro" \
  -v "$HERE/results:/results" \
  -v "$VOL_CARGO:/cargo" \
  -v "$VOL_TARGET:/target" \
  -e CARGO_HOME=/cargo \
  -e CARGO_TARGET_DIR=/target \
  -e E2E_CONTROL="$CONTROL" \
  -e ONLY="${ONLY:-}" \
  -e DATABASES="$DATABASES" \
  -e RESULT_LOG="/results/$RUN_ID.log" \
  "$IMAGE" bash /src/depfloy-queue-rust/tests/e2e/inside.sh
STATUS=$?
set -e

echo
echo "result log: $LOG"
exit "$STATUS"
