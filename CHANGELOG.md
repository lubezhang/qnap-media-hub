# 更新日志 (CHANGELOG)

## v1.0.0 (2026-12-25)

> **版本口径说明**：与 `Cargo.toml` 及 `.github/qpkg/qpkg.cfg` 统一为 `1.0.0` 系列（后续由 GitHub Actions `next-version.py` 基于 Conventional Commits 自动递增）。架构定案为 **纯 Direct Play 零转码**，已移除服务端 `ffmpeg` 转码。

### 安全、稳定性与架构加固（全面 Review 修复）
- 【Schema v8 & 并发底座】FTS5 触发器改用 `media_items.rowid` $O(\log N)$ 定位更新，消除大库导入 $O(N^2)$ 退化；补齐 `playback_history(started_at)`、`playlist_items(item_id)`、`access_tokens(user_id, last_used_at)` 索引；鉴权 `get_user_by_token` 改走只读连接池 + 5 分钟节流 `try_lock` 更新 `last_used_at`；`ReadPool` 改为 `VecDeque + Condvar` 无队头阻塞；开启 `journal_size_limit = 64MB` 与 `wal_autocheckpoint = 1000`；多表写（`save_settings`、`replace_streams_and_subs`、`prune_stale_files`、`empty_trash`、`split/merge/dedup`、`mark_item_tree_played`）全部事务化。
- 【安全加固】新增 `src/core/net_guard.rs` 统一 SSRF 防护与流式响应限长；修复 `upload_subtitle` `language` 路径穿越与 fail-open、跨条目 `file_id` IDOR、批量 `add_playlist` 越权、跨用户播放历史与 WS 事件过滤、`/photo/:/transcode` 鉴权限流；Webhook 管理 API 收紧为管理员专用（前端 UI 已下线）；Token 改为 SHA-256 哈希落库并在改密/降权时吊销旧令牌；新增三协议统一登录失败限流；移除默认明文密码日志并升级全量循环脱敏与独立日志写盘线程；`subtitle_pack.rs` 实现全仓零 `unsafe`；新增 `CSP` / `X-Frame-Options` / `Referrer-Policy` / `nosniff` 并收紧 CORS。
- 【崩溃/死锁/状态机修复】修复 `split_apart` 条目重扫后被错误重新合并的回归；修复 `JobControl::wait_if_paused()` `Notify` 丢唤醒死锁；修复 4 处 UTF-8 字节切片与 `Instant` 减法 Panic；`ffprobe` 增加 `.kill_on_drop(true)`、`-i` 与 4MB 输出上限；修复定期/全库元数据刷新误永久锁定 `metadata_locked`；自更新器强制要求 `SHA256SUMS.txt`、限制 128MB 下载体积、`apply-update.sh` 显式导出 `TMPDIR` 并支持二进制失败自动回滚。
- 【前端、打包与 CI】修复 WS 鉴权失效死循环重连、`logout()` 资源清理、播放器事件与字幕轨道绑定、路由卸载监听器清理与大库分页；QPKG 启停脚本替换 `ps -ef` 列错位并二次校验 PID；CI 启用全量 `cargo test --locked` 与 `cargo clippy --all-targets -- -D warnings`，拆分最小权限发布 job 并锁定 `QDK` commit SHA；新增 `tests/security_e2e.rs`。

### 历史里程碑（2026-12-22 ~ 2026-12-24）
- 【批量中文字幕与作业控制】支持剧集/季批量中文字幕检索与 ZIP 字幕包匹配（Schema v5–v7）、后台任务暂停/恢复/停止、手动上传 `.qpkg` 升级与自动重载、Plex 默认元数据代理刮削、GitHub Actions ARM64 `musl` 自动构建与发布；移除 Webhooks 前端页面。
- 【Plex Web 全量管理工作台复刻】重构 `web/` 为模块化零构建深色工作台（顶栏全局实时搜索 + 实时活动指示器 + 设置齿轮 + 用户菜单），完整实现 `账户` / `Web 端` / `状态(Status)` / `设置(Settings)` / `管理(Manage)` 五段式侧边栏与 Hash 路由（`/web` 可直达）。
- 【Schema v4 无损迁移】新增 `webhooks`、`alerts_log`、`user_preferences` 表及 `media_items`（`trashed_at`/`tagline`/`content_rating`）、`libraries`（`language`/`auto_collections`/`hidden_from_home`）、`access_tokens.token_id` 增量列。
- 【媒体库类型与高级管理】新增 `other`（其他视频/家庭视频）媒体库类型、多目录挂载、扫描自定义忽略规则追加、回收站软删除（`auto_empty_trash`）、刷新元数据、批量轨道分析、清空回收站、全字段元数据编辑/锁定、取消匹配、自定义海报/背景图 URL 与技术信息弹窗（Get Info）。
- 【实时日志、Webhook 与 Butler 计划任务】新增 `src/core/log_capture.rs`（内存环形缓冲 + 文件轮转 + 自动脱敏）、`src/core/webhook.rs`（异步事件投递与测试）、`src/core/scheduler.rs`（8 项 Butler 维护任务与夜间窗口调度）、`GET /api/admin/ws` 实时推送总线，以及 `VACUUM INTO` 数据库热备份与孤立缓存清理（Clean Bundles）。
- 【原生 Plex 管理端点】新增 `/:/prefs`、`/butler`、`/activities`、`/library/optimize`、`/library/clean/bundles`、`/library/sections/{id}/emptyTrash`、`/diagnostics/logs`、`/diagnostics/databases`、`/statistics/bandwidth`、`/status/sessions/terminate`。
- 【仪表盘趋势与分析】仪表盘新增 7/30 天 SVG 播放次数与直连流量趋势图、协议占比、热门用户/影片榜、存储占用统计与强制断开会话。

## v1.0.0 (2026-12-21)

> **架构定案**：按用户要求采用 **纯 Direct Play 零转码架构**，移除服务端 `ffmpeg` 视频转码（HLS/fMP4）、转码配额及 `full` 大包，保持极致轻量单二进制。

### 新增功能
- 【数据库 v1 → v3】新增 `src/db/migrations.rs` (`schema_migrations` 版本表)，幂等自动升级老库，新增 `user_library_permissions`、`collections`、`collection_items`、`playlists`、`playlist_items`、`playback_history` 及 `media_files`/`media_streams`/`access_tokens.protocol` 增量列。
- 【多用户与 ACL】新增统一 `src/auth/acl.rs`，向 Jellyfin / Plex / Admin 三套 API 强制实施媒体库白名单隔离（越权返回 `403`），数据按 `user_id` 独立隔离。
- 【合集与播放列表】支持 NFO `<set>` 与 TMDB `belongs_to_collection` 自动聚合合集，以及手动合集/播放列表 CRUD，在 Jellyfin（`BoxSet`/`/Playlists`）、Plex（`/library/sections/{id}/collections`/`/playlists`）与 Web UI 三端互通。
- 【可选 `ffprobe` 与纯 Rust 字幕】新增 `src/core/probe.rs` 单并发（`Semaphore::new(1)`）精确探测 HDR10/HLG/Dolby Vision/声道/章节/内封字幕，无 `ffprobe` 时自动降级轻量解析；新增纯 Rust 外挂 `.srt` → WebVTT 转换接口 `/api/stream/subtitles/{item_id}/{file_id}/{index}`。
- 【原生 Plex API + WS + GDM】新增 `src/api/plex/`（XML/JSON 双格式协商、`X-Plex-Token` 零云端鉴权、根路径内容协商、Sections/Metadata/Hubs/Search/Playlists、`/library/parts/...` 206 Range 直连、纯 Rust `image` 本地图片缩放 `/photo/:/transcode`、`/:/timeline`/`/:/scrobble` 跨协议进度互通、`WS /:/websockets/notifications` 实时事件推送）与可选 UDP `32414` GDM 局域网发现；`/video/:/transcode/universal/start.m3u8` 明确返回 `501`（零转码）。
- 【监听与调度】新增 `src/core/watcher.rs`（`notify` 按库开关 + 30s 防抖）与 `src/core/scheduler.rs`（定时增量扫盘、缩略图缓存清理、过期会话回收、SQLite `PRAGMA optimize`）。
- 【类 Plex Web 海报墙与直连播放器】升级 `web/` 内嵌前端，新增海报墙首页、详情页（精确轨道徽章、多版本切换、一键复制直连 URL）、纯 HTML5 直连播放器 `web/player.js`（WebVTT 字幕切换与 10s 进度互通）、用户/ACL 管理、一键生成 `X-Plex-Token`、实时会话与近 7/30 天统计及定时任务面板。
- 【测试验证】新增 `tests/plex_e2e.rs` 覆盖 v1→v3 无损迁移、ACL 隔离、NFO `<set>` 自动合集、真实 `ffprobe` 探测 + 纯 Rust SRT→VTT、Plex XML/JSON 与跨协议进度互通断言。
- 【Plex 刮削内核集成】从 `PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg` 只读静态提取并纯 Rust 复刻核心刮削能力（零新增依赖、零 Schema 变更、零云端私有端点）：
  - 新增 `src/core/plexignore.rs`（`.plexignore` 注释、转义、文件名与相对路径/目录 glob 忽略）与 `src/core/plexmatch.rs`（`.plexmatch` 元数据提示与 `s01e02:`/`e03:`/`sp01:`/`ep:` 逐集映射）；
  - 升级 `src/core/parser.rs`（46+ 视频扩展名、混淆反转、反向垃圾位图 `CleanName`、`{imdb-}`/`{tmdb-}`/`{tvdb-}`/`{edition-}` 内联标签、分盘 `stack_base`、日期剧/SP/动漫 OP/ED 识别及电影库剧集防护）；
  - 升级 `src/core/nfo.rs`（补齐 `tagline`/`mpaa`/`tvdb_id`/`tmdb_collection_id`/`<ratings>`/`<writer>`/`<producer>`、纯文本 Scene NFO IMDb 兜底、`season.nfo` 与扩展图片发现）；
  - 升级 `src/core/tmdb.rs` 与 `src/core/scanner.rs`（`/find` 外部 ID 级联、Levenshtein 打分公式、语言权重图片优选、`season_cache`、季/集及日期剧 `air_date` 在线刮削、`en-US` 回退、系列 `rematch` 联动刷新）；
  - 新增 `GET /api/admin/tmdb/search` 并升级 Web「匹配修正（Fix Match）」弹窗（候选列表展示海报/评分/简介并一键绑定，保留手动 TMDB ID），配套文档 [scraper-analysis.md](docs/requirements/2026-12-21-plex-scraper-study/scraper-analysis.md) 与本地 Mock TMDB 端到端测试 `tests/scraper_e2e.rs`。
- 【自建元数据代签代理与中英混排搜索】复刻 Plex `/services/tmdb` 解耦代签架构，客户端免填 TMDB Key（严守合规边界，不盗用 Plex 私有云端接口）：
  - 新增 `src/core/metadata_proxy.rs` 与 `qnap-infuse proxy` 子命令（支持严格白名单 SSRF 防护、自动剥离客户端 `api_key`、可选 `PROXY_TOKEN` 鉴权与图片代理转发），零新增依赖、零 Schema 变更；
  - 升级 `src/core/tmdb.rs` 支持 `metadata_proxy_url` + `metadata_proxy_token` 免 Key 代理模式，并新增中英混排片名自动拆分回退搜索（如「`哪吒Nezha Birth of the Demon Child`」自动拆分为 `哪吒` 与 `Nezha Birth of the Demon Child` 并按 Levenshtein 合并打分）；
  - 新增 `proxy/cloudflare-worker/`（免费 Cloudflare Worker 边缘缓存版）与 `proxy/Dockerfile` + `proxy/docker-compose.yml`（VPS/Docker 自托管版），更新 Web「系统设置」UI 与部署指南（历史记录，后续已移除）。
- 【开箱即用零 Key 公开聚合刮削器】新增 `src/core/public_meta.rs`（IMDb Suggest + Wikidata/中文维基 + TVMaze 公开免费 API）：未配置 TMDB Key 或代理时自动无缝接管扫描刮削、季/集刮削、Fix Match 候选搜索与手动绑定，零配置直接可用。

## v0.1.0 (2026-12-20)

### 新增功能
- 【核心服务】基于 Rust (`tokio` + `axum 0.8` + `rusqlite bundled` + `rustls`) 实现极轻量单二进制影视服务（Release 二进制约 `7.0 MB`，实测启动常驻 RSS `7.7 MB`），支持 `SIGTERM` 优雅停机与 SQLite WAL checkpoint。
- 【Infuse 协议】实现 Jellyfin 10.9 Direct Mode 核心 REST API（认证、Views、Items、Seasons/Episodes、Latest、Resume、NextUp、PlaybackInfo 强制 Direct Play、进度上报/已看/收藏），支持 `X-Emby-Authorization`、`X-Emby-Token` 与 `api_key`。
- 【流式与刮削】实现异步 HTTP `Range` (`206` / `416`、`HEAD`) 恒定低内存视频流与外挂字幕流（`.srt`/`.ass`/`.ssa`/`.vtt`）；支持电影/剧集命名解析、自动过滤 QNAP `.@__thumb`/`@Recycle`、本地 NFO/海报优先及 TMDB 可选刮削（支持镜像地址与 HTTP/SOCKS5 代理）。
- 【管理后台】通过 `rust-embed` 内嵌深色主题 Web 控制台（默认 `:8620`），支持仪表盘、文件系统目录浏览、媒体库增删与扫描、TMDB ID 手动绑定、系统设置与改密。
- 【QPKG 打包】对齐参考包 `PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg` 实测规范，建立 QNAP ARM64 QDK v2 打包模板、启停脚本、3 张标准 GIF89a 图标与 Docker 构建脚本。
- 【测试验证】补充单元测试与端到端测试 `tests/infuse_e2e.rs`，覆盖完整 Infuse Direct Mode 登录、扫描、图片、Range 流、外挂字幕、续播与 NextUp 链路。

### 问题修复与优化
- 【Infuse 握手】补齐 `GroupingOptions`、`Plugins`、`Library/VirtualFolders`、`DisplayPreferences`、`Items/Filters`、`Similar`、`SpecialFeatures`、`LocalTrailers`、`Ancestors`、`Intros`、`ThemeMedia`、`Sessions/Logout` 等常用接口，修复 Infuse 初次连接报 `An error occurred`。
- 【多前缀兼容】将 Jellyfin 路由同时挂载至根路径、`/emby` 与 `/jellyfin` 前缀，兼容 Infuse 选择 Jellyfin 或 Emby 协议直连。
