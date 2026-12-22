#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
DIST_DIR="${ROOT_DIR}/dist"
mkdir -p "${DIST_DIR}"

if ! command -v docker >/dev/null 2>&1; then
  echo "错误：未检测到 docker，请先安装 Docker Desktop 或 OrbStack。" >&2
  exit 1
fi

if ! docker info >/dev/null 2>&1; then
  echo "错误：Docker 守护进程未启动（请先启动 OrbStack / Docker Desktop）。" >&2
  exit 1
fi

echo "==> 开始容器化交叉编译 (aarch64-unknown-linux-musl) 并打包 QPKG..."
docker build \
  --platform linux/arm64 \
  -f "${ROOT_DIR}/scripts/Dockerfile.build" \
  --target artifact \
  --output "type=local,dest=${DIST_DIR}" \
  "${ROOT_DIR}"

echo "==> 打包完成，产物如下："
ls -lh "${DIST_DIR}"/*.qpkg
if command -v shasum >/dev/null 2>&1; then
  shasum -a 256 "${DIST_DIR}"/*.qpkg
elif command -v sha256sum >/dev/null 2>&1; then
  sha256sum "${DIST_DIR}"/*.qpkg
fi
