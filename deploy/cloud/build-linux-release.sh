#!/usr/bin/env bash
set -euo pipefail

# Linux amd64 发布包构建脚本（须在 Linux 主机、Linux 容器或具备 Linux CGO 交叉编译器环境下运行）。
# 输出：bin/beeftv-server、web/、official-plugins/、deploy/cloud/、COMMIT.txt 与 SHA256SUMS.txt。

ROOT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)"
VERSION_VALUE="$(tr -d '\r\n' < "${ROOT_DIR}/VERSION" 2>/dev/null || echo "dev")"
COMMIT_SHA="$(git -C "${ROOT_DIR}" rev-parse HEAD 2>/dev/null || echo "unknown")"
SHORT_SHA="$(git -C "${ROOT_DIR}" rev-parse --short=12 HEAD 2>/dev/null || echo "unknown")"
BUILD_TIME="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
OUT_DIR="${CANVAS_RELEASE_OUT_DIR:-${ROOT_DIR}/../运行产物/release-linux-amd64-${SHORT_SHA}}"

HOST_OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
if [[ "${HOST_OS}" == "linux" ]]; then
    if ! command -v gcc >/dev/null 2>&1; then
        echo "BLOCKED: gcc is required on Linux for CGO_ENABLED=1 (SQLite driver)." >&2
        exit 1
    fi
    CC_BIN="gcc"
else
    if ! command -v x86_64-linux-gnu-gcc >/dev/null 2>&1; then
        echo "BLOCKED: building linux/amd64 with CGO_ENABLED=1 (go-sqlite3) on ${HOST_OS} requires x86_64-linux-gnu-gcc (or Linux/Docker/WSL environment)." >&2
        exit 1
    fi
    CC_BIN="x86_64-linux-gnu-gcc"
fi

command -v go >/dev/null 2>&1 || { echo "go compiler not found" >&2; exit 1; }
command -v bun >/dev/null 2>&1 || { echo "bun not found" >&2; exit 1; }
bun "${ROOT_DIR}/scripts/package-agent-host.mjs" linux/amd64 --verify-runtime

rm -rf "${OUT_DIR}"
mkdir -p "${OUT_DIR}/bin" "${OUT_DIR}/web" "${OUT_DIR}/official-plugins" "${OUT_DIR}/deploy/cloud"

(
    cd "${ROOT_DIR}/plugin-packages"
    ./build-packages.sh
    cp -f ./*.beeftv-plugin "${OUT_DIR}/official-plugins/"
)

(
    cd "${ROOT_DIR}/web"
    BEEFTV_FULL_MEDIA_RESOURCES=0 bun run build:slim
    cp -Rp dist/. "${OUT_DIR}/web/"
)

(
    cd "${ROOT_DIR}/backend"
    LDFLAGS="-s -w -X infinite-canvas/backend/internal/buildinfo.Version=${VERSION_VALUE} -X infinite-canvas/backend/internal/buildinfo.Commit=${COMMIT_SHA} -X infinite-canvas/backend/internal/buildinfo.BuildTime=${BUILD_TIME}"
    GOENV=off GOTOOLCHAIN=local CGO_ENABLED=1 GOOS=linux GOARCH=amd64 CC="${CC_BIN}" \
        go build -trimpath -ldflags "${LDFLAGS}" -o "${OUT_DIR}/bin/beeftv-server" ./cmd/server
)
chmod 755 "${OUT_DIR}/bin/beeftv-server"

cp -Rp "${ROOT_DIR}/deploy/cloud/." "${OUT_DIR}/deploy/cloud/"
bun "${ROOT_DIR}/scripts/package-agent-host.mjs" linux/amd64 "${OUT_DIR}/bin/agent-host"
printf '%s\n' "${COMMIT_SHA}" > "${OUT_DIR}/COMMIT.txt"

(
    cd "${OUT_DIR}"
    find bin web official-plugins deploy COMMIT.txt -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum > SHA256SUMS.txt
)

TAR_OUT="${OUT_DIR}.tar.gz"
tar -czf "${TAR_OUT}" -C "$(dirname "${OUT_DIR}")" "$(basename "${OUT_DIR}")"
sha256sum "${TAR_OUT}" > "${TAR_OUT}.sha256"

echo "Linux release built: ${OUT_DIR}"
echo "Archive: ${TAR_OUT}"
