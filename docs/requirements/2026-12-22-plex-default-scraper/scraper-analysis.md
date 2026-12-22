# Plex 1.43.5 默认刮削服务静态逆向分析

> 本文基于对 `PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg` 中 `Plex Media Server` 与 `Plex Media Scanner` 两个 ARM64 ELF64 二进制的**纯只读静态分析**（Craft Anything v0.7.0 Deep mode）整理而成，未执行任何目标二进制，也不在工作区遗留任何解包文件。
>
> 相关文档：[迁移设计与实施说明](./scraper-design.md) · [前期刮削器调研](../2026-12-21-plex-scraper-study/scraper-analysis.md) · [系统架构设计](../../architecture/system-architecture.md)

## 1. 分析范围与约束

- **分析对象**：
  - `Plex Media Server`（原生代理注册、HTTP 协议栈、元数据提供端调用、鉴权与偏好项管理）
  - `Plex Media Scanner`（命令行/离线扫描侧的原生代理标识与复用边界）
- **合规边界**：
  - 全程只读静态分析，严禁运行 QPKG 内二进制或脚本。
  - 所有解包临时文件仅置于会话隔离的 `scratch/` 目录，绝不进入仓库工作区。
  - 严禁调用或复刻 Plex 官方内部私有密钥端点（见第 6 节）。

## 2. 核心发现汇总（Craft Anything Findings）

| 编号 | 置信度 | 结论摘要 | 关键证据 ID |
| --- | --- | --- | --- |
| `fnd_1` | Observed | 默认原生代理在 Server 与 Scanner 两侧保持统一标识符，并对接 `tv.plex.provider.metadata`。 | `ev_1eab04f128797b661f3ef7132aab743d57395820343c6d894dc9825e4ec3da30`, `ev_af51ad34b83e0b15eb07125d1a307e12ea3a9bb9b1a16dc4669f0b1ea02052fa` |
| `fnd_2` | Derived | `tv.plex.provider.metadata` 采用自描述 `MediaProvider` 协议，经 `?includePreferences=1` 动态发现 `match` / `metadata` feature path。 | `ev_2814a996898ed57ffdb90dd5835b175f9101cd5f8574d839526f1d2276bb187c`, `ev_5746d6a9592f5b0a57964b4abd3931abc8fe1d2706815834c4a78e85f16845bf`, `ev_db5663df72079eeb66e5e5dab433b4ee45b37684e46cd1fbb6d84f6568c8e9f7`, `ev_cf2acc7cf5e3645a27c1472e9371d676558dc500226bcefaeee9974d74f1656a`, `ev_4cfa51f0591fe680195f9d19b39d7643e5805651463b72ad30f4d58a695c8237` |
| `fnd_3` | Derived | Match 通过 JSON POST 调用（`sub_9849bc` / `sub_9b544c` → `sub_e1905c`），详情刷新通过 GET 调用（`sub_9856f4` / `sub_9b6358`）。 | `ev_873c08da6cc6e56bd59ac88eefcb62b6f30fd73dc60af76db62b52cb535c056e`, `ev_80123bcc7d5b825233f3b203e51540759fd2ffb8f8f903341d743334b5e51826`, `ev_b667f4cc7ec6304f1227b0d662aac47e7ff142a9f6a5b34ed3d16f8ef38ab125`, `ev_e92c1cfb66e39b45ec497194682be7204245e8d7c2ea12610e7a0cc9ab11673b`, `ev_2651490c84240d8f050f80281f2e805984b869cd963663d1918ee854d3d4bc4b`, `ev_411ce749e3e1450e5e12560c192f230883e41b1e28917422d044deb0bd7d099b` |
| `fnd_4` | Observed | 默认电影/剧集代理暴露完整偏好模型（排序、原始片名、本地化海报、评分来源、自动合集阈值等）。 | `ev_e2523a6d7d63e1da9fd3341567960e9486991e726c2717b5e90225dfe0ae29d2`, `ev_7be3952b2035e54f6ad25c27a214b5d5886cabd92f97f4a38d3b850b5519d516`, `ev_bb63af6d8d7f0f4d2575dba155f8f2ea10c16600573ea91f9e94ac06a864d109`, `ev_88b4037c6bb3f080c41bc48ac70844a7f07abbb0b7f4664d025863eaf08b6a3e`, `ev_3236ccc41e99bc8c37f219e4b42ea22e75fec65c468ce60b4b653986c0cbfbb9` |
| `fnd_5` | Observed | 鉴权与合规边界：未登录分支存在 `meta.plex.tv/{metadata,tmdb}/key` 响应体字节反转取钥逻辑，迁移必须严禁复刻。 | `ev_67ac52ab6f606c10202e0ea23b764b5c1a3eac36dc58849673a4e9080478149c`, `ev_1bb6bdd41591de233e4fab7014dbce7c947350b37db2efe62dd5c60166ee8adb`, `ev_b3706ce98c3a125dee141b88bdc565cacfe66e7da7727f7fd3cde6bd415a873c`, `ev_bc9bc1ee221155b9782343a995b37f0d196910c936c2f22589d6298e07035c6f` |

## 3. 原生代理注册体系（`fnd_1`）

在 `Plex Media Server`（`sub_97da30`）与 `Plex Media Scanner` 中，默认刮削由内置 C++ 原生代理承担，不再依赖旧版 Python Bundle：

- `tv.plex.agents.movie`：Plex Movie 默认电影代理（后端 `tv.plex.provider.metadata`）。
- `tv.plex.agents.series`：Plex Series 默认剧集代理（后端 `tv.plex.provider.metadata`）。
- `tv.plex.agents.music`：音乐默认代理（不在 QnapInfuse 视频范畴内）。
- `tv.plex.agents.localmedia`：仅读取本地媒体附属资源（`.nfo`、海报、背景图、字幕等）。
- `tv.plex.agents.none`：Personal Media / 仅文件名模式，不发在线刮削请求。
- `tv.plex.agents.nfo.{movie,series,music}`：NFO 元数据读取代理。
- `tv.plex.agents.custom.`：自定义元数据提供端前缀（配合 `customAgentProviderUrl` 使用）。

## 4. 自描述 `MediaProvider` 协议与请求流程（`fnd_2`、`fnd_3`）

### 4.1 提供端发现（Discovery）

```text
GET <MetadataProviderUrl>?includePreferences=1
Accept: application/json
X-Plex-Client-Identifier: <machine_id>
X-Plex-Token: <user_token>
X-Plex-Provider-Version: 5.1
```

客户端解析响应体中 `MediaProvider.Feature[]`，按 `type` 提取实际端点路径：

- `type = "match"` → 动态匹配接口路径（默认 `/library/metadata/matches`）。
- `type = "metadata"` → 动态详情接口路径（默认 `/library/metadata`）。
- 其他可扩展特性（如 `related`、`search`）按需解析。

### 4.2 Match 搜索匹配（JSON POST）

- 电影匹配（`sub_9849bc`）：`type = 1`。
- 剧集匹配（`sub_9b544c`）：`type = 2`（Show）/ `3`（Season）/ `4`（Episode）。
- 通过 `sub_e1905c` 向 `match` feature path 发送 JSON POST，同时附加全局头（`sub_104cd44`）与本次上下文头：
  - `Accept: application/json`
  - `Content-Type: application/json`
  - `X-Plex-Client-Identifier`
  - `X-Plex-Token`（配置时携带）
  - `X-Plex-Provider-Version: 5.1`
  - `X-Plex-Language`
  - `X-Plex-Country`
  - `X-Plex-Text-Format: markdown`

请求体携带片名、年份、外部 GUID 提示（如 `imdb://` / `tmdb://`）、文件名与 `openSubtitlesHash`、手动匹配标识以及成人内容开关等字段。

### 4.3 Metadata 详情刷新（GET）

- **电影详情（`sub_9856f4`）**：
  - `GET <metadata_path>/<ratingKey>?updating=1&includeReviews=1`
  - 当关闭自动合集时追加 `excludeElements=Collection`。
  - 支持附加 `/extras` 检索花絮信息。
- **剧集详情（`sub_9b6358`）**：
  - `GET <metadata_path>/<ratingKey>?updating=1&includeChildren=1&episodeOrder=<showOrdering>`
  - 季与分集经 `<metadata_path>/<ratingKey>/children?episodeOrder=<showOrdering>` 逐级展开。

### 4.4 响应数据结构要点

- 外部标识：`guid`（如 `plex://movie/<ratingKey>`）及 `Guid[]` 数组（`imdb://tt...`、`tmdb://...`）。
- 多源评分：`audienceRating` 与 `Rating[]`（通过 `image` 前缀区分 `imdb://`、`rottentomatoes://`、`themoviedb://` 与 `critic`/`audience` 类型）。
- 图片集合：`Image[]` 含 `type`（`coverPoster`、`background`、`clearLogo`）与可选 `language` 字段，支持按偏好优先挑选本地化图像。
- 演职员与分类：`Genre[]`、`Studio[]`、`Director[]`、`Writer[]`、`Role[]`（含 `thumb` 头像）、`Collection[]`。

## 5. 默认代理偏好项模型（`fnd_4`）

逆向确认的核心偏好键包括：

| 偏好键 | 含义与取值 |
| --- | --- |
| `showOrdering` | 剧集排序：`tmdbAiring`、`tvdbAiring`、`tvdbDvd`、`tvdbAbsolute` |
| `useOriginalTitle` / `originalTitles` | 优先使用原语种标题 |
| `localizedArtwork` | 优先挑选匹配当前语言的海报/背景图 |
| `useLocalAssets` | 优先读取本地 NFO 与海报/背景图 |
| `useSeasonTitles` | 是否采用远端季标题 |
| `includeAdultContent` | 匹配搜索是否包含成人内容 |
| `autoCollectionThreshold` | 自动创建合集的最小条目数阈值 |
| `ratingsSource` | 评分来源偏好（`auto`、`imdb`、`rottentomatoes`、`tmdb`） |
| `country` | 区域与分级国家代码（`X-Plex-Country`，如 `CN`/`US`/`JP`） |
| `languageOverride` | 单条目级别语言覆盖 |
| `customAgentProviderUrl` | 自定义元数据提供端地址 |

## 6. 鉴权机制与合规红线（`fnd_5`）

静态分析确认 `Plex Media Server` 存在两条鉴权路径：

1. **已登录路径（合规，采用）**：使用用户自身合法的 `X-Plex-Token` 请求 `https://metadata.provider.plex.tv`，或指向用户自建的兼容 `MediaProvider` 提供端 URL。
2. **未登录私有取钥路径（严禁复刻）**：
   - `sub_e2b274` 请求 `https://meta.plex.tv/metadata/key`；
   - `sub_118293c` 请求 `https://meta.plex.tv/tmdb/key`；
   - `sub_8ff810` 将响应体按字节反转作为内部密钥使用。

**QnapInfuse 迁移红线**：严禁调用上述 `meta.plex.tv/*/key` 端点，严禁伪造客户端身份或提取任何 Plex 官方私有密钥。未配置自有 `X-Plex-Token` 且未使用自定义兼容提供端时，系统自动平滑回退到现有「自建代签代理 → TMDB API v3 → 公共免 Key 聚合源」链路。
