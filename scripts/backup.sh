#!/usr/bin/env bash
# Automated Postgres backup for local-only budget-tracker.
# Point BACKUP_DIR in `.env` at your macOS Google Drive sync folder so every
# backup automatically syncs to your Google account. Keeps the latest 30 dumps.
# Compatible with macOS default Bash 3.2 (no mapfile).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

if [[ -f "${REPO_ROOT}/.env" ]]; then
  set -a
  # shellcheck disable=SC1091
  source "${REPO_ROOT}/.env"
  set +a
fi

: "${DATABASE_URL:?DATABASE_URL must be set (in .env or shell)}"
BACKUP_DIR="${BACKUP_DIR:-${REPO_ROOT}/backups}"
KEEP_COUNT="${BACKUP_KEEP_COUNT:-30}"

mkdir -p "${BACKUP_DIR}"
TIMESTAMP="$(date -u +%Y%m%dT%H%M%SZ)"
OUT_FILE="${BACKUP_DIR}/budget-tracker-${TIMESTAMP}.dump"

echo "==> Backing up Postgres to ${OUT_FILE}"
pg_dump --format=custom --no-owner --no-privileges --file="${OUT_FILE}" "${DATABASE_URL}"

# Prune older dumps beyond KEEP_COUNT (Bash 3.2 safe).
PRUNED=0
while IFS= read -r old_file; do
  [[ -n "${old_file}" ]] || continue
  rm -f "${old_file}"
  PRUNED=$((PRUNED + 1))
done < <(ls -1t "${BACKUP_DIR}"/budget-tracker-*.dump 2>/dev/null | tail -n +$((KEEP_COUNT + 1)))

if (( PRUNED > 0 )); then
  echo "==> Pruned ${PRUNED} old backup(s) (keeping latest ${KEEP_COUNT})"
fi

echo "==> Backup complete ($(du -h "${OUT_FILE}" | awk '{print $1}'))"
