# 开发规范与作业指南（`QnapMediaHub`）

> **目标读者**：在本仓库中执行研发、重构、排错与审查的工程师及 AI Coding Agent。  
> **使用原则**：修改代码前必须遵守本文红线与验证门禁；系统架构与打包规范见 [系统架构设计](../architecture/system-architecture.md) 与 [QPKG 打包与发布](../architecture/qpkg-release.md)。  
> **配套文档**：[开发规范](./dev-guide.md) · [系统架构设计](../architecture/system-architecture.md) · [QPKG 打包与发布](../architecture/qpkg-release.md) · [AGENTS.md](../../AGENTS.md)

---

## 1. 研发环境基线

- **核心工具链**：Rust `1.92+`（本机 macOS `aarch64-apple-darwin`）、`Docker / OrbStack`（用于容器化编译 `aarch64-unknown-linux-musl` 与运行 QDK2 `qbuild`）。
- **可选增强工具**：本机已安装 `ffmpeg` / `ffprobe 8.0`（用于 Phase 2 真实媒体探测与 HLS 转码联调验证）。
- **本地开发调试**：
  ```bash
  # 带完整 HTTP 请求路径/状态码日志启动（定位 Infuse 兼容问题必备）
  RUST_LOG=info,tower_http=debug cargo run -- --data-dir ./data --port 8620
  ```

---

## 2. 八条架构与安全红线（绝对禁止违反）

| # | 红线规则 | 正确做法 |
| :-: | :--- | :--- |
| **R1** | **禁止在 `axum 0.8` 路由中使用 `:param` 语法** | 所有路径参数必须使用 `{param}`，通配符使用 `/{*path}`，否则启动即 panic。 |
| **R2** | **禁止引入 OpenSSL 或宿主机动态 C 库依赖** | `reqwest` 必须设 `default-features = false` 并启用 `rustls-tls`；`rusqlite` 必须启用 `bundled`。 |
| **R3** | **禁止绕过 SQLite WAL 与统一初始化 PRAGMA** | 所有数据库连接必须经过 `Database::open()`，保持 `page_size=4096`、`WAL`、`busy_timeout=5000`、`foreign_keys=ON`。 |
| **R4** | **禁止向 QTS `/tmp` 内存盘写入临时文件或转码分片** | 一切缓存、日志、转码分片与 `TMPDIR` 必须收敛在 `${DATA_DIR}/tmp/`。 |
| **R5** | **禁止扫描器收录 QNAP 系统噪音目录** | 保持忽略 `.@__thumb`、`@Recycle`、`#recycle`、`@Recently-Snapshot`、`._*` 与小体积 `sample`。 |
| **R6** | **禁止升级或重装钩子删除 `${QPKG_DIR}/data/`** | `package_routines` 中只用 `mkdir -p` 补齐目录，保障无损升级与卷迁移。 |
| **R7** | **禁止提交大体积 `.qpkg`、数据库文件或泄漏明文凭证** | `.gitignore` 忽略 `*.qpkg`、`*.db*`、`target/`、`dist/`；日志严禁打印密码明文或完整 Token。 |
| **R8** | **禁止对参考包做破坏性操作或遗留临时解包文件** | `PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg` 仅作只读静态分析，临时文件仅放会话 `scratch/`。 |

---

## 3. 高频开发任务标准作业流程（Playbooks）

### Playbook A：新增或修复 Infuse / Jellyfin / Emby 兼容接口

1. 开启 `RUST_LOG=info,tower_http=debug` 复现请求，从日志确认客户端真实请求的 **方法、路径、Query 与状态码**；
2. 在 [src/api/jellyfin.rs](../../src/api/jellyfin.rs) 实现 handler，响应字段保持 `PascalCase`，鉴权统一走 `require_user()`；
3. 在 [src/lib.rs](../../src/lib.rs) 的 `jellyfin_router()` 中注册路由，**自动同步覆盖根路径、`/emby` 与 `/jellyfin` 三套前缀**；
4. 在 [tests/infuse_e2e.rs](../../tests/infuse_e2e.rs) 补充对应端到端回归断言；
5. 运行 `cargo test` → `cargo build --release` → 重启本地服务实测。

### Playbook B：数据库 Schema 演进（v1 → v3 迁移规范）

1. 所有变更必须通过 `schema_migrations` 版本表做**幂等增量迁移**，确保老版本 `./data/db/qnap-media-hub.db` 无损升级；
2. 禁止在已有字段上做破坏性删除或重建丢表；
3. 为新增查询路径配套索引，并在单元测试中验证「旧库升级 + 新库直建」两条路径一致。

### Playbook C：修改内嵌 Web 管理端（`web/`）

1. 静态资源位于 [web/](../../web/)，通过 `rust-embed` 编译进二进制；
2. 修改 HTML/CSS/JS 后必须重新执行 `cargo build --release` 才会生效；
3. 所有动态插入页面的字符串须经 `escapeHtml()` 转义，防止 XSS。

### Playbook D：文档新增与维护

严格遵守 [AGENTS.md §2](../../AGENTS.md#2-documentation-standards)：
- 架构/发布 → `docs/architecture/`；
- 开发规范 → `docs/dev/`；
- 专题需求/调研/计划 → `docs/requirements/YYYY-MM-DD-<最多3英文词>/`，文件去日期前缀且最多 3 个英文词；
- 所有站内互引一律使用**相对路径**，禁止硬编码 `file:///` 或 `/Users/...`。

---

## 4. 提交前验证门禁

```bash
# 1. 单元测试与端到端集成测试全部通过
cargo test

# 2. Release 单二进制编译通过（无错误）
cargo build --release

# 3. QPKG Shell 脚本语法校验通过
sh -n qpkg/shared/QnapMediaHub.sh && sh -n qpkg/package_routines && bash -n scripts/build-qpkg.sh

# 4. （改动 Dockerfile / QPKG 模板时）执行容器打包验证
./scripts/build-qpkg.sh
```
