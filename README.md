# QnapInfuse

面向 **QNAP ARM64 NAS** 的极致轻量级影视数据源插件（Rust 全静态单二进制，零宿主机 glibc 依赖，**纯 Direct Play 零转码**），同时支持 **Infuse Direct Mode（Jellyfin/Emby 协议）** 与 **原生 Plex API（XML/JSON + WS + GDM）**。

## 目录结构

```text
qnap-infuse/
├── src/                    # Rust 服务端核心（api/、auth/、core/、db/、config.rs、web.rs）
├── web/                    # 内嵌 Web 管理控制台（rust-embed 编译进单二进制）
├── tests/                  # 端到端集成测试（infuse_e2e.rs、plex_e2e.rs、scraper_e2e.rs）
├── proxy/                  # 自建元数据代签代理部署包（Cloudflare Worker + Dockerfile/Compose）
├── qpkg/                   # QNAP ARM64 QDK v2 打包模板（qpkg.cfg、package_routines、shared/、icons/）
├── scripts/                # 容器化 ARM64 musl 编译与 QPKG 一键构建脚本
├── docs/                   # 架构设计、QPKG 发布、开发规范与需求专题文档
├── AGENTS.md               # Agent 执行规范、研发红线与文档维护规范
└── CHANGELOG.md            # 版本更新日志
```

## 快速启动

```bash
# 1. 本机快速启动联调（macOS / Linux，默认端口 8620）
./target/release/qnap-infuse --data-dir ./data --port 8620
# 或源码运行：
cargo run --release -- --data-dir ./data --port 8620

# 2. 运行单元测试与 Infuse 端到端集成测试
cargo test

# 3. 校验 QPKG Shell 脚本语法
sh -n qpkg/shared/QnapInfuse.sh && sh -n qpkg/package_routines && bash -n scripts/build-qpkg.sh

# 4. 容器化交叉编译并构建 ARM64 .qpkg（需先启动 OrbStack / Docker）
./scripts/build-qpkg.sh
```

> 默认管理员账号：`admin` / `admin123`（请登录后在 Web 控制台「系统设置」中及时修改）。

## 客户端连接速查

### Infuse（Jellyfin / Emby 协议）
1. 在 Infuse 中选择 **添加文件 → 其他 → 添加 Jellyfin**（或 Emby，后端已同时兼容 `/emby` 与 `/jellyfin` 前缀）。
2. 填入 **地址** `http://<NAS或本机局域网IP>:8620`、**用户名** `admin`、**密码** `admin123`。
3. 保持 **Direct Mode（直连模式）**，零转码播放并实时同步续播进度与已看状态。

### Plex 兼容客户端（零云端）
1. 登录 Web 控制台「用户与权限」或调用 `POST /api/plex/login` 生成本地 `X-Plex-Token`。
2. 客户端指向 `http://<NAS或本机局域网IP>:8620` 并携带 `X-Plex-Token`（默认 XML，`Accept: application/json` 返回 JSON）。
3. 播放进度与已看状态和 Jellyfin/Emby 及 Web 端 100% 实时互通；可选开启 GDM（UDP `32414`）局域网发现。

## 专题文档

- **架构与发布**：[系统架构设计](docs/architecture/system-architecture.md) · [QNAP QPKG 打包与发布](docs/architecture/qpkg-release.md)
- **开发规范**：[AGENTS.md](AGENTS.md) · [开发规范与作业指南](docs/dev/dev-guide.md) · [CHANGELOG.md](CHANGELOG.md)
- **需求文档**：[Plex ARM64 QPKG 静态分析](docs/requirements/2026-12-20-plex-qpkg-study/qpkg-analysis.md) · [Plex 全量管理页面复刻](docs/requirements/2026-12-22-plex-admin-replica/replica-design.md) · [Plex 刮削逻辑提取与集成](docs/requirements/2026-12-21-plex-scraper-study/scraper-analysis.md) · [自建元数据代理部署指南](docs/requirements/2026-12-22-metadata-proxy/proxy-guide.md) · [v1.0 影音核心增强版设计](docs/requirements/2026-12-21-plex-core-replica/replica-design.md) · [v1.0 分阶段实施计划](docs/requirements/2026-12-21-plex-core-replica/replica-plan.md)
