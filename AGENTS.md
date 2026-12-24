# QnapMediaHub Agent 执行规范

本文件面向在本项目中执行任务的 Agent 及项目组成员，只维护长期有效的执行规则与操作权限边界。具体开发规范、架构设计、模块契约、打包步骤和业务方案通过相关文档按需读取，以当前源码、配置和已确认契约为准：
- **系统架构与发布**：见 [系统架构设计](docs/architecture/system-architecture.md) · [QNAP QPKG 打包与发布](docs/architecture/qpkg-release.md)
- **开发规范与架构红线**：见 [开发规范与作业指南](docs/dev/dev-guide.md)
- **业务需求与专项方案**：见 [需求归类目录](docs/requirements/)

---

## 1. 研发规范遵守

- 架构分层、依赖边界、Rust/前端编码约束及提交前验证门禁（`cargo test`、`cargo build --release`、`sh -n`），严格遵守 [开发规范与作业指南](docs/dev/dev-guide.md)：
  - `axum 0.8` 路由参数统一使用 `{param}` 与 `/{*path}`，严禁使用 `:param`；
  - `reqwest` 禁用 OpenSSL 默认特性，统一使用 `rustls-tls`；`rusqlite` 统一使用 `bundled` 静态链接并开启 WAL 模式；
  - 严禁向 QTS `/tmp` 内存盘写入缓存或转码临时文件，统一收敛在 `${DATA_DIR}/tmp/`；
  - 扫描器必须默认过滤 `.@__thumb`、`@Recycle`、`#recycle`、`@Recently-Snapshot` 等系统目录；
  - 升级/重装钩子绝不删除 `${QPKG_DIR}/data/` 用户数据目录；
  - 严禁将 `*.qpkg`、`*.db*`、密码明文或完整 Token 提交至 Git 或写入日志；
  - 涉及 Infuse / Plex / Admin API 变更时，必须同步补充端到端回归测试 [infuse_e2e.rs](tests/infuse_e2e.rs)。
- 先确认真实数据源、调用链和责任层，再在所属层修复问题；不得用硬编码或展示兜底掩盖上游缺陷。
- 涉及参考包 `PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg` 的分析必须保持只读静态分析，严禁直接执行目标二进制或将解包文件遗留在工作区。

## 2. 文档创建与维护规范

- **文档分层结构**：项目文档统一收敛在 `docs/` 下（[README.md](README.md) 仅保留上手入口与索引），严禁创建零散临时 `.md`：
  - `docs/architecture/`：维护系统分层架构、核心链路、技术选型与 QPKG 构建发布方案（如 `system-architecture.md`、`qpkg-release.md`）。
  - `docs/dev/`：维护通用开发规范、环境配置、常用 Playbooks 与研发门禁（如 `dev-guide.md`）。
  - `docs/requirements/`：维护各业务需求、专项调研、方案设计、实施计划及验证记录。
- **需求目录归类与命名**：
  - 每个业务需求/专项采用独立子目录承载，路径为 `docs/requirements/<需求目录>/`。
  - **目录命名规则**：`YYYY-MM-DD-` + **最多 3 个英文单词**（全英文小写 kebab-case，禁止中文字符）。
  - 允许且推荐使用通用规范缩写（如 `qpkg`、`api`、`plex`、`opt`、`auth`、`sync`、`hls` 等），例如 `2026-12-20-plex-qpkg-study`、`2026-12-21-plex-core-replica`。
- **目录内文件命名规范**：
  - 目录内文件**去除重复日期前缀**，统一采用**全英文小写 kebab-case**，**最多 3 个英文单词**（不含扩展名）。
  - 文件命名语义清晰，推荐常用后缀：设计方案 `*-design.md`、实施计划 `*-plan.md`、接口契约 `*-api.md` / `*-contract.md`、分析报告 `*-analysis.md`、验证记录 `*-verify.md`。
- **资源文件与相对路径引用**：
  - 需求相关的截图与静态素材一律置于对应需求目录下，文件命名同样遵循全英文、最多 3 个单词规则（如 `infuse-error.png`）。
  - 文档内图片引用与站内文档互引一律使用**相对路径**（如 `./replica-plan.md`、`../../dev/dev-guide.md`），**禁止硬编码机器绝对路径**（`file:///` 或 `/Users/...`）；目录调整、文件重命名或架构/发布变更时，必须同步校验并修复站内相对引用。
