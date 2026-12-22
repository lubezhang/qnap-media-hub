# 单媒体管理全栈迁移设计（Schema v5 + PrePlay）

> **配套文档**：[Craft Anything 逆向分析](./media-analysis.md) · [开发规范](../../dev/dev-guide.md) · [系统架构设计](../../architecture/system-architecture.md)  
> 严格遵守纯 Direct Play 零转码、零云端、零新增 Cargo 依赖、单二进制 Rust 与 `axum 0.8` `{param}` 路由红线。

---

## 1. 数据库 Schema v5（`src/db/migrations.rs`）

- `LATEST_SCHEMA_VERSION` 升至 `5`，幂等兼容 v1–v4 无损升级：
  - `media_items` 增量列：`locked_fields_json`（字段级锁）、`labels_json`（共享/分类标签）、`item_prefs_json`（剧集排序、季显示、条目默认音轨/字幕语言覆盖）。
  - 新表 `user_media_stream_prefs`：记录用户级 `(user_id, file_id)` 默认音轨索引 `audio_stream_index` 与字幕键 `subtitle_stream_key`（`"none" | "int:<idx>" | "ext:<idx>"`）。

---

## 2. 核心层增强

- **`src/core/probe.rs`**：新增纯 Rust `ass_to_webvtt`，剥离 `{\...}` 特效标签并将 `\N`/`\n`/`\h` 转换为 WebVTT 文本。
- **`src/api/stream.rs`**：`stream_subtitle_vtt` 支持 `.vtt`/`.srt`/`.ass`/`.ssa` 无转码直出；新增 `serve_file_download` 输出 `Content-Disposition: attachment`；图片 ETag 引入 `updated_at` 防止换图缓存陈旧。
- **`src/core/scanner.rs`**：新增 `rescan_subtitles_for_file`、`analyze_single_item`、`refresh_single_item`（严格尊重 `locked_fields` 字段锁与 `metadata_locked`）。

---

## 3. 后端接口契约

### 3.1 Admin 单媒体管理（`src/api/admin_media.rs`）
- `GET /api/admin/media/{id}`：统一返回 `item`、`library`、`parent`、`series`、`prev_episode`、`next_episode`、`next_up_episode`、`user_data`、`files`、`collections`、`seasons`、`episodes`、`related`、`play_history`。
- `PUT /api/admin/media/{id}/files/{file_id}/streams`：持久化音轨/字幕偏好，支持 `apply_to_series`。
- 字幕管理：`GET .../subtitles`、`POST .../subtitles/upload`、`POST .../subtitles/rescan`、`PUT/DELETE .../subtitles/{sub_index}`、`GET .../subtitles/{sub_index}/download`。
- 图片管理：`POST /api/admin/media/{id}/artwork/upload`、`DELETE /api/admin/media/{id}/artwork`、`GET /api/admin/media/{id}/artwork/candidates`。
- 条目动作：`POST .../refresh`、`POST .../analyze`、`POST .../split`、`POST .../merge`、`DELETE .../files/{file_id}`、`GET .../files/{file_id}/download`、`POST/DELETE .../watched`（递归）、`POST .../reset-progress`、`GET .../history`、`GET .../xml`、`POST /api/admin/media/batch`。

### 3.2 Plex 原生协议补齐（`src/api/plex/routes.rs`）
- `PUT /library/metadata/{id}/{refresh,analyze,unmatch,split,merge}`、`DELETE /library/metadata/{id}`、`DELETE /library/metadata/{id}/media/{media_id}`。
- `GET /library/metadata/{id}/{related,similar}`、`POST /library/metadata/{id}/{posters,arts}`。
- `PUT /library/parts/{part_id}`（`audioStreamID`/`subtitleStreamID`/`allParts`）、`POST /library/parts/{part_id}/subtitles`、`GET /library/parts/{part_id}/{any}/{filename}?download=1`。
- `<Stream>` 根据 `user_media_stream_prefs` 输出 `selected="1"`。

---

## 4. 前端模块拆解

- `web/js/icons.js`：补充 21 个线性 `24×24` SVG 图标。
- `web/js/media-menu.js`：全局右键/`⋮` 菜单、卡片多选与 Shift 连选、悬浮批量工具栏、5-Tab 编辑元数据（字段锁 + 本地图片上传/候选）、字幕拖拽上传与管理、媒体信息 (Get Info) + 查看 XML、观看记录、删除确认。
- `web/js/media-detail.js`：全页 PrePlay 详情页 `#!/item/{id}`（Movie/Series/Season/Episode 四态视图、面包屑、内联版本/视频/音轨/字幕选择器、演职员横条、章节时间轴、季海报网格、16:9 单集网格/列表切换、上下集切换、相关推荐）。
- `web/js/media.js`、`web/js/player.js`、`web/js/app.js`、`web/style.css`：卡片悬浮操作、未看集数橙色角标、`?genre=` 筛选、ASS/SRT/VTT 字幕自动选中与深色 PrePlay 样式。

---

## 5. 在线字幕搜索扩展（`src/core/subtitles.rs`）

- **纯 Rust 零新增依赖多源并发搜索**：
  - 免 Key 默认启用：**迅雷字幕库**（SHA-1 CID 精确 Hash 匹配）、**射手网**（4×4KB MD5 精确 Hash 匹配）、**SubtitleCat**（关键词 + 详情页直链提取）。
  - 可选增强源（设置 → 元数据代理）：**OpenSubtitles REST API v1**（`opensubtitles_api_key`）、**伪射手 Assrt**（`assrt_token`）。
- **SSRF 安全防护**：候选结果写入内存 `SubtitleSearchCache`（UUID + 30 分钟 TTL），下载接口仅接受 `candidate_id`，禁止前端传入任意 URL；落盘路径经 `canonicalize` 校验位于媒体库根目录内。
- **接口**：`GET /api/admin/media/{id}/files/{file_id}/subtitles/search`、`POST /api/admin/media/{id}/files/{file_id}/subtitles/download-online` 及 Plex 原生 `GET /library/metadata/{id}/subtitles`。
- **交互**：PrePlay 详情页字幕选择器升级为 Plex 原版深色浮层下拉菜单（`关` / 轨道双行列表+橙色 `✓` / `搜索...` / `上传...`），支持 `Escape` 快捷关闭弹窗。

---

## 6. 验证记录

- `cargo check --lib`：通过（0 errors）。
- `node --check web/player.js web/js/*.js`：全部通过（`ALL_JS_OK`）。
- 全量 `cargo test`：单元测试 35/35 通过（含 `ass_to_webvtt`、MD5/SHA1 标准向量、SubtitleCat HTML 解析、语言归一化），`infuse_e2e` 与 `plex_e2e`（2/2）全部通过。
- `cargo build --release`：通过，已重启本机 `./target/release/qnap-infuse --data-dir ./data --port 8620`。
- `ego-browser` 实测验收（均已关闭任务空间）：
  - 海报墙卡片悬浮控件、右键上下文菜单（18 项，`inViewport: true`）、多选栏、PrePlay 详情页、5-Tab 编辑框（14 字段锁）、字幕管理、Get Info 与查看 XML（1511 B）全部通过。
  - 在线字幕搜索实测（《哪吒之魔童降世》）：Plex 风格字幕下拉菜单完整悬浮无裁剪，点击 `搜索...` 并发命中 **18 条候选**（迅雷 10 条 / 射手 3 条 / SubtitleCat 5 条），`Escape` 可正常关闭弹窗。
