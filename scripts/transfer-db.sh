#!/usr/bin/env bash
# Copy the local budget database into a cloud Postgres, then prove the copy.
#
#   TARGET_DATABASE_URL='postgres://user:pass@host:5432/budget?sslmode=require' \
#     ./scripts/transfer-db.sh            # copy + verify
#   ... ./scripts/transfer-db.sh --check  # preflight + counts only, writes nothing
#
# Fetching the URL from Key Vault keeps it out of your shell history:
#   TARGET_DATABASE_URL="$(az keyvault secret show --vault-name <vault> \
#     --name database-url-direct --query value -o tsv)" ./scripts/transfer-db.sh
#
# Use a DIRECT (unpooled) URL: a restore relies on session settings that a
# transaction-mode pooler such as Neon's does not keep between statements.
#
# What it does, in order (any failure stops it; nothing partial is left behind):
#   1. Preflight: Docker is up, the source container answers, the target answers
#      over TLS, the target's Postgres major version is >= the source's.
#   2. Refuses to run while anything else is connected to the source database
#      (stop the local app first: two writers would make the copy stale).
#   3. Refuses to write into a target that already has tables (use a fresh,
#      empty database; this script never deletes cloud data).
#   4. Dumps the source with its own pg_dump (custom format, no owners or
#      grants), into a private temp dir that is deleted on exit. Login
#      sessions are left behind (their table comes over empty): local sign-ins
#      must never be valid in the cloud.
#   5. Restores in ONE transaction (`--single-transaction --exit-on-error`):
#      either everything lands or nothing does.
#   6. Verifies: exact row count of every table, the newest applied migration,
#      and the sum of all transaction amounts, source vs target. Exits non-zero
#      on any difference.
#
# The target URL is never printed and never put on a command line: it reaches
# the client container as an environment variable only.
#
# After a successful copy, the cloud database is the only one to write to. Do
# not run the local app against budget_prod again (see docs/DEPLOYMENT.md).
set -euo pipefail

SOURCE_CONTAINER="${SOURCE_CONTAINER:-budget-prod-db}"
SOURCE_DB="${SOURCE_DB:-budget_prod}"
SOURCE_USER="${SOURCE_USER:-budget}"
# libpq client used to reach the target; any recent major can connect to any
# server version. The restore itself uses the target's own major version.
PROBE_IMAGE="${PROBE_IMAGE:-postgres:17-alpine}"

CHECK_ONLY=0
if [[ "${1:-}" == "--check" ]]; then
  CHECK_ONLY=1
elif [[ $# -gt 0 ]]; then
  echo "usage: TARGET_DATABASE_URL=... $0 [--check]" >&2
  exit 2
fi

die() { echo "ERROR: $*" >&2; exit 1; }
step() { echo "==> $*"; }

[[ -n "${TARGET_DATABASE_URL:-}" ]] || die "set TARGET_DATABASE_URL (it is never printed)"
case "${TARGET_DATABASE_URL}" in
  *sslmode=require*|*sslmode=verify-full*|*sslmode=verify-ca*) ;;
  *) die "the target URL must use TLS: add ?sslmode=require (cloud Postgres over the internet)" ;;
esac
export TARGET_DATABASE_URL

# Run psql inside the source container.
src_psql() {
  docker exec -i "${SOURCE_CONTAINER}" psql -X -q -v ON_ERROR_STOP=1 -At \
    -U "${SOURCE_USER}" -d "${SOURCE_DB}" "$@"
}

# Run a command in a throwaway Postgres client container that sees the target
# URL as $TARGET_DATABASE_URL (passed by name, so not on any command line).
target_client() {
  local image="$1"
  shift
  docker run --rm -i -e TARGET_DATABASE_URL "${image}" sh -c "$@"
}

tgt_psql() {
  local sql="$1"
  printf '%s\n' "${sql}" | target_client "${PROBE_IMAGE}" \
    'psql -X -q -v ON_ERROR_STOP=1 -At "$TARGET_DATABASE_URL"'
}

# One query that counts every table in public, sorted, as "table|rows".
COUNT_SQL_BUILDER="SELECT 'SELECT * FROM (' || string_agg(format('SELECT %L AS t, count(*) AS n FROM public.%I', tablename, tablename), ' UNION ALL ') || ') c ORDER BY t;' FROM pg_tables WHERE schemaname = 'public';"
FACTS_SQL="SELECT 'migration|' || coalesce((SELECT max(version) FROM public.seaql_migrations), 'none'); SELECT 'transactions_sum|' || coalesce((SELECT sum(amount)::text FROM public.transactions), '0');"

step "[1/6] Preflight"
docker info >/dev/null 2>&1 || die "Docker is not running (the source database lives in the ${SOURCE_CONTAINER} container)"
src_major="$(src_psql -c 'SHOW server_version_num' | cut -c1-2)" \
  || die "cannot reach database ${SOURCE_DB} in container ${SOURCE_CONTAINER}"
tgt_major="$(tgt_psql 'SHOW server_version_num' | cut -c1-2)" \
  || die "cannot reach the target database (check the URL, firewall rules and TLS)"
echo "    source Postgres ${src_major}, target Postgres ${tgt_major}"
(( tgt_major >= src_major )) \
  || die "the target (Postgres ${tgt_major}) is older than the source (${src_major}); a dump cannot be restored into an older major version"
RESTORE_IMAGE="postgres:${tgt_major}-alpine"

step "[2/6] No other connections to the source"
others="$(src_psql -c "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()")"
if [[ "${others}" != "0" ]]; then
  die "${others} other connection(s) to ${SOURCE_DB}: stop the local app (and anything else using the database), then rerun"
fi

step "[3/6] Target is empty"
tgt_tables="$(tgt_psql "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'")"
src_tables="$(src_psql -c "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'")"
echo "    source has ${src_tables} tables; target has ${tgt_tables}"
if [[ "${CHECK_ONLY}" == "1" ]]; then
  [[ "${tgt_tables}" == "0" ]] && echo "    target is empty: ready to copy" \
    || echo "    target is NOT empty: the copy would be refused"
  step "Check only: nothing written"
  exit 0
fi
[[ "${tgt_tables}" == "0" ]] \
  || die "the target already has ${tgt_tables} tables; restore only into a fresh, empty database (this script never deletes cloud data)"

WORK="$(mktemp -d)"
chmod 700 "${WORK}"
trap 'rm -rf "${WORK}"' EXIT
DUMP="${WORK}/budget.dump"

step "[4/6] Dump (source pg_dump, custom format, no owners or grants)"
docker exec "${SOURCE_CONTAINER}" pg_dump -U "${SOURCE_USER}" -d "${SOURCE_DB}" \
  --format=custom --no-owner --no-acl \
  --exclude-table-data='tower_sessions.*' > "${DUMP}"
echo "    $(du -h "${DUMP}" | cut -f1) dumped"

step "[5/6] Restore in one transaction (${RESTORE_IMAGE})"
target_client "${RESTORE_IMAGE}" \
  'pg_restore --no-owner --no-privileges --single-transaction --exit-on-error -d "$TARGET_DATABASE_URL"' \
  < "${DUMP}"

step "[6/6] Verify row counts, migration and money"
count_sql="$(src_psql -c "${COUNT_SQL_BUILDER}")"
# psql -At prints "table|rows" on both sides.
src_report="$( { src_psql -c "${count_sql}"; src_psql -c "${FACTS_SQL}"; } )"
tgt_report="$( { tgt_psql "${count_sql}"; tgt_psql "${FACTS_SQL}"; } )" \
  || die "could not read the target back for verification"
if [[ "${src_report}" == "${tgt_report}" ]]; then
  echo "${src_report}" | sed 's/^/    match  /'
  step "Done: the target is an exact copy (${src_tables} tables)."
else
  echo "    source vs target differ:" >&2
  diff <(echo "${src_report}") <(echo "${tgt_report}") >&2 || true
  die "verification failed; the target holds the restore but does not match the source"
fi
