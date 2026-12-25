# Plex 海报与背景图功能迁移分析（Craft Anything 证据版）

> **配套文档**：[单媒体管理分析](../2026-12-22-single-media-mgmt/media-analysis.md) · [Plex 默认刮削设计](../2026-12-22-plex-default-scraper/scraper-design.md) · [系统架构设计](../../architecture/system-architecture.md)  
> 本文基于 **Craft Anything v0.7.0（Deep mode）** 对 `PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg`（`Plex Media Server` + 内嵌 `WebClient v4.162.1`）的纯静态只读分析编写，不运行目标二进制，不向工作区遗留任何解包文件。

---

## 1. 核心静态证据总表

| 编号 | 模块 / 函数 | 关键观察结论 | 证据等级 | Evidence ID |
| :--- | :--- | :--- | :---: | :--- |
| **F1** | `sub_ace110`（路由注册） | 在 `/library/metadata/{id}` 下注册完整艺术图 REST 路由：`/:assetType(thumb\|art\|clearLogo\|squareArt\|banner\|poster\|theme)`、`/:artType(thumbs\|arts\|clearLogos\|squareArts\|banners\|posters\|themes)` 与 `/:element(...)` | `observed` | `ev_60b69a4cb7490e98b6dbfe8be9a2101a7cee3c33557d88120a181468d998c488`、`ev_652ebfc7125fe3603ae777f61b23fc73cb98c630d761d01ca5254cf3d1cb9603` |
| **F2** | `sub_adbd4c`（候选列表） | `GET /:artType` 按类型聚合候选图（`thumbs`/`arts`/`posters`/`clearLogos`/`squareArts`/`banners`/`themes`），返回 `Photo[]`（含 `key`、`ratingKey`、`thumb`、`selected`） | `observed` | `ev_c0d7a2eec1a2933306451d35cacfaa48b0222ec8d9d3c4eeecb3623277fb3b13` |
| **F3** | `sub_addb44`（上传/下载） | `POST /:artType` 支持原始二进制多文件上传与 `?url=` 下载、图片格式识别、SHA 哈希去重持久化至 `Uploads` 目录 | `observed` | `ev_e268abe3d935ac39a89414e6ba7c6d1f57322b6faabe9930a18c41883352a41e` |
| **F4** | `sub_ada268`（删除/清除） | `DELETE /:assetType` 清除或取消选中当前艺术图 | `observed` | `ev_916735c807877dd7113ed734d8d549c42a509a02413e39ac060686e3c9512209` |
| **F5** | `sub_96ec1c`（全量候选拉取） | 向元数据提供端请求 `/library/metadata/{ratingKey}/images`（携带 `X-Plex-Language` 与 `X-Plex-Country`），而非仅依赖详情接口的 1–2 张摘要 `Image[]` | `observed` | `ev_445208cb4fe7b5bf1d3b616d190a8af60ac7ff85ca96be525a0c01c55bdfa51c`、`ev_5621298d1c5caf1dd509389fefb04668cac8756c9e1b699c84091ef382df865c` |
| **F6** | `WebClient v4.162.1`（模块 `2562`/`78472`/`26803`） | 三合一斜纹上传条（多选文件 + 整区拖放 + 内联 URL 输入 + 进度/成功/失败四态）；统一大图候选网格（海报 `150px` 2:3、背景图 `240px` 16:9）；右上角金色三角勾选角标；支持取消选中与字段锁定 | `observed` | `main-8792-*.js` / `main-8792-*.css` 静态提取 |
| **F7** | `MetadataItemResponseObject`（`sub_e098cc` / `sub_f0fd8c` / `sub_e0ce2c` / `sub_e146e8` / `sub_e147dc` / `sub_e18130`） | 详情响应除默认摘要 `Image[]`（`type`/`url`/`alt`/`width`/`height`）外，全量候选图承载于 `Thumb[]`（`ThumbSchema`: `key`/`previewKey`/`source`/`width`/`height`/`type`）、`Art[]`（`ArtSchema`）、`OriginalImage[]`；`MetadataItemImagesResponse` 容器含 `Image`、`identifier`、`size` | `observed` | `ev_e5eab9a72007dacccf3779f21bc882078a4a28a05d5b9ff615c5b9967c2b7820`、`ev_f087a07a16cc4302eeef220dffa1d8bbae59026699fe4fa5f148c8816ca856dd`、`ev_0ff9eefbff68370ee75c2fb374fe11d7e53d71702924970775c432cd0d0e8248`、`ev_327cafe48cd6086bdb0a39413b23e7bda426debdd599ffdd752053e9d351f4fb`、`ev_720a044eda01540e931df95af64eeaecb97b497f7ec6f73979e80e601c8b1` |

---

## 2. QnapMediaHub 迁移对照矩阵

| 能力维度 | 迁移前现状 | 迁移后实现 |
| :--- | :--- | :--- |
| **Plex 全量候选图** | 仅读取 `/library/metadata/{key}` 摘要 `Image[]`，常只有 1–2 张 | 合并 `{meta_base}/{key}?updating=1`（含 `Thumb[]`/`Art[]`/`OriginalImage[]`）与 `{meta_base}/{key}/images`（透传 `X-Plex-Language`/`X-Plex-Country`，最多 100 张、非英文不足时补拉 `en-US`、`previewKey`/`source`/`width×height` 无损去重合并），前端「刷新」透传 `?refresh=1` 绕过缓存 |
| **本地侧载图** | 未展示本地目录已有 `poster.*` / `fanart.*` | 自动扫描媒体目录常见侧载图，按 `local://{kind}/{idx}` 只读提供预览与切换 |
| **自定义上传历史库** | 覆盖单一 `-custom.{ext}` 文件，无法保留多图 | 按 SHA-256 去重持久存至 `${DATA_DIR}/images/uploads/{item_id}/{kind}/`，支持多图切换与单独删除 |
| **锁定粒度** | 上传/URL 应用强行置 `metadata_locked = 1` | 改为字段级锁定 `locked_fields`（`poster` / `backdrop`），清除支持 `?unlock=1` 同步解锁 |
| **Plex 原生 REST** | 仅 `POST/PUT /posters`、`POST/PUT /arts` | 补齐 `GET /posters`、`GET /arts`、`PUT/DELETE /poster`、`PUT/DELETE /art` |
| **UI 布局与交互** | 顶部预览与网格重复、无拖放/多图/灯箱、`<label class="btn">` 堆叠 | 工具栏（筛选/锁定/刷新/清除）+ Plex 三合一拖放上传条（4 态反馈）+ 宽敞大图网格 + 右上角金标角标 + 全屏灯箱预览 |
