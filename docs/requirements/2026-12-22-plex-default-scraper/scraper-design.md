# Plex 默认刮削服务迁移设计与实现说明

> 本文描述 QnapInfuse 基于 [Plex 1.43.5 默认刮削服务静态逆向分析](./scraper-analysis.md) 落地的完整迁移方案，涵盖数据库 Schema v6、`plex_agent` 模块、扫描/刷新/Fix Match 编排、API 契约、Web 管理后台升级与验证策略。
>
> 相关文档：[逆向分析报告](./scraper-analysis.md) · [系统架构设计](../../architecture/system-architecture.md) · [开发规范与作业指南](../../dev/dev-guide.md)

## 1. 设计目标与原则

- **零新增 Cargo 依赖、零转码依赖**：完全复用现有 `reqwest`（`rustls-tls`）、`rusqlite`（`bundled` + WAL）、`axum 0.8`、`serde_json` 与 `tokio`。
- **严格合规**：绝不调用 `meta.plex.tv/metadata/key` 或 `meta.plex.tv/tmdb/key`。官方主机 `metadata.provider.plex.tv` 仅在用户填写自有 `X-Plex-Token` 时启用；自建兼容提供端（自定义 URL）允许无 Token 接入。
- **平滑多级回退**：
  `本地 NFO/海报 → Plex 默认刮削（已配置 Token/提供端） → 自建元数据代理（免 Key） → TMDB API v3 → 公共兜底刮削`。
- **向后兼容**：保留既有 `tmdb_api_key`、`metadata_proxy_url`、公共兜底与 `create_library_ext` / `update_library_ext` 调用契约，旧版数据库打开即自动幂等升级。

## 2. 数据库 Schema v6 变更

`LATEST_SCHEMA_VERSION` 升级至 `6`，`migrate_v6` 在保留全部历史数据的前提下幂等补齐列：

1. **`libraries` 表扩展**：
   - `agent TEXT`：媒体库绑定的刮削代理标识（默认 `auto`，新 UI 默认电影 `tv.plex.agents.movie`、剧集 `tv.plex.agents.series`、其他视频 `tv.plex.agents.none`）。
   - `agent_prefs_json TEXT`：序列化的 `LibraryAgentPrefs` JSON，包含 `country`、`show_ordering`、`ratings_source`、`use_original_title`、`localized_artwork`、`use_season_titles`、`include_adult`、`auto_collection_threshold`。
2. **`media_items` 表扩展**：
   - `plex_guid TEXT`：持久化 `plex://movie/<key>` / `plex://show/<key>` 等原始 Plex GUID，刷新和匹配时优先复用，`unmatch` 时清空。
3. **全局 `settings` 键值扩展（9 项 `plex_*` 配置）**：
   - `plex_metadata_enabled`（默认开启）
   - `plex_metadata_url`（默认 `https://metadata.provider.plex.tv`）
   - `plex_metadata_token`（日志脱敏 `redact_secrets` 已加入 `"plex_metadata_token="`）
   - `plex_metadata_country`（默认 `CN`）
   - `plex_ratings_source`（默认 `auto`）
   - `plex_show_ordering`（默认 `tmdbAiring`）
   - `plex_use_original_title`（默认关闭）
   - `plex_localized_artwork`（默认开启）
   - `plex_include_adult`（默认关闭）
   - 同时通过 `get_or_create_machine_id()` 持久化稳定的 `X-Plex-Client-Identifier`。

## 3. 核心模块：`src/core/plex_agent.rs`

- **偏好合并（`EffectivePlexPrefs::resolve`）**：按「单条目 `item_prefs` > 媒体库 `agent_prefs` / `language` > 全局 `settings` > 默认值」优先级解析；`item_prefs` 同时兼容 `camelCase`（`languageOverride`、`useOriginalTitle`、`showOrdering`）与 `snake_case` 键名。
- **自描述发现与缓存（`discover`）**：调用 `GET <base_url>/?includePreferences=1`，解析 `MediaProvider.Feature[]` 动态获取 `match` 与 `metadata` 路径，内存缓存 30 分钟；发现失败时回退默认路径 `/library/metadata/matches` 与 `/library/metadata`。
- **匹配与详情**：
  - `search_movies` / `search_tv`：支持双语查询变体、`openSubtitlesHash`、文件名与外部 `guid` 提示，候选结果标记 `source: "plex"` 且 `tmdb_id` 格式为 `plex:<movie|show>:<ratingKey>`。
  - `fetch_movie_by_key`：携带 `updating=1&includeReviews=1`，关闭自动合集时追加 `excludeElements=Collection`。
  - `fetch_tv_by_key` / `fetch_tv_season`：透传 `episodeOrder=<showOrdering>` 并按 `use_season_titles` 决定是否采用远端季标题。
- **字段解析与媒体资产缓存**：
  - `select_rating` 按 `ratingsSource`（`imdb` / `rottentomatoes` / `tmdb` / `auto`）选取评分。
  - `parse_external_guids` 提取 `imdb://` 与 `tmdb://`。
  - `extract_artwork` 支持 `coverPoster`、`background`、`clearLogo` 及 `localizedArtwork` 语言优选，并缓存至 `${DATA_DIR}` 对应媒体图片与演员头像目录。
- **安全防护**：
  - **路径穿越防护**：`parse_plex_id` 拒绝任何包含 `/`、`\` 的输入，`is_safe_rating_key` 严格限定 ASCII 字母/数字/`-`/`_`/`.` 且禁止 `.` 与 `..` 及连续 `..`。
  - **SSRF 防护**：`is_safe_image_url` 拒绝非 `http`/`https`、本地/内网保留地址，仅显式放行与所配置 `base_url` 同 host 的图片 URL（兼顾自建兼容提供端与本地 Mock 测试）。

## 4. 扫描、刷新与 API 契约

### 4.1 扫描器与单条目刷新（`src/core/scanner.rs`）

- 按 `lib.agent` 分发：
  - `tv.plex.agents.none`：仅使用文件名基础解析，零外网请求。
  - `tv.plex.agents.localmedia`：仅读取本地 NFO 与海报/背景图，零外网请求。
  - `tv.plex.agents.movie` / `tv.plex.agents.series` / `auto`：按优先级依次尝试 Plex 默认刮削、自建代签代理/TMDB v3、公开免 Key 聚合源。
  - `tmdb` / `public`：强制直连对应后端。
- 支持 `auto_collection_threshold` 自动建合集阈值、`tagline` / `content_rating` / `logo` 落库、`seen_series` 记录 `(tmdb_id, plex_guid)` 加速剧集同剧集数复用。
- `rematch_item_by_tmdb` 支持 `plex:movie:<key>` / `plex:show:<key>` / `plex://<kind>/<key>` 并同步刷新季集与合集。
- `refresh_single_item` 优先按 `plex_guid` 与条目级 `item_prefs` 刷新，严格尊重 `locked_fields` 与全局锁定开关。

### 4.2 HTTP API 扩展

| 路由 | 说明 |
| --- | --- |
| `GET /system/agents` | 返回内置 4 个代理清单（`tv.plex.agents.movie`、`series`、`localmedia`、`none`）Plex XML/JSON。 |
| `GET /api/admin/metadata/search` | `/api/admin/tmdb/search` 语义别名；支持 `agent=auto|plex|tmdb|public` 与 `library_id` 参数。 |
| `POST /api/admin/network/test-agent?target=plex` | 探测 Plex 默认刮削提供端 `MediaProvider` 发现，返回 `ok`、`provider: "plex_metadata"`、`feature_count`、`latency_ms`。同时修复既有 `/healthz` → `/health` 探测笔误。 |
| `GET /api/admin/media/{id}/artwork/candidates` | 优先聚合 Plex `coverPoster`/`background` 候选图，同时修复 TMDB URL 重复拼接 `/3` 与 `/t/p` 缺陷。 |
| `POST /api/admin/media/{id}/rematch` | 支持绑定 `plex:movie:<key>`、`plex:show:<key>`、`tmdb` 或 `imdb` ID。 |
| Plex XML `item_node` | `guid` 优先输出 `item.plex_guid`，新增 `<Guid id="tmdb://..."/>` 与 `<Guid id="imdb://..."/>` 子节点及 `tagline`/`contentRating`。 |

## 5. Web 管理后台升级

- **元数据代理设置（`web/js/settings-server.js`）**：顶部新增「Plex 默认刮削服务」配置区（启用开关、自有 Token、提供端 URL、国家、评分来源、剧集排序、原始片名、本地化海报、成人内容），新增「测试 Plex 刮削」按钮并更新优先级提示。
- **添加/编辑媒体库（`web/index.html`、`web/js/app.js`、`web/js/settings-manage.js`）**：新增 `#lib-agent` 随类型联动切换、`#lib-agent-adv` 折叠偏好区（含三态 `Option<bool>` 选择），以及媒体库卡片代理名称徽标。
- **Fix Match 与单条目高级偏好（`web/index.html`、`web/js/app.js`、`web/js/media-menu.js`）**：搜索栏新增代理源下拉与来源徽标，修复点击「选择」时读取 `c.id` 而非 `c.tmdb_id` 的既有缺陷；单条目编辑「高级」Tab 支持 `languageOverride`、`useOriginalTitle`、`showOrdering` 与 `Plex GUID` 展示。

## 6. 验证策略

- **单元测试**：`src/core/plex_agent.rs` 覆盖 ID 解析与路径穿越拦截、`MediaProvider` Feature 发现、Match 请求体构建、`ratingsSource`/`useOriginalTitle`/`localizedArtwork` 解析、SSRF 防护与官方主机 Token 校验。
- **端到端集成测试**：`tests/plex_scraper_e2e.rs` 使用本地 `axum` Mock Server 覆盖 Schema v6 迁移、连通测试、电影/剧集库扫描与请求头/偏好校验、搜索与 Fix Match、Plex XML `<Guid>` 输出与 `/system/agents`、`localmedia`/`none` 零外网请求、以及单条目 `locked_fields` 与 `languageOverride` 刷新。
- **门禁校验**：`node --check web/player.js web/js/*.js`、`cargo test`、`cargo build --release`、`sh -n qpkg/shared/QnapInfuse.sh`。
