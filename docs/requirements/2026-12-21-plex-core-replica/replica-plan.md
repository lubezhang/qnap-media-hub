# QnapInfuse v1.0 分阶段实施计划

> **配套文档**：[实施计划](./replica-plan.md) · [设计方案](./replica-design.md) · [QPKG 打包与发布](../../architecture/qpkg-release.md) · [开发规范](../../dev/dev-guide.md)  
> **执行原则**：按 Phase 1 → Phase 5 顺序逐批推进；每个 Phase 完成后必须通过 `cargo test` + `cargo build --release` + 对应实测验收，再进入下一阶段。

---

## 总览表

| 阶段 | 状态 | 核心交付物 | 关键文件 |
| :--- | :---: | :--- | :--- |
| **Phase 1：数据模型、权限、合集与调度** | `done` | Schema v1→v3 自动迁移、多用户 ACL、合集/播放列表、`notify` 监听、定时调度 | `src/db/migrations.rs`、`src/auth/acl.rs`、`src/core/watcher.rs`、`src/core/scheduler.rs` |
| **Phase 2：可选 `ffprobe` 探测与纯 Rust WebVTT** | `done` | 单并发 `ffprobe` 探测、纯 Rust `.srt`→`.vtt` 转换、无二进制平滑降级（按用户要求移除转码） | `src/core/probe.rs`、`src/api/stream.rs` |
| **Phase 3：原生 Plex API + WS + GDM** | `done` | Plex XML/JSON 双格式协商、核心路由、WebSocket 通知、可选 GDM `32414`、`/video/:/transcode/*` 返回 `501` | `src/api/plex/mod.rs`、`src/api/plex/xml.rs`、`src/api/plex/routes.rs`、`src/core/events.rs`、`src/core/gdm.rs` |
| **Phase 4：类 Plex Web 海报墙与直连播放器** | `done` | 海报墙首页、详情页（轨道徽章/复制直连 URL）、纯直连 HTML5 播放器、用户/ACL/统计 UI | `web/index.html`、`web/style.css`、`web/app.js`、`web/player.js` |
| **Phase 5：纯轻量 QPKG 打包与总验收** | `done` | 纯轻量单二进制打包（v1.0.0，取消 `full` 转码档位）、全量回归与文档定稿 | `Cargo.toml`、`qpkg/qpkg.cfg`、`qpkg/shared/QnapInfuse.sh`、`tests/plex_e2e.rs` |

---

## Phase 1：数据模型、权限、合集与调度

- **任务清单**：
  1. 新建 `src/db/migrations.rs`，引入 `schema_migrations` 表，实现 v1 → v2（多用户 ACL、合集、播放列表、播放历史）与 v2 → v3（`media_files`/`media_streams`/`users`/`access_tokens` 增量列）幂等迁移；
  2. 新建 `src/auth/acl.rs`，封装 `visible_library_ids` 与 `can_access_item`，并接入 `src/api/jellyfin.rs` 与 `src/api/admin.rs`；
  3. 扩展 `src/core/nfo.rs`（解析 `<set>`）、`src/core/tmdb.rs`（解析 `belongs_to_collection`）、`src/core/scanner.rs`（自动聚合合集）；
  4. 在 `src/api/jellyfin.rs` 暴露 `BoxSet` 合集与 `/Playlists` 基础读写，在 `src/api/admin.rs` 增加用户管理、ACL、合集、播放列表 CRUD；
  5. 新建 `src/core/watcher.rs`（`notify` 按库开关 + 30s 防抖）与 `src/core/scheduler.rs`（定时扫盘、临时目录清理、`PRAGMA optimize`）。
- **验收标准**：
  - 旧版 `./data/db/qnap-infuse.db` 启动时无损迁移且原数据 100% 保留；
  - 单元测试/E2E 验证普通用户无法访问未授权媒体库条目（返回 `403`/`404`）；
  - NFO `<set>` 自动生成合集、播放列表增删改查正常。

---

## Phase 2：`ffprobe` 真实探测与 `ffmpeg` 按需 HLS 转码

- **任务清单**：
  1. 新建 `src/core/probe.rs`：实现二进制自动发现、`Semaphore::new(1)` 探测队列、HDR10/HLG/Dolby Vision/声道/内封字幕/章节解析、关键帧缩略图截取及无二进制平滑降级；
  2. 新建 `src/core/transcode.rs`：实现 `DirectPlay` / `Remux` / `Transcode` 三档决策、HLS 会话管理、内封字幕 WebVTT 提取、并发上限控制、180s 空闲超时与退出清理；
  3. 接入 `src/api/stream.rs`，提供 HLS `.m3u8`/`.ts` 与 `.vtt` 输出并记录字节发送量至 `playback_history`。
- **验收标准**：
  - 使用本机 `ffmpeg`/`ffprobe 8.0` 探测真实多轨道/HDR 测试视频并写入 DB；
  - 生成合法 `.m3u8` + `.ts` 分片并提取 `.vtt` 字幕，停止会话后临时目录被清理；
  - 无 `ffmpeg` 环境下平滑回落至轻量模式，Infuse `206` 直连零影响。

---

## Phase 3：原生 Plex API + WebSocket + GDM

- **任务清单**：
  1. 新建 `src/api/plex/xml.rs` 与 `src/api/plex/mod.rs`，实现 `MediaContainer` XML/JSON 双格式内容协商与 `X-Plex-Token` 鉴权；
  2. 新建 `src/api/plex/routes.rs`，实现 `/identity`、`/` 内容协商、`/library/*`、`/hubs/*`、`/playlists*`、`/library/parts/{id}/{any}/file.{ext}`、`/photo/:/transcode`、`/video/:/transcode/universal/*`、`/:/timeline`、`/:/scrobble`、`/status/sessions`；
  3. 新建 `src/core/events.rs`（`WS /:/websockets/notifications` 实时事件广播）与 `src/core/gdm.rs`（可选 UDP `32414` 广播发现）。
- **验收标准**：
  - 集成测试同时验证 XML 与 JSON 响应格式合规；
  - **跨协议互通断言**：通过 Plex `/:/timeline` 上报进度后，Infuse Jellyfin `Resume` 接口立即返回同一断点。

---

## Phase 4：类 Plex Web 海报墙与内置播放器

- **任务清单**：
  1. 升级 `web/index.html`、`web/style.css`、`web/app.js`，增加海报墙首页、详情页（背景图 + 精确轨道徽章 + 多版本 + 合集/播放列表操作）；
  2. 新建 `web/player.js`，实现浏览器内 `DirectPlay` / HLS 播放、音轨/字幕/画质切换与 10s 断点同步；
  3. 增加多用户/ACL 管理、活跃会话监控、播放历史与近 7/30 天时长/流量统计面板、定时任务面板。
- **验收标准**：
  - 浏览器流畅浏览海报墙、播放视频、切换中文字幕与画质；
  - 网页播放进度与 Infuse 双向实时同步。

---

## Phase 5：双档位 QPKG 打包与总验收

- **任务清单**：
  1. 改造 `scripts/Dockerfile.build` 与 `scripts/build-qpkg.sh` 支持 `lite` 与 `full`（集成静态 ARM64 `ffmpeg`/`ffprobe` 至 `qpkg/arm_64/bin/`）；
  2. 升级 `qpkg/shared/QnapInfuse.sh`（导出 `PATH`、`QNAP_INFUSE_TRANSCODE_DIR`、停机清理转码目录与子进程）；
  3. 更新 `CHANGELOG.md`、`README.md` 与 `docs/architecture/qpkg-release.md`，执行全量 E2E 回归与双档位打包校验。
- **验收标准**：
  - `cargo test`、`sh -n`、双档位 `./scripts/build-qpkg.sh lite|full` 全部通过；
  - 包体与常驻内存符合预期（`lite` ~8–10 MB，`full` ~28–35 MB）。
