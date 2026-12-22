# 单媒体管理功能逆向分析（Craft Anything 证据版）

> **配套文档**：[单媒体管理迁移设计](./media-design.md) · [管理后台复刻设计](../2026-12-22-plex-admin-replica/replica-design.md) · [系统架构设计](../../architecture/system-architecture.md)  
> 本文基于 **Craft Anything v0.7.0（Deep mode）** 对 `PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg`（SHA-256：`34e5f14214e58ace38daffca082c8beb8f9aad2c717c77c977cd418174361fd6`）的纯静态只读分析编写，不运行目标二进制，不向工作区遗留任何解包文件。

---

## 1. 分析目标与核心证据

| 编号 | 对象 | 关键结论 | 证据等级 | Evidence ID |
| :--- | :--- | :--- | :---: | :--- |
| **F1** | `WebClient.bundle/Contents/Resources` | 内嵌 Plex Web `v4.162.1`（`306` 个文件、`208` 个 JS chunk、`43` 个语言包含 `zh.json` `2,913` 条文案）；单媒体交互核心集中在 `main-8792`、`chunk-359`（PrePlay）、`chunk-8369`、`chunk-4030` | `observed` | `ev_e21a9c033713fd435315d08c24132c43dec79db374d81c9350ee8c2dc3333641`、`ev_9faed8643176074c8e98c818e4aa910605d6b638114a1c8af27ca1cb9b3b19ae` |
| **F2** | `Plex Media Server`（`sub_ace110`） | 注册完整单媒体管理 REST 路由，覆盖 `/related`、`/similar`、`/extras`、`/marker`、`/tree`、`/:assetType`、`/:artType`、`/subtitles`、`/analyze`、`/refresh`、`/matches`、`/match`、`/unmatch`、`/split`、`/merge?ids=`、`/:tagTypeName/:action`、`/prefs`、`/media/:mediaItemID`、`/file` | `observed` | `ev_652ebfc7125fe3603ae777f61b23fc73cb98c630d761d01ca5254cf3d1cb9603`、`ev_3baf110e4c333cefdd1520818cd4018807b8c31cdaf5112c04491ef48e872adb` |
| **F3** | `Plex Media Server`（`sub_b15b24`） | 解析 `/library/parts/{id}` 查询参数 `audioStreamID`、`subtitleStreamID` 与 `allParts`（批量应用到剧集） | `observed` | `ev_bf10ff40f0435cc2b51832701c944b2b7dd9c61f3b679cd4ea01437131d23d2a` |

---

## 2. 单媒体功能矩阵与迁移范围

| 模块 | Plex Web v4.162.1 原始能力 | `QnapInfuse` 迁移策略 |
| :--- | :--- | :--- |
| **右键 / 更多菜单（ActionMenu）** | 播放、播放版本、复制直连、标记已看/未看、从继续观看移除、收藏、转到剧集/季、添加到播放列表/合集、编辑元数据、刷新元数据、分析、修复匹配/匹配、取消匹配、拆分版本、字幕管理、媒体信息 (Get Info)、查看 XML、下载原文件、观看记录、删除条目 | **完整迁移**（跳过云端 Share/Watchlist/Watch Together/DVR 录制/转码 Optimize 等非本地能力） |
| **全页详情页（PrePlay）** | 模糊背景 Hero、面包屑、主操作栏、内联版本/视频/音轨/字幕选择器、演职员横条、章节跳转、相关推荐 | **完整迁移**（路由 `#!/item/{id}`，覆盖 Movie/Series/Season/Episode 四类视图） |
| **剧集层级展示** | Series 下一集条 + 季海报网格（橙色未看角标）；Season 16:9 剧照网格/列表切换；Episode 上一集/下一集与同季横条 | **完整迁移**（支持递归已看/未看与按剧集应用同语言音轨/字幕偏好） |
| **多选批量操作** | 卡片左上角勾选框 + Shift 连选 + 悬浮操作栏（已看/未看/加入列表/合集/合并版本/刷新/分析/删除） | **完整迁移** |
| **5-Tab 编辑元数据** | 常规 / 标签与演职员 / 海报 / 背景图 / 高级，支持字段级锁图标 | **完整迁移**（`locked_fields_json` + 本地图片上传/URL/TMDB 候选） |
| **字幕管理** | 内封/外挂字幕列表、切换默认、拖拽上传、编辑语言/标题、下载、删除 | **完整迁移**（纯 Rust 支持 `.srt`/`.ass`/`.ssa` 实时转 WebVTT） |
| **媒体信息与 XML** | 文件路径/大小/容器/码率/分辨率/流明细表、单版本移除、下载、View XML | **完整迁移** |
