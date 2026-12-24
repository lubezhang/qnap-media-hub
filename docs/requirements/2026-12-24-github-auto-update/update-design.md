# GitHub 自动更新机制设计

> **目标**：让运行在 QNAP ARM64 NAS 上的 `QnapMediaHub` 能够直接从 GitHub Releases 自动检测新版本、低内存流式下载、执行 4 重完整性校验，并在升级前热备 SQLite 后通过脱离进程组脚本安全完成无损原地升级。  
> **配套文档**：[GitHub QPKG CI 设计](../2026-12-24-github-qpkg-ci/ci-design.md) · [开发规范](../../dev/dev-guide.md) · [系统架构设计](../../architecture/system-architecture.md)

---

## 1. 版本标识链路

1. **CI 编译期注入**：`.github/workflows/build-qpkg.yml` 在编译 `aarch64-unknown-linux-musl` 二进制时注入：
   - `QNAP_MEDIA_HUB_BUILD_VERSION`（等于 `QPKG_VER`，如 `1.0.0.12` 或 `1.1.0`）
   - `QNAP_MEDIA_HUB_GIT_SHA`（短提交哈希）
2. **QTS 运行期优先**：`.github/qpkg/shared/QnapMediaHub.sh` 读取 `/etc/config/qpkg.conf` 中的 `Version` 导出 `QNAP_MEDIA_HUB_QPKG_VERSION`。
3. **版本解析优先级**：`QNAP_MEDIA_HUB_QPKG_VERSION` → `QNAP_MEDIA_HUB_BUILD_VERSION` → `Cargo.toml` 的 `CARGO_PKG_VERSION`。
4. **数值比较**：支持 3/4 段版本号（如 `1.0.0` < `1.0.0.1` < `1.0.0.10` < `1.1.0`），避免 `main` 滚动构建重复提示更新。

---

## 2. 临时目录与 4 重安全校验

所有更新临时文件严格收敛于 `${DATA_DIR}/tmp/updates/`，日志写入 `${DATA_DIR}/logs/updater.log`（绝不写入 QTS `/tmp` 内存盘）。下载完成后按顺序执行：

1. **文件头检查**：前 64 字节必须包含 `#!/bin/sh` 自解压安装头；
2. **大小比对**：实际字节数必须严格匹配 GitHub Release Asset 声明的 `size`；
3. **SHA-256 比对**：流式计算全文件 SHA-256，与 Release 附带的 `SHA256SUMS.txt` 严格一致；
4. **QDK2 尾标与校验和**：末尾 10 字节必须等于 `QNAPQPKG  `，且 `tail[40..50]` 必须等于 `size * 3589 + 1_000_000_000` 前 10 位 ASCII 数字。

任一步失败立即删除 `.part` 临时文件并写入警报与更新日志。

---

## 3. QTS 脱离式无损升级与非 QTS 降级

- **QNAP QTS 环境**：
  1. 升级前调用 `VACUUM INTO` 自动热备份 SQLite 至 `${DATA_DIR}/db/backups/`；
  2. 生成 POSIX sh 脚本 `${DATA_DIR}/tmp/updates/apply-update.sh`，通过 `setsid`（或 `nohup` 回退）脱离父进程会话运行；
  3. 延迟 2 秒后执行 `sh "<qpkg>"`，退出码 `0` 或 `10` 视为成功并清理 `.qpkg`；失败则写入 `update-state.json` 并尝试重启原服务兜底；
  4. `package_routines` 保证升级不删除 `${QPKG_DIR}/data/`。
- **非 QTS 环境**（macOS / 普通 Linux）：完整支持版本检测、流式下载、4 重校验，并在 Web 端提供「下载 `.qpkg` 文件」按钮供手动上传安装，不执行安装脚本。

---

## 4. 设置项与管理 API（零 Schema 迁移）

所有配置保存在 SQLite KV `settings` 表：

| 配置项 | 默认值 | 说明 |
| :--- | :--- | :--- |
| `auto_update_enabled` | `true` | 定时从 GitHub Releases 自动检查更新 |
| `auto_update_install` | `false` | 仅 QTS、Butler 维护窗口且无活跃播放会话时自动静默安装 |
| `update_channel` | `stable` | `stable`（正式 Latest Release，推荐）或 `prerelease`（包含预发布版本） |
| `update_github_repo` | `lubezhang/qnap-media-hub` | `owner/repo` |
| `update_github_proxy` | `""` | 可选 GitHub 下载加速镜像前缀（同时复用系统 `http_proxy`） |
| `update_check_interval_hours` | `24` | 自动检查间隔（`1..=168` 小时） |

管理员专属接口：
- `GET /api/admin/updater/status`
- `POST /api/admin/updater/check`
- `POST /api/admin/updater/install`（支持 `{ download_only, sync }`）
- `GET /api/admin/updater/download`
- `GET /api/admin/updater/log`

Web 管理台入口：**设置 → 系统更新**（`#!/settings/server/updates`）。
