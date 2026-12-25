# `QnapMediaHub` 系统架构设计文档

> **项目定位**：面向 QNAP ARM64 NAS 的极致轻量级影视数据源插件（专为 Apple 生态 Infuse Direct Mode 优化）  
> **架构模式**：**Rust 全静态单二进制（`aarch64-unknown-linux-musl`）+ SQLite WAL + 内嵌 Web 管理端（`rust-embed`）**  
> **配套文档**：[系统架构](./system-architecture.md) · [AGENTS.md](../../AGENTS.md) · [开发规范](../dev/dev-guide.md) · [Plex QPKG 实测分析](../requirements/2026-12-20-plex-qpkg-study/qpkg-analysis.md) · [v1.0 复刻设计](../requirements/2026-12-21-plex-core-replica/replica-design.md)

---

## 一、项目定位、语言选型与技术栈基线

### 1.1 背景与设计目标

ARM 架构 QNAP NAS 通常配备 **2–4 GB 内存**、弱 CPU 与有限的硬件转码能力；而 **Infuse**（iOS / iPadOS / macOS / Apple TV）天然具备几乎全格式（4K Remux、HEVC 10-bit、杜比视界、TrueHD、DTS-HD、ASS 特效字幕）的**端侧本地硬解 Direct Play** 能力。

| 核心目标 | 指标 / 策略 |
| :--- | :--- |
| **极致轻量** | Release 全静态二进制约 **`11 MB`**，目标长期常驻 15–40 MB，零 GC 抖动 |
| **零转码高吞吐直连** | 默认向 Infuse 宣告 `Direct Play`，通过异步 HTTP `Range`（`206 Partial Content`）恒定低内存直传 4K Remux |
| **零宿主机依赖** | Rust + `musl` 全静态链接，彻底规避不同 QTS 版本的 glibc 差异 |
| **数据与程序彻底分离** | 升级、重装、QTS 卷迁移不丢失数据库与用户进度；严格保护 QTS `/tmp` 内存盘 |

### 1.2 与现有方案对比

| 维度 | Plex Media Server | Jellyfin (.NET) | 纯 SMB / WebDAV | **QnapMediaHub (v0.1)** |
| :--- | :--- | :--- | :--- | :--- |
| 闲置常驻内存 | ~150–400 MB | ~250–600 MB | ~5–15 MB | **~7.7 MB 实测** |
| 安装包体积 | ~95 MB（2,699 文件） | ~100–200 MB | 系统内置 | **~7–10 MB**（lite） |
| 服务端刮削与海报墙 | 强（云端绑定） | 强（偏重） | 无（依赖 Infuse 端扫） | **轻快（本地 NFO 优先 + TMDB）** |
| Infuse Direct Mode | 不走 JF/Emby 协议 | 支持 | 不支持 | **原生契合（根 / `/emby` / `/jellyfin`）** |
| 播放进度多端同步 | 支持（需账号） | 支持 | 依赖 iCloud | **服务端 SQLite 实时同步** |
| 硬盘休眠友好度 | 一般（后台任务多） | 一般 | 高 | **高（定时扫描优先 + 可选监听）** |

### 1.3 开发语言选型（Rust vs Go）

本项目属于**长期常驻、资源受限（ARM64 2–4GB RAM）、IO 密集、协议契约强类型化**的服务端程序，**Rust 非常契合**。

| 评估维度 | Rust (`musl` 静态) | Go (`CGO_ENABLED=0`) | 本项目权衡 |
| :--- | :--- | :--- | :--- |
| 常驻内存与尾延迟 | **7–40 MB，无 GC 抖动** | 30–80 MB，有 GC 周期 | Rust 在 2GB 低配 NAS 上优势显著 |
| ARM64 静态编译 | `aarch64-unknown-linux-musl` 成熟 | 原生交叉编译极简 | 两者皆可；Rust 须避开 OpenSSL/动态 C 库 |
| 二进制体积 | **~7 MB（strip + LTO）** | ~12–20 MB | Rust 更精简 |
| 异步大文件流式 IO | `tokio` + `axum` 恒定缓冲直传 | `net/http` + `http.ServeContent` | 两者均足够跑满千兆/2.5G 网口 |
| JSON 协议安全性 | `serde` 编译期约束类型 | struct tag 运行时易漏字段 | Rust 更利于严密对接多客户端 API |
| QNAP 实测佐证 | **Plex 自己也携带 `ld-musl-aarch64.so.1`**（见 [Plex QPKG 实测分析](../requirements/2026-12-20-plex-qpkg-study/qpkg-analysis.md)） | — | 规避 QTS 宿主机老旧 glibc；Rust 全静态更彻底 |

### 1.4 核心技术栈基线

| 层级 | 选型 | 关键说明 / 约束 |
| :--- | :--- | :--- |
| 异步运行时 | `tokio` | `rt-multi-thread`、`fs`、`signal`、`sync`、`time`、`tokio-util` (`io`) |
| HTTP Web 框架 | `axum 0.8` + `tower-http` | 路径参数统一 `{param}` / `/{*path}`；支持 CORS 与 Trace 日志 |
| 数据库 | `rusqlite`（`bundled`） | **静态编译内置 SQLite**，零动态库依赖，强制 WAL 模式 |
| 序列化 | `serde` + `serde_json` + `toml` | 对接 Jellyfin/Emby PascalCase JSON 与本地 `config.toml` |
| HTTP 客户端 | `reqwest`（`rustls-tls`） | **禁用 OpenSSL 默认特性**，纯 Rust `rustls`，支持 HTTP/SOCKS5 代理 |
| XML / NFO 解析 | `quick-xml` | 解析 Kodi / Emby / TMM `.nfo` 文件 |
| 密码与凭证 | `pbkdf2` + `sha2` + `hmac` + `rand` | PBKDF2-HMAC-SHA256 加盐哈希 + 32 字节随机 hex Token |
| 前端静态嵌入 | `rust-embed` + `mime_guess` | 将 `web/` 编译进单一二进制 |
| 日志与 CLI | `tracing` + `tracing-subscriber` + `clap` | 支持 `RUST_LOG` 与 `--data-dir` / `--port` |
| 媒体探测与传输 | 可选外置 `ffprobe`（纯 Direct Play 零转码） | 不编入主二进制；`Semaphore(1)` 单并发探测，缺失时平滑降级 |

---

## 二、总体分层架构

### 2.1 系统分层架构图（v0.1 当前基线）

```mermaid
flowchart TD
    subgraph Clients["客户端层"]
        Infuse["Infuse (iOS / iPadOS / macOS / tvOS)\nDirect Mode"]
        Browser["浏览器\nQTS App Center WebUI 入口"]
    end

    subgraph HTTP["HTTP 服务层 (axum :8620)"]
        Auth["鉴权提取器\nX-Emby-Authorization / Token / api_key"]
        JFAPI["Jellyfin / Emby Direct Mode API\n(根 / /emby / /jellyfin 前缀)"]
        Streamer["异步 Range 流式引擎\n206 Partial Content / 字幕流 / 图片缓存"]
        AdminAPI["管理端 API & rust-embed Web UI"]
    end

    subgraph Core["核心引擎层"]
        Scanner["媒体扫描器\n增量指纹 + 噪音过滤"]
        Parser["文件名解析器\n电影 / SxxExx / 多版本 / 外挂字幕"]
        Scraper["元数据刮削器\n本地 NFO/图片 优先 > TMDB API v3"]
    end

    subgraph Storage["存储与 NAS 系统层"]
        SQLite[("SQLite (WAL)\n${DATA_DIR}/db/qnap-media-hub.db")]
        Cache[("图片/日志/tmp\n${DATA_DIR}/")]
        MediaShares[("NAS 共享媒体目录\n/share/Media 等 (只读)")]
        TMDB["TMDB API v3\n(支持镜像 / 代理)"]
    end

    Infuse -->|"REST / HTTP Range"| Auth
    Browser -->|"HTTP"| AdminAPI
    Auth --> JFAPI
    Auth --> Streamer

    JFAPI --> SQLite
    Streamer --> MediaShares
    AdminAPI --> Core
    AdminAPI --> SQLite

    Scanner --> MediaShares
    Scanner --> Parser
    Parser --> Scraper
    Scraper --> MediaShares
    Scraper --> TMDB
    Scraper --> Cache
    Scanner --> SQLite
    Scraper --> SQLite
```

> 当前架构已演进至 **纯 Direct Play 零转码双协议架构**：原生 Plex API（XML/JSON + WS + 可选 GDM UDP `32414`）、Jellyfin/Emby Direct Mode、多用户 ACL、合集/播放列表、批量中文字幕与 ZIP 字幕包匹配、Plex 默认刮削器 + TMDB + 零 Key 公开聚合源、Web 直连播放器、作业暂停/恢复/停止、GitHub 自动更新与离线 `.qpkg` 升级；服务端视频转码端点明确返回 `501`。详见 [v1.0 复刻设计](../requirements/2026-12-21-plex-core-replica/replica-design.md)。

### 2.2 Infuse Direct Mode 播放闭环时序图

```mermaid
sequenceDiagram
    participant I as Infuse (Direct Mode)
    participant S as QnapMediaHub (:8620)
    participant DB as SQLite (WAL)
    participant FS as /share/... 媒体文件

    I->>S: GET /System/Info/Public
    S-->>I: ServerName, Version (10.9.11), Id
    I->>S: POST /Users/AuthenticateByName (Username, Pw)
    S->>DB: 校验 PBKDF2 密码并签发 AccessToken
    S-->>I: User + AccessToken + ServerId

    I->>S: GET /Users/{UserId}/Views & /GroupingOptions & /Library/VirtualFolders
    S->>DB: 查询媒体库列表
    S-->>I: 视图与分组配置

    I->>S: GET /Users/{UserId}/Items/Latest & /Resume & /Shows/NextUp
    S->>DB: 查询最新入库与进度
    S-->>I: 条目列表 + ImageTags

    I->>S: GET /Items/{ItemId}/Images/Primary
    S-->>I: 本地/缓存海报 (ETag / Cache-Control)

    I->>S: POST /Items/{ItemId}/PlaybackInfo
    S->>DB: 查询 MediaSources / 轨道 / 外挂字幕
    S-->>I: SupportsDirectPlay=true, SupportsTranscoding=false

    I->>S: GET /Videos/{ItemId}/stream?static=true (Range: bytes=0-...)
    S->>FS: tokio::fs::File seek + 256KiB 流式读取
    S-->>I: 206 Partial Content (Accept-Ranges: bytes)

    loop 播放中每 10–30 秒
        I->>S: POST /Sessions/Playing/Progress (PositionTicks)
        S->>DB: 更新 user_item_data.position_ticks
        S-->>I: 204 No Content
    end

    I->>S: POST /Sessions/Playing/Stopped (PositionTicks)
    S->>DB: 达 90% 自动标记 played=1
    S-->>I: 204 No Content
```

---

## 三、Infuse 协议对接（Jellyfin / Emby Direct Mode 兼容层）

### 3.1 鉴权与多前缀兼容

- 鉴权提取器（`src/auth/mod.rs`）统一按以下优先级提取 Token：
  1. `X-Emby-Authorization` / `Authorization` 中的 `MediaBrowser Token="...", Client="...", Device="...", DeviceId="...", Version="..."`
  2. `X-Emby-Token` / `X-MediaBrowser-Token`
  3. Query 参数 `api_key` / `ApiKey` / `apiKey` / `token` / `X-Emby-Token`
- `src/lib.rs` 通过 `jellyfin_router()` 同时挂载在**根路径**、**`/emby`** 与 **`/jellyfin`** 前缀下，兼容 Infuse 选择 Jellyfin 或 Emby 协议直连。

### 3.2 核心端点清单

| 分类 | 方法与路径 | 用途与关键行为 |
| :--- | :--- | :--- |
| 系统与插件 | `GET /System/Info/Public`、`/System/Info`、`GET/POST /System/Ping`、`GET /Plugins` | 兼容 Jellyfin `10.9.11` 发现与握手 |
| 用户与认证 | `POST /Users/AuthenticateByName`、`GET /Users/Public`、`/Users/Me`、`/Users/{user_id}` | PBKDF2 密码校验，返回 `User`/`AccessToken`/`ServerId` |
| 视图与配置 | `GET /Users/{user_id}/Views`、`/GroupingOptions`、`/Library/MediaFolders`、`/Library/VirtualFolders`、`/DisplayPreferences/{id}` | Infuse 握手必调接口 |
| 筛选与分类 | `GET /Items/Counts`、`/Items/Filters`、`/Items/Filters2`、`/Genres`、`/Persons`、`/Studios` | 类型/数量/过滤元数据 |
| 浏览与详情 | `GET /Items`、`/Users/{user_id}/Items`、`/Users/{user_id}/Items/{item_id}`、`/Latest`、`/Resume` | 分页、搜索、排序与过滤 |
| 剧集 | `GET /Shows/{series_id}/Seasons`、`/Shows/{series_id}/Episodes`、`/Shows/NextUp` | 季/集树与下一集推荐 |
| 辅助节点 | `Similar`、`SpecialFeatures`、`LocalTrailers`、`Ancestors`、`Intros`、`ThemeMedia` | 防止客户端详情页 404 |
| 播放信息 | `GET/POST /Items/{item_id}/PlaybackInfo` | 始终宣告 `SupportsDirectPlay: true`、`SupportsTranscoding: false` |
| 流与字幕 | `GET/HEAD /Videos/{item_id}/stream`、`/Videos/{item_id}/stream.{ext}`、`/Items/{item_id}/Download`、`GET /Videos/{item_id}/{media_source_id}/Subtitles/{index}/Stream.{format}` | 异步 HTTP `206` Range 与 `416` 越界处理，支持 `HEAD` |
| 图片资源 | `GET/HEAD /Items/{item_id}/Images/{image_type}`（含 `/{index}`） | 优先本地图，季/集无图回退剧集海报，带 `ETag` |
| 播放进度 | `POST /Sessions/Playing`、`/Progress`、`/Stopped`、`/Capabilities*`、`/Logout` | `1 秒 = 10,000,000 ticks`，达 90% 自动标记已看 |
| 已看/收藏 | `POST/DELETE /Users/{user_id}/PlayedItems/{item_id}`、`FavoriteItems/{item_id}` | 实时同步 `user_item_data` |

---

## 四、核心子系统概述

- **媒体扫描与解析（`src/core/parser.rs`、`src/core/scanner/`）**：模块化拆分为 `mod.rs`、`movie.rs`、`episode.rs`、`other.rs`、`maintenance.rs`；增量指纹 `(size, mtime_ms)` 跳过未变更文件（`WalkDir` 卸载至 `spawn_blocking` 且 `follow_links(false)`）；支持电影/剧集/SP/动漫/多版本聚合与 `split_apart` 独立保留；自动忽略 `.@__thumb`、`@Recycle`、`#recycle`、`@Recently-Snapshot`、`._*` 与小体积 `sample`。
- **元数据刮削与字幕（`src/core/nfo.rs`、`plex_agent.rs`、`tmdb.rs`、`public_meta/`、`subtitles.rs`、`subtitle_pack.rs`、`subtitle_batch.rs`）**：优先级为 `.plexmatch` > 本地 NFO & 本地图片 > Plex 默认代理 / TMDB API v3 / 无 Key 公开聚合源；全站出站请求经 `src/core/net_guard.rs` 执行 SSRF 防护与分块流式限长。
- **高性能流式引擎（`src/api/stream.rs`）**：基于 `tokio::fs::File` + `ReaderStream::with_capacity(256 KiB)`，支持 `bytes=start-end`、`bytes=start-`、`bytes=-suffix` 与 `If-None-Match`（`304`），纯 Rust SRT/ASS → WebVTT 实时转换，内存占用与视频文件体积脱钩。
- **安全与自更新（`src/auth/`、`src/core/updater.rs`、`src/core/log_capture.rs`）**：会话 Token SHA-256 哈希落库（兼容旧明文）+ 改密/降权自动吊销 + 登录失败滑动窗口限流；鉴权走只读连接池并节流刷 `last_used_at`；日志经独立写盘线程轮转并全量脱敏；更新器强制校验 `SHA256SUMS.txt`、限制 128MB、`apply-update.sh` 显式收敛 `TMPDIR` 并支持二进制失败回滚。
- **内嵌 Web 管理端（`src/web.rs`、`web/`）**：`rust-embed` 编译进单一二进制并下发 `CSP` / `X-Frame-Options` / `Referrer-Policy` / `nosniff` 安全头；提供海报墙分页浏览、HTML5 直连播放器、多用户 ACL、批量字幕与 ZIP 包匹配、后台任务暂停/恢复/停止、实时日志与更新管理。

---

## 五、数据存储与 SQLite Schema（v0.1 基线）

### 5.1 运行时目录隔离

所有动态数据收敛在 `${DATA_DIR}`（QTS 上为 `${QPKG_DIR}/data`）：

```text
${DATA_DIR}/
├── config.toml            # 监听地址、端口、server_name、server_id、日志级别
├── db/
│   └── qnap-media-hub.db     # SQLite WAL 主数据库（含 -wal / -shm）
├── cache/
│   └── images/            # TMDB 海报/背景图缓存
├── logs/                  # 引导与业务轮转日志
├── tmp/                   # 专用 TMPDIR（严禁写 QTS ~64MB /tmp 内存盘）
└── qnap-media-hub.pid        # 进程 PID 文件
```

### 5.2 SQLite PRAGMA 与核心表（Schema v10）

```sql
PRAGMA page_size = 4096;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 5000;
PRAGMA foreign_keys = ON;
PRAGMA cache_size = -32000;            -- 写连接 32MB 页缓存（另有 4 连接只读池各 16MB）
PRAGMA mmap_size = 134217728;          -- 128MB 内存映射降低 HDD 随机页读
PRAGMA temp_store = MEMORY;
PRAGMA journal_size_limit = 67108864;  -- 限制 WAL 体积 64MB
PRAGMA wal_autocheckpoint = 1000;
```

核心表（Schema v10，源码见 [schema.rs](../../src/db/schema.rs) 与 [migrations.rs](../../src/db/migrations.rs)）：`users`、`user_library_permissions`、`user_preferences`、`access_tokens`、`libraries`、`media_items`、`media_items_fts`（FTS5 trigram，按 `rowid` 定位更新）、`media_people`（演员/导演反查与相似推荐索引）、`media_extras`（本地预告片与花絮索引）、`media_files`、`media_streams`、`external_subtitles`、`user_media_stream_prefs`、`user_item_data`、`collections`、`collection_items`、`playlists`、`playlist_items`、`playback_history`、`webhooks`、`alerts_log`、`settings`、`scan_jobs`、`schema_migrations`。v9 新增 `idx_user_item_data_resume_pos` 与 `idx_media_items_parent_type_idx` 覆盖索引，v10 新增 `media_people` / `media_extras` 并配套按路径局部扫描、媒体库体检中心、可选 Kodi `.nfo`/海报回写、TMDB Episode Groups / 绝对集号、热备份安全还原与跨平台观影进度迁移；HTTP 层挂载 `CompressionLayer` gzip 压缩（跳过音视频/图片/二进制流），Jellyfin 与 Plex 共用原子写盘 + mtime/size 指纹缩略图缓存。

---

## 六、关键风险与工程避坑清单

| 风险项 | 具体表现 | 应对策略 |
| :--- | :--- | :--- |
| **破坏 NAS 硬盘休眠** | `inotify` 或高频扫盘唤醒机械硬盘 | 默认手动/低频定时扫描；实时监听按库显式开启 |
| **QNAP 缩略图污染** | `.@__thumb` / `@Recycle` 文件被误入库 | 扫描器内置黑名单过滤 |
| **QTS `/tmp` 爆满** | 约 64MB 内存盘写入大图或转码分片引发系统异常 | 运行时须将 `TMPDIR` 收敛至 `${DATA_DIR}/tmp` |
| **4K Range 句柄耗尽** | 频繁拖拽 seek 触发 `Too many open files` | 启动脚本设置 `ulimit -n 8192` |
| **国内 TMDB 访问受限** | 刮削超时、海报裂图 | 支持自定义 API 镜像、图片 CDN 与 HTTP/SOCKS5 代理，且本地 NFO 优先 |
| **2GB ARM 设备 OOM** | 并发解码大图/拉起多个 `ffprobe` | `ffprobe` 单并发 + `kill_on_drop` + 4MB stdout 上限；缩略图并发 `2` + 离散档位；流式固定 `256 KiB` 缓冲 |
| **大体积 `.qpkg` 入库** | 参考包 95MB 污染 Git 历史 | `.gitignore` 严格忽略 `*.qpkg`、`target/`、`*.db*` |
