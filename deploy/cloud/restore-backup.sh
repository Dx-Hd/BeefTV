#!/usr/bin/env bash
set -euo pipefail

# BeefTV 全量备份恢复脚本（默认要求目标数据目录不存在或为空）
# 用法：restore-backup.sh [--force] <backup-archive.tar.gz|.tar.gz.enc> <target-data-dir>

FORCE=false
if [[ "${1:-}" == "--force" ]]; then
    FORCE=true
    shift
fi

if [[ $# -ne 2 ]]; then
    echo "Usage: $0 [--force] <backup-archive.tar.gz|.tar.gz.enc> <target-empty-data-dir>" >&2
    exit 2
fi

ARCHIVE="$1"
TARGET_DIR="$2"
PASSPHRASE="${CANVAS_BACKUP_PASSPHRASE:-}"
PASSPHRASE_FILE="${CANVAS_BACKUP_PASSPHRASE_FILE:-}"

if [[ ! -f "${ARCHIVE}" ]]; then
    echo "Backup archive not found: ${ARCHIVE}" >&2
    exit 1
fi

if [[ -e "${TARGET_DIR}" ]]; then
    if [[ ! -d "${TARGET_DIR}" ]]; then
        echo "Target exists and is not a directory: ${TARGET_DIR}" >&2
        exit 1
    fi
    if [[ "${FORCE}" != "true" ]] && [[ -n "$(ls -A "${TARGET_DIR}")" ]]; then
        echo "Target directory is not empty (pass an empty directory or --force): ${TARGET_DIR}" >&2
        exit 1
    fi
fi

find_python() {
    if command -v python3 >/dev/null 2>&1; then
        command -v python3
        return 0
    fi
    if command -v python >/dev/null 2>&1; then
        command -v python
        return 0
    fi
    return 1
}

to_host_path() {
    local target="$1"
    if command -v cygpath >/dev/null 2>&1; then
        cygpath -w "${target}"
    else
        printf '%s' "${target}"
    fi
}

TAR_BIN="$(command -v tar)"
if [[ -x /usr/bin/tar ]]; then
    TAR_BIN="/usr/bin/tar"
fi

check_sqlite_integrity() {
    local db_path="$1"
    local result=""
    if command -v sqlite3 >/dev/null 2>&1; then
        result="$(sqlite3 "${db_path}" "PRAGMA integrity_check;" | tr -d '\r\n')"
    else
        local py
        py="$(find_python)" || {
            echo "Neither sqlite3 CLI nor python sqlite3 module found for integrity check" >&2
            exit 1
        }
        result="$("${py}" -c '
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as conn:
    rows = conn.execute("PRAGMA integrity_check;").fetchall()
print(",".join(r[0] for r in rows))
' "$(to_host_path "${db_path}")" | tr -d '\r\n')"
    fi
    if [[ "${result}" != "ok" ]]; then
        echo "SQLite integrity_check failed for ${db_path}: ${result}" >&2
        exit 1
    fi
}

if [[ -f "${ARCHIVE}.sha256" ]]; then
    (
        cd "$(dirname "${ARCHIVE}")"
        sha256sum -c "$(basename "${ARCHIVE}").sha256"
    )
fi

umask 077
STAGE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/beeftv-restore-XXXXXX")"
cleanup() {
    rm -rf "${STAGE_DIR}"
}
trap cleanup EXIT

TAR_INPUT="${ARCHIVE}"
if [[ "${ARCHIVE}" == *.enc ]]; then
    TAR_INPUT="${STAGE_DIR}/backup.tar.gz"
    if [[ -n "${PASSPHRASE_FILE}" ]]; then
        [[ -f "${PASSPHRASE_FILE}" ]] || { echo "Passphrase file not found: ${PASSPHRASE_FILE}" >&2; exit 1; }
        openssl enc -d -aes-256-cbc -pbkdf2 -iter 200000 -in "${ARCHIVE}" -out "${TAR_INPUT}" -pass "file:${PASSPHRASE_FILE}"
    elif [[ -n "${PASSPHRASE}" ]]; then
        CANVAS_BACKUP_SECRET="${PASSPHRASE}" openssl enc -d -aes-256-cbc -pbkdf2 -iter 200000 -in "${ARCHIVE}" -out "${TAR_INPUT}" -pass env:CANVAS_BACKUP_SECRET
    else
        echo "Encrypted backup requires CANVAS_BACKUP_PASSPHRASE or CANVAS_BACKUP_PASSPHRASE_FILE" >&2
        exit 1
    fi
fi

"${TAR_BIN}" -xzf "${TAR_INPUT}" -C "${STAGE_DIR}"
if [[ ! -d "${STAGE_DIR}/data" || ! -f "${STAGE_DIR}/SHA256SUMS" ]]; then
    echo "Invalid backup structure: missing data/ or SHA256SUMS" >&2
    exit 1
fi

(
    cd "${STAGE_DIR}"
    sha256sum -c SHA256SUMS
)

mkdir -p "${TARGET_DIR}"
cp -Rp "${STAGE_DIR}/data/." "${TARGET_DIR}/"

while IFS= read -r -d '' key_file; do
    chmod 600 "${key_file}"
done < <(find "${TARGET_DIR}" -type f -name ".settings-key" -print0)

while IFS= read -r -d '' market_file; do
    chmod 600 "${market_file}"
done < <(find "${TARGET_DIR}" -type f -path "*/skill-market/*" -print0)

# 插件和素材可以包含任意命名的文件。只检查备份契约定义的工作区主库。
if [[ ! -f "${TARGET_DIR}/open_ai_canvas.db" ]]; then
    echo "No main open_ai_canvas.db found after restore" >&2
    exit 1
fi
check_sqlite_integrity "${TARGET_DIR}/open_ai_canvas.db"
DB_COUNT=1
if [[ -d "${TARGET_DIR}/personal-workspaces" ]]; then
    while IFS= read -r -d '' db_file; do
        check_sqlite_integrity "${db_file}"
        DB_COUNT=$((DB_COUNT + 1))
    done < <(find "${TARGET_DIR}/personal-workspaces" -mindepth 2 -maxdepth 2 -type f -name "open_ai_canvas.db" -print0 | LC_ALL=C sort -z)
fi

echo "Restore verified cleanly: databases=${DB_COUNT}, target=${TARGET_DIR}"
