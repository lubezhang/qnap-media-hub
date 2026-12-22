# Plex 1.43.5 视频刮削逻辑静态提取与集成分析

> **来源样本**：`PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg`（只读静态分析，解包产物仅置于会话临时目录，未执行任何目标二进制，未在工作区遗留解包文件）。  
> **配套文档**：[系统架构设计](../../architecture/system-architecture.md) · [开发规范与作业指南](../../dev/dev-guide.md) · [Plex QPKG 静态分析](../2026-12-20-plex-qpkg-study/qpkg-analysis.md) · [v1.0 影音核心增强版设计](../2026-12-21-plex-core-replica/replica-design.md)

---

## 1. 样本双轨刮削架构总览

Plex ARM64 `1.43.5.11079` 同时存在两套视频刮削体系：

1. **Legacy Python 体系**（`Resources/Plug-ins-b3b13e506/`）
   - 扫描器：`Scanners.bundle`（`VideoFiles.py`、`Filter.py`、`Stack.py`、`Plex Movie Scanner.py`、`Plex Series Scanner.py`）。
   - 代理插件：`TheMovieDB.bundle`、`LocalMedia.bundle`、`PlexMovie.bundle`、`TheTVDBv4.bundle`、`Fanart-TV.bundle`、`PersonalMedia.bundle`。
   - 组合器 XML（`Resources/*-combiner-*.xml`）：
     - `themoviedb-combiner-movies.xml`：`localmedia` → `themoviedb`
     - `imdb-combiner-movies.xml`：`localmedia` → `imdb`
     - `thetvdb-combiner-shows.xml`：`localmedia` → `thetvdb` → `plexthememusic`
     - `localmedia-combiner-{movies,shows}.xml`：`localmedia`
     - `none-combiner-{movies,shows}.xml`：`none` → `localmedia`
2. **Native C++ 体系**（Plex 1.43.5 默认启用，内置于 `Plex Media Server` / `Plex Media Scanner`；`Scanners.bundle` 下的 `Plex Movie.py` 与 `Plex TV Series.py` 均为 `# Stub for Native Scanner.`）
   - 内置代理标识：`tv.plex.agents.movie`、`tv.plex.agents.series`、`tv.plex.agents.nfo.movie`、`tv.plex.agents.nfo.series`、`tv.plex.agents.localmedia`、`tv.plex.agents.nfo.music`。
   - 云端元数据端点：`https://mp.plex.tv/providers/universal/library/matches`、`https://metadata.provider.plex.tv`。
   - 原生扩展能力：内联 ID / `{edition-...}` 标签、`.plexmatch` 提示文件、动漫 OP/ED 识别、`hi`/`sdh` 字幕标记、`showOrdering`（`tmdbAiring` / `tvdbAiring` / `tvdbDvd` / `tvdbAbsolute`）、`clearlogo` / `squareart`。

> **QnapInfuse 集成原则**：仅提取纯规则、解析、本地 NFO/图片发现、外部 ID 级联与 TMDB 评分算法，**零云端私有接口依赖、零转码、零新增 Crate、零数据库 Schema 变更**。

---

## 2. 已提取的核心刮削规则

### 2.1 文件过滤与 `.plexignore`
- **视频扩展名**：扩展至 46+ 种常见容器格式（刻意排除 `.bup` 等 DVD 备份索引文件）。
- **字幕扩展名**：支持 `.srt` / `.ass` / `.ssa` / `.vtt` 等，并识别 `.sdh` / `.hi` 听障字幕标签。
- **忽略目录**：保留 QNAP 系统噪音目录（`.@__thumb`、`@Recycle`、`#recycle`、`@Recently-Snapshot`）并合入 Plex 扩展/临时目录（extras、unpack、failed、itlp、photoslibrary 等）。
- **垃圾文件过滤**：排除 0 字节文件、小于 `300 MB` 的 `sample` 样本文件以及 8 类衍生花絮后缀（如 `-trailer`、`-featurette`、`-behindthescenes`、`-deleted`、`-interview`、`-scene`、`-short`、`-other`）。
- **`.plexignore` 引擎**：支持空行、`#` 注释、`\#` 字面量转义、无 `/` 的大小写不敏感文件名 glob、含 `/` 且非绝对路径的相对路径/祖先目录 glob，并合并库根目录与子目录规则。

### 2.2 命名清洗、混淆反转与内联提示
- **混淆反转检测**：当分词命中反向技术词集合（如反转后的 `p0801`、`yarrulb` 等）时自动整段反转还原。
- **`CleanName` 反向垃圾位图**：剥离括号/`[...]`/`.dvdmedia`/音频规格，以 `*yearBreak*` 定位年份；采用反向垃圾位图跳过尾部压制组/分辨率/编码/来源词，同时保护正片词汇（如 `Internal Affairs` 不被误切为 `Internal`），遇到连续 2 个坏词或 `web`+`dl` 组合截断。
- **内联 ID 与版本标签**：
  - 支持 `{imdb-tt1234567}`、`{tmdb-27205}`、`{tvdb-81189}`（以及 `[...]` 等价写法）提取外部 ID；
  - 支持 `{edition-Director's Cut}` / `[edition-...]` 提取版本标签。
- **电影堆叠（Stacking）**：识别 `CD` / `Part` / `Disc` 等分盘后缀生成 `stack_base` 合并分组键，同时保护 `Vol` / `Volume` 系列续集不被误合并。
- **剧集 / 日期剧 / 动漫识别**：
  - 常规：`S01E02`、`S01-E02`、`1x02`、中文集数、`01 of 08`、`ep234`、行首集号；
  - 特典与动漫：`SP01`、`OP`/`ED` 主题曲片段；
  - 日期剧：`YYYY-MM-DD`、`MM-DD-YYYY` 提取 `air_date` 并按播出日期匹配；
  - 电影库防护：`looks_like_episode_filename` 自动跳过误入电影库的剧集文件。

### 2.3 `.plexmatch` 提示文件与优先级
- 支持元数据提示：`title`、`year`、`imdbid`、`tmdbid`、`tvdbid`、`season`。
- 支持逐集映射：`s01e02: custom.mkv`、`e03: file.mkv`、`sp01: ova.mkv`、`ep: 03: file.mkv`。
- 从父目录到子目录按序合并（子目录覆盖父目录）。
- **字段优先级**：`.plexmatch` > 本地 NFO > 文件/目录内联标签 `{tmdb-}/{imdb-}/{tvdb-}` > 文件名/目录名解析结果（单电影目录下允许目录名覆盖无语义文件名，跳过 `Plex Versions`）。

### 2.4 本地 NFO 与本地图片发现
- **NFO 解析增强**：补齐 `tagline`、`mpaa`、`tvdb_id`、`tmdb_collection_id`、`<ratings><rating><value>`、`<writer>`/`<credits>`、`<producer>`。
- **纯文本 Scene NFO 兜底**：使用 `\b(tt[0-9]{7,10})\b` 从非 XML 场景 NFO 中提取 IMDb ID。
- **查找范围**：`find_movie_nfo` 增加同目录单 NFO 兜底；新增 `find_season_nfo` 支持 `season.nfo` / `seasonXX.nfo`。
- **图片发现**：扩展支持 `show`、`default`、`art`、`background`、`clearlogo`、`.tbn`、`-1` 等命名，并新增 `discover_season_images_with_dir`。

### 2.5 TMDB 级联、打分公式与图片优选
- **外部 ID 级联**：`tmdb_id` 直取 → `imdb_id` / `tvdb_id` 走 `/find/{id}` 反查 → 片名+年份搜索打分。
- **搜索打分（对齐 `TheMovieDB.bundle`）**：
  - 电影：按 `popularity` 降序排列后，以 `90 - min(dist(title), dist(orig_title)) - 5 * rank` 为基础分；年份差 `<= 1` 加 `10` 分，否则 `-5 * |diff|`；丢弃 `<= 0` 分候选。
  - 剧集：先剥离 `(US)` / `(UK)` 等地区后缀；`90 - min(dist(name), dist(orig_name))`，有首播年份 `+5` 否则 `-5`，年份完全一致 `+10` 否则 `-5 * |diff|`；丢弃 `<= 0` 分候选。
- **图片质量优选**：综合分 `0.3 * vote_average + 0.7 * vote_count`；背景图无语言（`iso_639_1 == null`）额外 `+2.0`，海报匹配目标语言 `+1.0`，异语言 `-1.0`。
- **季与分集在线刮削**：扫描期复用 `season_cache`，拉取 `/tv/{id}/season/{n}`（缺失中文简介/标题时自动回退补拉 `en-US`），支持常规按 `episode_number` 与日期剧按 `air_date` 匹配，并缓存季海报与单集剧照；`rating` 仅在 `vote_count > 3` 时采纳，`belongs_to_collection` 剥离 `" Collection"` 后缀，`production_companies` 按 `id` 升序排列，演职员覆盖 `Director`/`Writer`/`Screenplay`/`Author`/`Producer`。

---

## 3. 在 QnapInfuse 中的模块映射

| Plex 刮削能力 | QnapInfuse 对应实现 | 说明 |
| :--- | :--- | :--- |
| `.plexignore` 规则引擎 | `src/core/plexignore.rs` | `PlexIgnoreRules::load_for_dir` |
| `.plexmatch` 提示与逐集映射 | `src/core/plexmatch.rs` | `PlexMatchHints::load_merged` |
| 过滤 / `CleanName` / 内联 ID / 堆叠 / 剧集与日期正则 | `src/core/parser.rs` | 纯 Rust 零新依赖实现 |
| NFO 扩展、Scene NFO IMDb 兜底、`season.nfo` 与图片发现 | `src/core/nfo.rs` | 本地优先，兼容 Kodi/Emby/Plex |
| Levenshtein 打分、`/find` 级联、图片优选、季/集刮削 | `src/core/tmdb.rs` | 支持 `tmdb_api_base` / `tmdb_image_base` 注入 |
| 扫描流水线编排与 `rematch` 季集联动刷新 | `src/core/scanner.rs` | 含 `season_cache` 与电影库误放剧集防护 |
| Fix Match 候选搜索接口 | `src/api/admin.rs` / `src/lib.rs` | `GET /api/admin/tmdb/search`（管理员权限，Top 10） |
| Web Fix Match 匹配修正弹窗 | `web/index.html` / `web/style.css` / `web/app.js` | 搜索候选展示评分/海报/简介并一键绑定，保留手动 ID |
| 本地 Mock TMDB 端到端测试 | `tests/scraper_e2e.rs` | 零外部网络依赖，全链路断言 |

---

## 4. 未引入项与原因

- **Plex 云端私有端点**（`mp.plex.tv`、`metadata.provider.plex.tv`）：依赖 Plex 官方账号与私有签名，不符合零云端自托管定位。
- **第三方扩展代理**（`Fanart-TV.bundle`、`HTbackdrops.bundle`、`MoviePosterDB.bundle`）：后续可按需以插件化方式接入，当前以本地 NFO + TMDB 闭环为主。
- **转码 / 缩略图预处理**：继续严守纯 Direct Play 零转码架构。
