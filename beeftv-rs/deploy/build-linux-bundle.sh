#!/usr/bin/env bash
set -euo pipefail

# Build a ready-to-deploy Linux x86_64 release bundle on a build machine / CI
# so your 1C1G VPS never compiles Rust or Node.
ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
OUT_DIR="${ROOT_DIR}/beeftv-rs/dist-bundle"
TAR_PATH="${ROOT_DIR}/beeftv-rs/beeftv-rs-linux-amd64.tar.gz"

echo "[1/4] Building React frontend (web/dist)..."
(cd "${ROOT_DIR}/web" && bun install --frozen-lockfile && bun run build)

echo "[2/4] Building Rust server and standalone MCP client (release)..."
(cd "${ROOT_DIR}/beeftv-rs" && cargo build --locked --release -p beeftv-server -p beeftv-mcp)

echo "[3/4] Assembling bundle..."
rm -rf "${OUT_DIR}"
mkdir -p "${OUT_DIR}/bin" "${OUT_DIR}/web" "${OUT_DIR}/plugin-packages" "${OUT_DIR}/deploy"
cp "${ROOT_DIR}/beeftv-rs/target/release/beeftv-server" "${OUT_DIR}/bin/beeftv-server"
chmod +x "${OUT_DIR}/bin/beeftv-server"
install -D -m 0755 "${ROOT_DIR}/beeftv-rs/target/release/beeftv-mcp" "${OUT_DIR}/tools/beeftv-mcp"
cp -r "${ROOT_DIR}/web/dist" "${OUT_DIR}/web/dist"
cp -r "${ROOT_DIR}/plugin-packages/." "${OUT_DIR}/plugin-packages/"
cp -r "${ROOT_DIR}/beeftv-rs/deploy/." "${OUT_DIR}/deploy/"
cp "${ROOT_DIR}/deploy/cloud/backup-sqlite.sh" "${OUT_DIR}/deploy/backup-sqlite.sh"
cp "${ROOT_DIR}/deploy/cloud/restore-backup.sh" "${OUT_DIR}/deploy/restore-backup.sh"

# CI supplies the same executable it tested against historical Go workspaces.
if [[ -n "${BEEFTV_MIGRATION_TOOL:-}" ]]; then
  install -D -m 0755 "${BEEFTV_MIGRATION_TOOL}" "${OUT_DIR}/tools/beeftv-schema-migrate"
  "${OUT_DIR}/tools/beeftv-schema-migrate" --version
fi

echo "[4/4] Packing ${TAR_PATH}..."
tar -czf "${TAR_PATH}" -C "${OUT_DIR}" .
echo "Done: ${TAR_PATH}"
