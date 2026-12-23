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

PROXY_ARGS=()
BUILD_PROXY="${HTTPS_PROXY:-${HTTP_PROXY:-${https_proxy:-${http_proxy:-}}}}"
if [ -n "${BUILD_PROXY}" ]; then
  BUILD_PROXY="${BUILD_PROXY/127.0.0.1/host.docker.internal}"
  BUILD_PROXY="${BUILD_PROXY/localhost/host.docker.internal}"
else
  DOCKER_PROXY="$(docker info --format '{{.HTTPProxy}}' 2>/dev/null || true)"
  if [ -n "${DOCKER_PROXY}" ] && [ "${DOCKER_PROXY}" != "<no value>" ]; then
    BUILD_PROXY="${DOCKER_PROXY}"
  fi
fi
if [ -n "${BUILD_PROXY}" ]; then
  echo "==> 检测到构建代理: ${BUILD_PROXY}"
  PROXY_ARGS=(
    --build-arg "HTTP_PROXY=${BUILD_PROXY}"
    --build-arg "HTTPS_PROXY=${BUILD_PROXY}"
    --build-arg "http_proxy=${BUILD_PROXY}"
    --build-arg "https_proxy=${BUILD_PROXY}"
  )
fi

echo "==> 开始容器化交叉编译 (aarch64-unknown-linux-musl) 并打包 QPKG..."
docker build \
  --platform linux/arm64 \
  "${PROXY_ARGS[@]}" \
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
