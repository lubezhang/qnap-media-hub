# Plex 全量管理页面、交互与业务逻辑复刻设计

> **配套文档**：[复刻设计](./replica-design.md) · [系统架构设计](../../architecture/system-architecture.md) · [开发规范](../../dev/dev-guide.md) · [Plex QPKG 实测分析](../2026-12-20-plex-qpkg-study/qpkg-analysis.md)  
> 基于对 `PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg`（内含 Plex Web `v4.162.1`）的只读静态剖析结果，在保持 **纯 Direct Play 零转码、零云端、Rust 单二进制** 前提下，完整复刻全部本地可闭环的管理页面、交互体验与后端业务逻辑。

---

## 1. 页面映射总表（Plex Web 五段式侧边栏）

| 分组 | 页面 | Hash 路由 | 核心能力 |
| :--- | :--- | :--- | :--- |
| **账户** | 账户 | `#!/settings/account` | 个人音轨/字幕偏好与改密 |
| **账户** | 已授权设备 | `#!/settings/devices` | 脱敏查看 Web/Infuse/Plex 凭证与一键撤销 |
| **账户** | Webhooks | `#!/settings/webhooks` | 完整 CRUD、事件订阅、一键发送测试与失败警报 |
| **账户** | 管理媒体库访问（管理员） | `#!/settings/manage-library-access` | 多用户增删改、角色、ACL 白名单、重置密码、签发 `X-Plex-Token` |
| **Web 端** | 常规 / 画质与直连 / 播放器 / 调试 | `#!/settings/web/*` | 卡片密度、纯直连说明、字幕样式实时联动、浏览器解码矩阵 |
| **状态** | 仪表盘 | `#!/settings/server/dashboard` | 实时会话与断开、7/30 天 SVG 趋势图、协议占比、Top 榜、存储占用 |
| **状态** | 警报 | `#!/settings/server/alerts` | 持久化 + WebSocket 实时告警、筛选与清空 |
| **状态** | 后台作业 | `#!/settings/server/jobs` | 扫描记录、Butler 8 项任务立即执行与零转码说明 |
| **设置** | 常规 | `#!/settings/server/general` | 友好名称、Debug/Verbose 日志、轮转份数、`ffprobe` 开关 |
| **设置** | 远程访问 | `#!/settings/server/remote-access` | 公网 URL/端口标记与局域网/公网连通性自检 |
| **设置** | 元数据代理 | `#!/settings/server/agents` | 免 Key 代理 / TMDB / 公共兜底配置与一键测速 |
| **设置** | 媒体库 | `#!/settings/server/library` | 定时扫盘、自动扫描、回收站软删除、删除保护、已看阈值、自定义忽略规则 |
| **设置** | 网络 | `#!/settings/server/network` | GDM UDP `32414`、Webhook 总开关、出站代理、LAN 网段、自定义 URL |
| **设置** | 语言 | `#!/settings/server/languages` | 全局默认音轨/字幕语言与显示模式 |
| **设置** | 计划任务 (Butler) | `#!/settings/server/butler` | 维护窗口起止小时、8 项维护任务开关与单次立即执行 |
| **设置** | 花絮与合集 | `#!/settings/server/extras` | 自动合集聚合开关、最小合集数量、本地花絮检测 |
| **设置** | 转码器与 DLNA | `#!/settings/server/direct-play` | 纯 Direct Play 架构与客户端连接说明 |
| **管理** | 媒体库管理 | `#!/settings/manage/libraries` | 多目录配置、`movies`/`tvshows`/`other`、扫描/刷新元数据/分析轨道/清空回收站 |
| **管理** | 故障排除 | `#!/settings/manage/troubleshooting` | 诊断日志下载、SQLite `VACUUM INTO` 热备份下载、优化、清理孤立缓存、清空回收站 |
| **管理** | 控制台 | `#!/settings/manage/console` | WebSocket 实时脱敏日志终端（分级着色、筛选、搜索、暂停、复制） |
| **管理** | 扩展能力说明 | `#!/settings/manage/extensions` | 优化版本、Live TV & DVR 与旧版 Python 插件替代方案说明 |

---

## 2. 数据库 Schema v4 增量

- **新增表**：`webhooks`、`alerts_log`、`user_preferences`。
- **增量列**：
  - `media_items`：`trashed_at`、`tagline`、`content_rating`
  - `libraries`：`language`、`auto_collections`、`hidden_from_home`
  - `access_tokens`：`token_id`（历史行自动回填）

---

## 3. 原生 Plex 管理端点（零云端兼容）

- `GET / PUT /:/prefs`：双向映射服务器核心偏好设置。
- `GET /butler` & `POST /butler/{task}`：Butler 任务清单与触发。
- `GET /activities`：当前运行中扫描作业。
- `PUT /library/optimize`、`PUT /library/clean/bundles`、`PUT /library/sections/{id}/emptyTrash`。
- `GET /diagnostics/logs`、`GET /diagnostics/databases`（管理员鉴权）。
- `GET /statistics/bandwidth`、`DELETE /status/sessions/terminate`。
- `GET /web`：直接打开内嵌 Web 控制台。

---

## 4. 安全与红线保障

- **R1**：全部新增路由使用 `axum 0.8` `{param}` 语法。
- **R2**：Webhook 与代理测速复用 `reqwest` (`rustls-tls`)，零 OpenSSL 依赖。
- **R4**：热备份固定落盘至 `data/db/backups/`，导出快照落盘 `data/tmp/` 并在发送后立即删除。
- **R5**：用户自定义忽略规则仅追加在内置 QNAP 系统目录过滤之后。
- **R7**：设备列表仅返回脱敏预览与 `token_id`，日志捕获层自动脱敏敏感参数。
