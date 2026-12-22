# QnapInfuse v1.0 影音核心增强版设计方案

> **配套文档**：[设计方案](./replica-design.md) · [实施计划](./replica-plan.md) · [系统架构设计](../../architecture/system-architecture.md) · [QPKG 打包与发布](../../architecture/qpkg-release.md) · [开发规范](../../dev/dev-guide.md)  
> 复刻 **Plex Media Server** 核心电影/剧集能力，同时保留 **Infuse Direct Mode（Jellyfin/Emby 协议）** 原生体验与 Rust 极致轻量的 **QNAP ARM64** 单二进制优势。

---

## 1. 升级背景与功能边界

### 1.1 v0.1 已验证成果

- Infuse 实机已验证完整握手：`System/Info/Public` → `AuthenticateByName` → `Views` → `GroupingOptions` → `VirtualFolders` → `DisplayPreferences` → `Resume`/`NextUp` → `Items/Latest` → `Videos/{id}/stream`（HTTP `206` 范围流 `0–1ms`）。
- 单二进制含 SQLite WAL、`rustls` TLS 与内嵌 Web 管理端仅 **`7.0 MB`**，启动后常驻内存仅 **`7.7 MB`**。

### 1.2 「影音核心增强版」范围边界

| 分类 | 内容 |
| :--- | :--- |
| **完整纳入** | 原生 Plex API（XML/JSON 双格式 + GDM 局域网发现）、保留现有 Jellyfin/Emby API、可选 `ffprobe` 真实音视频/HDR/杜比视界/内封字幕/章节探测（无二进制平滑降级）、纯 Rust 外挂 `.srt` → WebVTT 转换、合集（Collections）与播放列表（Playlists）、类 Plex Web 海报墙与纯 Direct Play 播放器、多用户与媒体库权限隔离、实时目录监听（`notify`）与定时任务调度、WebSocket 实时会话与播放/带宽统计、纯轻量单二进制 QPKG 打包 |
| **明确不做** | **服务端视频转码（HLS/fMP4）、用户转码配额、`ffmpeg` 内置大包（`full` 档位）**、音乐库、照片库、DLNA/UPnP、Live TV/DVR、闭源 ML 音频指纹/广告跳过、强绑定 `plex.tv` 云端的 `Plex Relay` / `CrashUploader` / 已废弃 Python 2.7 插件框架 |

---

## 2. 升级后跨协议系统架构

一套 SQLite 数据库 + 一套核心扫描/探测/转码引擎，同时服务三类客户端，**播放进度、已看状态、合集、播放列表与多用户权限全端 100% 互通**。

```mermaid
flowchart TD
    subgraph Clients["客户端层"]
        Infuse["Infuse (iOS/macOS/tvOS)\nJellyfin/Emby 或 Plex 协议\n(100% Direct Play)"]
        PlexClients["Plex 兼容客户端\n(XML/JSON + GDM 发现)"]
        WebUI["浏览器 Web 客户端\n海报墙 + 详情 + 内置播放器"]
    end

    subgraph HTTP["HTTP / WS 服务层 (axum :8620)"]
        PlexAPI["原生 Plex API 层\nMediaContainer XML/JSON\n/identity /library /hubs /playlists\n/video/:/transcode /photo/:/transcode\n/:/timeline /:/scrobble /status/sessions"]
        JFAPI["Jellyfin / Emby API 层\n(根路径 / /emby / /jellyfin)\nViews / Items / BoxSet / Playlists"]
        Stream["异步 Range 流与 HLS 分片服务\n206 直传 / .m3u8 / .ts / .vtt"]
        AdminAPI["Admin API & rust-embed Web UI\n多用户 / 权限 / 统计 / 任务"]
        WS["WebSocket 实时事件\n/:/websockets/notifications"]
    end

    subgraph Core["核心引擎层"]
        Scanner["增量扫描器 + notify 监听\n30s 防抖 + 定时任务调度"]
        Meta["NFO (含 set) + TMDB\n(含 belongs_to_collection)"]
        Probe["ffprobe 低并发探测队列\nHDR/DV/声道/内封字幕/章节/缩略图"]
        Transcode["ffmpeg HLS 转码管理器\nRemux 优先 / 按需 x264 / 超时回收"]
        ACL["多用户权限与会话统计器\nLibrary ACL + 活跃会话 + 字节统计"]
        GDM["UDP 32414 GDM 发现\n(可选开关)"]
    end

    subgraph Storage["存储层"]
        DB[("SQLite WAL (Schema v3)\n${DATA_DIR}/db/qnap-infuse.db")]
        Tmp[("临时转码与缓存\n${DATA_DIR}/tmp/transcode/")]
        Media[("NAS 共享媒体目录\n/share/... (只读)")]
    end

    Infuse --> JFAPI
    Infuse --> PlexAPI
    Infuse --> Stream
    PlexClients --> PlexAPI
    PlexClients --> Stream
    PlexClients -.-> GDM
    WebUI --> AdminAPI
    WebUI --> Stream
    WebUI --> WS

    PlexAPI --> ACL
    JFAPI --> ACL
    AdminAPI --> ACL
    ACL --> DB
    PlexAPI --> Transcode
    Stream --> Transcode
    Stream --> Media
    Transcode --> Media
    Transcode --> Tmp
    Scanner --> Meta
    Scanner --> Probe
    Probe --> Media
    Scanner --> DB
    Probe --> DB
```

---

## 3. 数据库 Schema 升级设计（v1 → v3 平滑迁移）

引入 `schema_migrations(version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL)` 版本表。启动时按序执行幂等迁移，确保已有 `./data/db/qnap-infuse.db` 无损升级、不丢任何数据。

### 3.1 新增表结构

| 表名 | 核心字段 | 用途 |
| :--- | :--- | :--- |
| `schema_migrations` | `version` (PK), `applied_at` | 数据库版本跟踪与自动迁移 |
| `user_library_permissions` | `user_id`, `library_id` (PK: 复合主键) | 普通用户可见媒体库白名单（管理员默认可见全部） |
| `collections` | `id` (PK), `library_id`, `name`, `sort_name`, `overview`, `tmdb_collection_id`, `poster_path`, `is_manual`, `created_at`, `updated_at` | 合集（NFO `<set>` / TMDB 系列自动聚合 + 手动创建） |
| `collection_items` | `collection_id`, `item_id`, `sort_order` (PK: 复合主键) | 合集与条目多对多关联 |
| `playlists` | `id` (PK), `owner_user_id`, `name`, `summary`, `playlist_type`, `is_public`, `created_at`, `updated_at` | 播放列表（私有或公开共享） |
| `playlist_items` | `playlist_id`, `item_id`, `position` (PK: `playlist_id, position`) | 播放列表有序条目 |
| `playback_history` | `id` (PK AUTOINC), `user_id`, `item_id`, `client_name`, `device_name`, `protocol`, `play_method` (`DirectPlay`/`Remux`/`Transcode`), `bytes_sent`, `duration_watched_sec`, `started_at`, `stopped_at` | 播放历史记录与流量/时长统计 |

### 3.2 既有表增量列（`ALTER TABLE ADD COLUMN`）

- **`media_files`**：`duration_ms INTEGER`、`bitrate INTEGER`、`video_codec TEXT`、`audio_codec TEXT`、`width INTEGER`、`height INTEGER`、`chapters_json TEXT NOT NULL DEFAULT '[]'`、`probed_at TEXT`
- **`media_streams`**：`profile TEXT`、`color_transfer TEXT`、`color_primaries TEXT`、`channel_layout TEXT`、`codec_long_name TEXT`
- **`users`**：`allow_transcode INTEGER NOT NULL DEFAULT 1`、`max_bitrate_kbps INTEGER`
- **`access_tokens`**：`protocol TEXT DEFAULT 'jellyfin'`

---

## 4. 六大核心子系统详细设计

### 4.1 多用户与媒体库权限隔离

- **角色模型**：`admin`（全权管理，默认可见全部媒体库）与 `user`（仅可见 `user_library_permissions` 授权的媒体库）。
- **统一 ACL 模块**：新增 `src/auth/acl.rs`，向 Jellyfin / Plex / Admin 三套 API 暴露 `visible_library_ids(user)` 与 `can_access_item(user, item_id)`，杜绝跨协议越权。
- **数据隔离**：播放进度、已看、收藏、Resume/NextUp、私有播放列表全部按 `user_id` 隔离。

### 4.2 合集（Collections）与播放列表（Playlists）

- **自动聚合**：解析 NFO `<set><name>...</name></set>` 与 TMDB `belongs_to_collection`，扫描结束时自动 upsert `collections` / `collection_items`。
- **手动管理**：管理员维护合集，任意登录用户维护自己的播放列表。
- **三协议暴露**：Jellyfin `BoxSet` & `/Playlists`、Plex `/library/sections/{id}/collections` & `/playlists`、Web UI 卡片视图。

### 4.3 `ffprobe` 真实探测与 `ffmpeg` 按需 HLS 转码引擎

- **二进制自动发现优先级**：`QNAP_INFUSE_FFMPEG`/`FFPROBE` → `${QPKG_DIR}/bin/`（`full` 包内置） → 系统 `PATH` → 未找到则自动平滑降级为轻量解析。
- **`ffprobe` 探测队列**（`src/core/probe.rs`）：单并发 `Semaphore::new(1)` 保护 ARM CPU，提取 HDR10/HLG/Dolby Vision、声道布局、语言、默认/强制内封字幕与章节；剧集缺缩略图时按需用 `ffmpeg` 抽帧。
- **`ffmpeg` 按需 HLS 转码会话**（`src/core/transcode.rs`）：
  1. `DirectPlay`：浏览器原生支持容器/编码直接走 `206`；
  2. `Remux`（优先，极低 CPU）：MKV H.264 等仅 `-c:v copy -c:a aac -f hls`；
  3. `Transcode`：HEVC/DV 等按需 `libx264 -preset veryfast -crf 22`；
  - 内封字幕按需提取 WebVTT 至 `data/tmp/transcode/subs/`；
  - 并发上限默认 `2`（2GB ARM NAS 建议 `1`），超过 `180s` 空闲自动 `kill` 子进程并清理分片目录。

### 4.4 原生 Plex API 兼容层与 GDM 局域网发现

- **内容协商**：默认返回 Plex XML；当 `Accept: application/json` 时返回 `{ "MediaContainer": { ... } }`。
- **鉴权（零云端依赖）**：支持 Header/Query `X-Plex-Token`；提供本地 `POST /api/plex/login` 与 Web 后台一键生成 Token。
- **核心路由清单**（`/` 按 `X-Plex-Token` / `Accept: application/xml` 内容协商，不与 Web UI 冲突）：

| 类别 | 路径 | 说明 |
| :--- | :--- | :--- |
| 身份与根 | `GET /identity`、`GET /` | `machineIdentifier`、`claimed=1`、`version` |
| 媒体库 | `GET /library/sections`、`/{id}/all`、`POST/GET /{id}/refresh` | 支持分页 `X-Plex-Container-Start/Size` |
| 详情与树 | `GET /library/metadata/{id}`、`/{id}/children` | Movie/Show/Season/Episode/Collection 与 `Media`/`Part`/`Stream` |
| 首页 Hubs | `GET /hubs/home/continueWatching`、`recentlyAdded`、`onDeck` | 与 Infuse/Web 实时共享 |
| 搜索/合集/列表 | `GET /hubs/search`、`/library/sections/{id}/collections`、`/playlists*` | 全站搜索、合集、播放列表 |
| 文件直连 | `GET/HEAD /library/parts/{part_id}/{any}/file.{ext}` | 复用 `206` Range 引擎并记录 `playback_history` |
| 图片缩放 | `GET /photo/:/transcode?url=...&width=...&height=...` | 本地/缓存图片按需缩放缓存 |
| HLS 转码 | `GET /video/:/transcode/universal/start.m3u8`、`/session/{sid}/base/{file}`、`/stop` | 对接转码管理器 |
| 进度/已看 | `GET /:/timeline`、`/:/scrobble`、`/:/unscrobble` | 跨协议同步 `user_item_data` 与 `playback_history` |
| 会话监控 | `GET /status/sessions`、`/status/sessions/history/all` | 活跃会话与历史统计 |
| 实时推送 | `WS /:/websockets/notifications` | 推送扫描、入库、播放状态变更 |

- **GDM 局域网发现**（`src/core/gdm.rs`）：可选开关（默认关），监听 UDP `32414` 响应 `M-SEARCH`。

### 4.5 类 Plex Web 海报墙、内置播放器与统计仪表盘

保持 `rust-embed` 单二进制零外部前端构建依赖：
1. **海报墙首页**：继续观看（Resume + NextUp）、最新入库、媒体库入口、合集入口。
2. **详情页**：背景大图、海报、简介、演职员、精确轨道徽章（`4K`/`DV`/`HDR10`/`HEVC`/`TrueHD 7.1`）、多版本切换、加入合集/播放列表、标记已看/收藏。
3. **浏览器播放器**：自动切换 `DirectPlay` 与 HLS，支持音轨/WebVTT 字幕/画质切换、10s 进度上报与 Infuse 双向互通。
4. **管理与统计中心**：多用户与 ACL 勾选、活跃会话监控、近 7/30 天播放时长/流量汇总、定时任务管理。

### 4.6 实时目录监听（`notify`）与定时任务调度器

- **目录监听**（`src/core/watcher.rs`）：按媒体库开关控制（默认关保护机械硬盘休眠），30s 防抖合并增量扫描。
- **定时任务**（`src/core/scheduler.rs`）：定时增量扫盘、每 5 分钟回收超时转码会话与临时文件、定期 SQLite `PRAGMA optimize`。

---

具体分阶段开发步骤与验收门禁见 [实施计划](./replica-plan.md)。
