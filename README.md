# QnapMediaHub

面向 **QNAP ARM64 NAS** 的轻量级影音数据源服务（Rust 全静态单二进制，零宿主机 glibc / OpenSSL 依赖，**纯 Direct Play 零转码**），同时兼容 **Infuse Direct Mode（Jellyfin / Emby 协议）** 与 **原生 Plex API（XML / JSON + WebSocket + GDM）**。

## 核心特性

- **轻量单二进制**：基于 Rust（`tokio` + `axum 0.8` + `rusqlite bundled` + `rustls`）编译，Release 体积约 `11 MB`，零宿主机动态库依赖，适配 2–4 GB 内存的 ARM64 QNAP NAS。
- **纯 Direct Play 双协议互通**：异步 HTTP `206 Range` 原盘直连；同时兼容 Infuse Direct Mode（Jellyfin / Emby，挂载根路径、`/emby` 与 `/jellyfin` 前缀）与原生 Plex API（XML / JSON 协商 + WebSocket 实时事件 + 可选 GDM UDP `32414` 局域网发现），续播进度与已看状态全端实时互通。
- **多源刮削与媒体管理**：支持本地 NFO、`.plexignore`、`.plexmatch`、Plex 默认刮削服务、TMDB API v3 及开箱即用零 Key 公开聚合源（IMDb Suggest + Wikidata / Wikipedia + Bangumi + TVMaze）；支持匹配修正（Fix Match）、演职员头像、合集 / 播放列表、回收站软删除、可选 `ffprobe` HDR / 杜比视界轨道探测，以及纯 Rust SRT / ASS → WebVTT 字幕转换。
- **内嵌 Web 管理控制台**：通过 `rust-embed` 将深色工作台内嵌进单二进制（默认端口 `8620`，`/web` 直达），提供海报墙、HTML5 直连播放器、多用户与媒体库 ACL 隔离、实时日志 / 告警、Webhook、Butler 定时维护任务与 SQLite 热备份。
- **大库稳定性与 QNAP 隔离**：SQLite WAL 读写池隔离 + FTS5 全文检索 + 缩略图缓存 LRU 容量上限；扫描器默认过滤 `.@__thumb`、`@Recycle`、`#recycle`、`@Recently-Snapshot` 等系统目录，所有缓存与临时文件统一收敛在 `${DATA_DIR}/tmp/`，绝不写入 QTS `/tmp` 内存盘。

## 目录结构

```text
qnap-media-hub/
├── src/                    # Rust 服务端核心（api/、auth/、core/、db/、config.rs、lib.rs、main.rs、web.rs）
├── web/                    # 内嵌 Web 管理控制台（rust-embed 编译进单二进制）
├── tests/                  # 端到端集成测试（infuse_e2e.rs、plex_e2e.rs、scraper_e2e.rs、plex_scraper_e2e.rs、scale_stability_e2e.rs）
├── qpkg/                   # QNAP ARM64 QDK v2 打包模板（qpkg.cfg、package_routines、shared/QnapMediaHub.sh、icons/）
├── scripts/                # 容器化 ARM64 musl 编译打包脚本与图标生成脚本（Dockerfile.build、build-qpkg.sh、gen-icons.py）
├── docs/                   # 架构设计、QPKG 发布、开发规范与需求专题文档
├── AGENTS.md               # Agent 执行规范、研发红线与文档维护规范
└── CHANGELOG.md            # 版本更新日志
```

## 快速启动与验证

```bash
# 1. 本机快速启动联调（macOS / Linux，默认端口 8620）
cargo run --release -- --data-dir ./data --port 8620
# 或直接运行 Release 二进制：
./target/release/qnap-media-hub --data-dir ./data --port 8620

# 2. 运行单元测试与端到端集成测试
cargo test

# 3. 校验 Release 构建、前端 JS 语法与 QPKG Shell 脚本语法
cargo build --release
node --check web/player.js web/js/*.js
sh -n qpkg/shared/QnapMediaHub.sh && sh -n qpkg/package_routines && bash -n scripts/build-qpkg.sh

# 4. 容器化交叉编译并构建 ARM64 .qpkg（需先启动 OrbStack / Docker）
./scripts/build-qpkg.sh
```

> 默认管理员账号：`admin` / `admin123`（请登录后在 Web 控制台「系统设置」中及时修改）。

### 常用参数与环境变量

| CLI 参数 | 环境变量 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `--data-dir` | `QNAP_MEDIA_HUB_DATA_DIR` | `./data` | 持久化数据目录（数据库、缓存、日志、临时文件） |
| `--host` | `QNAP_MEDIA_HUB_HOST` | `0.0.0.0` | HTTP 监听地址 |
| `--port` | `QNAP_MEDIA_HUB_PORT` | `8620` | HTTP 监听端口 |
| — | `QNAP_MEDIA_HUB_FFPROBE` | 自动发现 | 可选 `ffprobe` 可执行文件路径（未安装时平滑降级） |
| — | `RUST_LOG` | `info` | 日志过滤级别（排障推荐 `info,tower_http=debug`） |

## QNAP ARM64 QPKG 安装速查

1. 在 QTS **App Center → 设置 → 常规** 中勾选 **「允许安装没有有效数字签名的应用程序」**。
2. 手动上传构建产物 `dist/QnapMediaHub_1.0.0_arm_64.qpkg`，安装完成后自动启用并监听 `:8620`。
3. 如需在共享目录直接查看日志与数据库，可自行创建 `/share/QnapMediaHubData`，启停脚本会自动 `mount --bind` 数据目录。
4. 常用服务管理命令：`/etc/init.d/QnapMediaHub.sh {start|stop|restart|status}`（升级与重装不会删除 `${QPKG_DIR}/data/`）。

> 详尽打包、尾部校验与 SSH 排障步骤见 [QNAP QPKG 打包与发布](docs/architecture/qpkg-release.md)。

## 客户端连接速查

### Infuse（Jellyfin / Emby 协议）
1. 在 Infuse 中选择 **添加文件 → 其他 → 添加 Jellyfin**（或 Emby，后端已同时兼容根路径、`/emby` 与 `/jellyfin` 前缀）。
2. 填入 **地址** `http://<NAS或本机局域网IP>:8620`、**用户名** `admin`、**密码** `admin123`。
3. 保持 **Direct Mode（直连模式）**，零转码播放并实时同步续播进度与已看状态。

### Plex 兼容客户端（零云端）
1. 登录 Web 控制台「用户与权限」或调用 `POST /api/plex/login` 生成本地 `X-Plex-Token`。
2. 客户端指向 `http://<NAS或本机局域网IP>:8620` 并携带 `X-Plex-Token`（默认 XML，`Accept: application/json` 返回 JSON）。
3. 播放进度与已看状态和 Jellyfin / Emby 及 Web 端实时互通；可在设置中按需开启 GDM（UDP `32414`）局域网发现。

## 专题文档

- **架构与发布**：[系统架构设计](docs/architecture/system-architecture.md) · [QNAP QPKG 打包与发布](docs/architecture/qpkg-release.md)
- **开发规范**：[AGENTS.md](AGENTS.md) · [开发规范与作业指南](docs/dev/dev-guide.md) · [CHANGELOG.md](CHANGELOG.md)
