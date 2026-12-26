#!/usr/bin/env bash
set -euo pipefail

# BeefTV 全量热备份脚本
# 覆盖：主 SQLite 库、所有个人工作区 SQLite 库、.settings-key、加密配置文件（local-model-config.json* /
# reference-storage.json / beeftv-connection.json / agent_config.json）、agent-clients/、
# skill-packages/、workspace-outputs/、pending-media/、plugin-packages/、plugins/、assistant-turns/、skill-market/ 与本地素材 resources/。

DATA_DIR="${CANVAS_BACKEND_DATA_DIR:-/opt/beeftv/data}"
BACKUP_DIR="${CANVAS_BACKUP_DIR:-/opt/beeftv/backups}"
RETENTION_DAYS="${CANVAS_BACKUP_RETENTION_DAYS:-14}"
INCLUDE_RESOURCES="${CANVAS_BACKUP_INCLUDE_RESOURCES:-true}"
PASSPHRASE="${CANVAS_BACKUP_PASSPHRASE:-}"
PASSPHRASE_FILE="${CANVAS_BACKUP_PASSPHRASE_FILE:-}"

DB_FILE="${DATA_DIR}/open_ai_canvas.db"
if [[ ! -f "${DB_FILE}" ]]; then
    echo "Database file not found: ${DB_FILE}" >&2
    exit 1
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

sqlite_hot_backup() {
    local src="$1"
    local dst="$2"
    mkdir -p "$(dirname "${dst}")"
    if command -v sqlite3 >/dev/null 2>&1; then
        sqlite3 "${src}" ".backup '${dst}'"
        return 0
    fi
    local py
    py="$(find_python)" || {
        echo "Neither sqlite3 CLI nor python sqlite3 module found for hot backup" >&2
        exit 1
    }
    local src_host dst_host
    src_host="$(to_host_path "${src}")"
    dst_host="$(to_host_path "${dst}")"
    "${py}" -c '
import sqlite3, sys
src_db, dst_db = sys.argv[1], sys.argv[2]
with sqlite3.connect(src_db, timeout=30.0) as src, sqlite3.connect(dst_db) as dst:
    src.backup(dst)
' "${src_host}" "${dst_host}"
}

copy_workspace_artifacts() {
    local src_dir="$1"
    local dst_dir="$2"
    mkdir -p "${dst_dir}"

    if [[ -f "${src_dir}/.settings-key" ]]; then
        cp -p "${src_dir}/.settings-key" "${dst_dir}/.settings-key"
        chmod 600 "${dst_dir}/.settings-key"
    fi

    shopt -s nullglob
    local file
    for file in "${src_dir}"/*.json "${src_dir}"/*.json.bak "${src_dir}"/*.json.enc "${src_dir}"/*.enc; do
        if [[ -f "${file}" ]]; then
            cp -p "${file}" "${dst_dir}/"
            chmod 600 "${dst_dir}/$(basename "${file}")" || true
        fi
    done
    shopt -u nullglob

    # Go 目录包可能没有原始归档，Rust 则同时保存原始包和可加载的目录。
    # 保留工作区内的常规文件，避免还原时把链接带到另一个工作区或主机。
    local plugin_dir="${src_dir}/plugins"
    if [[ -e "${plugin_dir}" || -L "${plugin_dir}" ]]; then
        if [[ ! -d "${plugin_dir}" || -L "${plugin_dir}" ]]; then
            echo "Expected a regular workspace plugin directory" >&2
            return 1
        fi
        cp -Rp "${plugin_dir}" "${dst_dir}/plugins"
        local unsafe
        unsafe="$(find "${dst_dir}/plugins" ! -type f ! -type d -print -quit)"
        if [[ -n "${unsafe}" ]]; then
            echo "Workspace plugins contain links or special files" >&2
            return 1
        fi
    fi

    local state_dir
    for state_dir in agent-clients skill-packages workspace-outputs pending-media plugin-packages assistant-turns; do
        if [[ -d "${src_dir}/${state_dir}" ]]; then
            cp -Rp "${src_dir}/${state_dir}" "${dst_dir}/${state_dir}"
        fi
    done

    if [[ -d "${src_dir}/skill-market" ]]; then
        cp -Rp "${src_dir}/skill-market" "${dst_dir}/skill-market"
        find "${dst_dir}/skill-market" -type f -exec chmod 600 {} + || true
    fi

    if [[ "${INCLUDE_RESOURCES}" != "false" && -d "${src_dir}/resources" ]]; then
        cp -Rp "${src_dir}/resources" "${dst_dir}/resources"
    fi
}

umask 077
mkdir -p "${BACKUP_DIR}"
STAGE_DIR="$(mktemp -d "${BACKUP_DIR}/.stage-XXXXXX")"
cleanup() {
    rm -rf "${STAGE_DIR}"
}
trap cleanup EXIT

STAGE_DATA="${STAGE_DIR}/data"
mkdir -p "${STAGE_DATA}"

sqlite_hot_backup "${DB_FILE}" "${STAGE_DATA}/open_ai_canvas.db"
copy_workspace_artifacts "${DATA_DIR}" "${STAGE_DATA}"

PERSONAL_COUNT=0
if [[ -d "${DATA_DIR}/personal-workspaces" ]]; then
    while IFS= read -r -d '' ws_dir; do
        ws_name="$(basename "${ws_dir}")"
        dst_ws="${STAGE_DATA}/personal-workspaces/${ws_name}"
        mkdir -p "${dst_ws}"
        if [[ -f "${ws_dir}/open_ai_canvas.db" ]]; then
            sqlite_hot_backup "${ws_dir}/open_ai_canvas.db" "${dst_ws}/open_ai_canvas.db"
            PERSONAL_COUNT=$((PERSONAL_COUNT + 1))
        fi
        copy_workspace_artifacts "${ws_dir}" "${dst_ws}"
    done < <(find "${DATA_DIR}/personal-workspaces" -mindepth 1 -maxdepth 1 -type d -print0 | LC_ALL=C sort -z)
fi

STAMP="$(date -u +%Y%m%d-%H%M%SZ)"
KEY_PRESENT=false
if [[ -f "${STAGE_DATA}/.settings-key" ]]; then
    KEY_PRESENT=true
fi
has_state_dir() {
    local name="$1"
    if [[ -d "${STAGE_DATA}/${name}" ]]; then
        return 0
    fi
    if [[ -d "${STAGE_DATA}/personal-workspaces" ]] && [[ -n "$(find "${STAGE_DATA}/personal-workspaces" -maxdepth 2 -type d -name "${name}")" ]]; then
        return 0
    fi
    return 1
}
SKILL_PACKAGES_PRESENT=false
if has_state_dir "skill-packages"; then SKILL_PACKAGES_PRESENT=true; fi
WORKSPACE_OUTPUTS_PRESENT=false
if has_state_dir "workspace-outputs"; then WORKSPACE_OUTPUTS_PRESENT=true; fi
PLUGIN_PACKAGES_PRESENT=false
if has_state_dir "plugin-packages"; then PLUGIN_PACKAGES_PRESENT=true; fi
PLUGINS_PRESENT=false
if has_state_dir "plugins"; then PLUGINS_PRESENT=true; fi

cat > "${STAGE_DIR}/manifest.json" <<EOF
{
  "formatVersion": 3,
  "createdAtUtc": "${STAMP}",
  "mainDatabase": "data/open_ai_canvas.db",
  "personalWorkspaceDbCount": ${PERSONAL_COUNT},
  "settingsKeyIncluded": ${KEY_PRESENT},
  "skillPackagesIncluded": ${SKILL_PACKAGES_PRESENT},
  "workspaceOutputsIncluded": ${WORKSPACE_OUTPUTS_PRESENT},
  "pluginPackagesIncluded": ${PLUGIN_PACKAGES_PRESENT},
  "pluginsIncluded": ${PLUGINS_PRESENT},
  "resourcesIncluded": $( [[ "${INCLUDE_RESOURCES}" != "false" ]] && echo "true" || echo "false" ),
  "notes": "Includes SQLite databases, encryption .settings-key files, encrypted provider/storage JSON configs, agent-clients, skill-packages, workspace-outputs, pending-media, plugin-packages, plugins, assistant-turns, skill-market, and local resources when enabled."
}
EOF

(
    cd "${STAGE_DIR}"
    find data manifest.json -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum > SHA256SUMS
)

TAR_PATH="${BACKUP_DIR}/beeftv-backup-${STAMP}.tar.gz"
"${TAR_BIN}" -czf "${TAR_PATH}" -C "${STAGE_DIR}" data manifest.json SHA256SUMS
chmod 600 "${TAR_PATH}"

FINAL_PATH="${TAR_PATH}"
if [[ -n "${PASSPHRASE_FILE}" ]]; then
    if [[ ! -f "${PASSPHRASE_FILE}" ]]; then
        echo "Passphrase file not found: ${PASSPHRASE_FILE}" >&2
        exit 1
    fi
    ENC_PATH="${TAR_PATH}.enc"
    openssl enc -aes-256-cbc -pbkdf2 -iter 200000 -salt -in "${TAR_PATH}" -out "${ENC_PATH}" -pass "file:${PASSPHRASE_FILE}"
    chmod 600 "${ENC_PATH}"
    rm -f "${TAR_PATH}"
    FINAL_PATH="${ENC_PATH}"
elif [[ -n "${PASSPHRASE}" ]]; then
    ENC_PATH="${TAR_PATH}.enc"
    CANVAS_BACKUP_SECRET="${PASSPHRASE}" openssl enc -aes-256-cbc -pbkdf2 -iter 200000 -salt -in "${TAR_PATH}" -out "${ENC_PATH}" -pass env:CANVAS_BACKUP_SECRET
    chmod 600 "${ENC_PATH}"
    rm -f "${TAR_PATH}"
    FINAL_PATH="${ENC_PATH}"
fi

(
    cd "$(dirname "${FINAL_PATH}")"
    sha256sum "$(basename "${FINAL_PATH}")" > "$(basename "${FINAL_PATH}").sha256"
    chmod 600 "$(basename "${FINAL_PATH}").sha256"
)

find "${BACKUP_DIR}" -maxdepth 1 -type f \( -name "beeftv-backup-*.tar.gz*" -o -name "open_ai_canvas-*.db.gz" \) -mtime +"${RETENTION_DAYS}" -delete || true
echo "Backup written: ${FINAL_PATH}"
