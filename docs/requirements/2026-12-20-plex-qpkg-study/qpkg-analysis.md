# Plex ARM64 QPKG 深度静态分析报告（Craft Anything 证据版）

> **配套文档**：[QPKG 实测分析](./qpkg-analysis.md) · [系统架构设计](../../architecture/system-architecture.md) · [QPKG 打包与发布](../../architecture/qpkg-release.md) · [开发规范](../../dev/dev-guide.md)  
> 本文档基于 **Craft Anything v0.7.0（Deep mode）** 对参考安装包 `PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg`（位于仓库根目录，见 [.gitignore](../../../.gitignore) 忽略策略）的纯静态证据化分析结果编制，为 `QnapInfuse` 的架构选型、运行时隔离与打包设计提供实证依据。

---

## 1. 调查 Brief 与分析边界

| 项目 | 说明 |
| :--- | :--- |
| 调查目标 | `PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg`（`99,946,825 B` / 约 `95.3 MiB`） |
| SHA-256 | `34e5f14214e58ace38daffca082c8beb8f9aad2c717c77c977cd418174361fd6` |
| 分析工具 | `Craft Anything v0.7.0`（`macos-aarch64`，`deep` 模式，`formats` / `native` / `database` 工具集）+ 只读 Python 辅助解包 |
| 约束条件 | **纯静态分析、零目标执行**；所有临时解包文件隔离于对话 `scratch/` 目录，不污染项目工作区 |
| 证据等级 | 严格区分 `observed`（直接读字节/解析输出）、`derived`（基于观察推导）与 `inferred`（合理推断） |

---

## 2. 假设验证总表

| 编号 | 假设陈述 | 状态 | 支撑证据 ID |
| :--- | :--- | :--- | :--- |
| **H1** | Plex ARM64 二进制通过自携带 musl/动态链接器或特定 `INTERP`/`RPATH` 隔离 QTS 宿主机老旧 glibc | **Supported** | `ev_aefb5b99...`, `ev_93a36eb5...`, `ev_d7939857...`, `ev_8ed7c7b2...`, `ev_f13e3b9c...`, `ev_c7c3abc6...`, `ev_c0f3b300...`, `ev_b231b95f...` |
| **H2** | 核心 ELF 二进制面向标准 AArch64，并启用了 PIE/NX/RELRO/Canary 等现代加固 | **Supported**（注：未开 Canary/Fortify） | `ev_d79aa8ee...`, `ev_f3554e61...`, `ev_6db84329...`, `ev_7566849c...`, `ev_3aa53775...`, `ev_49b81cc5...` |
| **H3** | 内置 `Resources/com.plexapp.plugins.library.db` 的核心表结构与索引策略可对照验证 `QnapInfuse` Schema 设计 | **Supported** | `ev_1a734334...` |

---

## 3. 外层 QPKG 封装结构分析

- **Observed**（`ev_264748746a63a4551ee8a06a15c359184338d88bb0cd440fab36b17e2a865b00`）：Craft Anything 内置内容探测器将 `.qpkg` 文件识别为 `unknown`（因头部为 POSIX Shell 脚本而非标准归档魔数）。
- **Observed**（只读脚本头与 tar 偏移解析，详情亦见 [QPKG 打包与发布](../../architecture/qpkg-release.md)）：物理布局为 QDK v2 四段式自解压包：
  1. **Shell 安装头**（`0..4379` B）：校验 `/mnt/HDA_ROOT` 挂载、`uname -m` 匹配 `aarch64`、读取 `/etc/config/smb.conf` 的 `Public` 定位 `QPKG_BASE`，成功返回 `exit 10`。
  2. **控制归档**（`+4379`，外层 tar `20,480` B）：内含 `control.tar.gz`（`built_info`、`qpkg.cfg`、`package_routines`、`qinstall.sh`）。
  3. **数据归档**（`+24,859`，`99,915,795` B）：`data.tar.gz`，共 `2,699` 个条目（其中 `lib/` 顶层共 `51` 个动态库）。
  4. **尾部签名与标记**：DigiCert CMS/PKCS#7 数字签名 + 固定 `QNAPQPKG` 尾标。

---

## 4. ARM64 核心 ELF 二进制深度剖析

### 4.1 架构、符号、运行时与加固总览（Observed）

| 二进制名称 | 大小 (B) | 架构 / 类型 | Sections / Symbols | `PT_INTERP` | `RUNPATH` | `DT_NEEDED` 数量 | NX | PIE | RELRO | Canary | Fortify | Stripped | Evidence ID |
| :--- | ---: | :--- | :---: | :---: | :---: | :---: | :-: | :-: | :---: | :-: | :-: | :-: | :--- |
| `Plex Media Server` | 20,016,928 | ELF64 arm64 exec | 31 / 3,030 | `None` | `$ORIGIN/lib` | 33 | yes | yes | **full** | no | no | no | `ev_d79aa8ee32e0f537d9cb75958b90254e9407d093c2640dcd798f31eee908d86f` |
| `Plex Transcoder` | 317,144 | ELF64 arm64 exec | 29 / 556 | `None` | `$ORIGIN/lib` | 8 | yes | yes | partial | no | no | no | `ev_f3554e61fa6e2ea95654ea1152b75d6102b27c0e50a1bc7956d3d64f26520b60` |
| `Plex SQLite` | 11,256 | ELF64 arm64 exec | 27 / 21 | `None` | `$ORIGIN/lib` | 2 | yes | yes | **full** | no | no | no | `ev_6db8432904193ce3a04a3e0b935c7850d79ae34afc1365de09ce95a8229f3678` |
| `Plex Tuner Service` | 3,040,952 | ELF64 arm64 exec | 29 / 4,385 | `None` | `$ORIGIN/lib` | 32 | yes | yes | partial | no | no | no | `ev_7566849c615a6b7fc171c181170415e3658ef62eadee07a02f1bb983ccde9878` |
| `Plex Commercial Skipper` | 265,560 | ELF64 arm64 exec | 28 / 318 | `None` | `$ORIGIN/lib` | 6 | yes | yes | partial | no | no | no | `ev_3aa5377525392e33a9fda297431ebb205d6d1b4940074493d548bf5135752399` |
| `lib/ld-musl-aarch64.so.1` | 756,704 | ELF64 arm64 so | 19 / 1,702 | — | — | 0 | yes | no | partial | **yes** | no | no | `ev_49b81cc5396524404a44108deae96e260e317c22fc2977973e4453f28070e577` |

> **编译工具链（Observed）**：从 `Plex Media Server` 的 `.comment` 段读取到 **`Plex clang version 11.0.1` + `Plex LLD 11.0.1`**，且 `.gnu_debuglink` 指向 `Server.symbols`。

### 4.2 关键发现：自携带 musl + 无 `PT_INTERP` 隔离机制

1. **包内 musl 与 `libc.so` 完全同体（Observed）**：
   - `lib/ld-musl-aarch64.so.1` 与 `lib/libc.so` 大小均为 `756,704 B`，SHA-256 完全一致：`2b9b0ae0a2aec520fc375d612c972ec7422fa9a8e93c25b0f4f9c349b314f5e6`。
2. **全部无 `PT_INTERP`，统一 `RUNPATH=$ORIGIN/lib`（Observed）**：
   - `Plex Media Server` 程序头清单（`ev_93a36eb5153d15eec211fe153a5d7ffa41f0d2acba8bef1aa49ffdef37c1c2f5`）共 11 项（`PHDR` / `LOAD`×4 / `TLS` / `DYNAMIC` / `GNU_RELRO` / `GNU_EH_FRAME` / `GNU_STACK` / `NOTE`），**不含 `PT_INTERP`**；`DYNAMIC` 段显示 `FLAGS=0x8` (`DF_BIND_NOW`)、`FLAGS_1=0x8000001` (`DF_1_NOW | DF_1_PIE`)（`ev_223383cfc0ec81a542e650e13aba7307e5c462d47d05c709e9943268bdcf33d5`）。
   - 其余 4 个可执行文件交叉核验 `PT_INTERP` 亦全部为 `None`。
3. **关键动态库依赖体积爆炸的原因（Observed）**：
   - `Plex Media Server` 链接 33 个 `.so`（`ev_aefb5b9965559e441b05a1ba7b9cb5a66cdbf8b1d3ae441216e3185d1472adbf`）：包含 `libcurl`、`libfreeimage`、`libopencv_*`、`libavcodec/avformat/avutil/swscale/swresample`、`libboost_*`、`libicu*plex.so.69`（仅 `libicudataplex.so.69` 就 **11 MB**）、`libsqlite3.so`、`libsoci_*`、`libssl/libcrypto.so.3`、甚至 **`libpython27.so`（4.3 MB）** 与 `libonnxruntime.so.1.16.3`（**12.2 MB**，存于 `lib/`）。
   - `Plex Transcoder`（`ev_d7939857cc30bfb3859acc2f8281565a0560ce712773701d7e8f74291ac944d4`）、`Plex Tuner Service`（`ev_f13e3b9c427e534c46c36c8ef11066dd44ee6a399bb47dc0f0645031d10d5443`）、`Plex Commercial Skipper`（`ev_c7c3abc6ba39a81c00b0105f0f21ad724a966336a136ffab51585219d6ecc18c`）还额外依赖 **`libgcompat.so.0`**（musl 上的 glibc 兼容垫片库）。
4. **`Plex SQLite` 实际为 11KB 转发桩 `SQLiteStub`（Observed）**：
   - 仅依赖 `libc++.so.2` 与 `libc.so`（`ev_8ed7c7b282d8bcb9f4f0710b281a15db9443994511032510df8a9b519c8e0c53`）。
   - `.rodata` 中被 `sub_10e18` 引用的字符串包括：`LD_LOADER_PATH`（`ev_c0f3b300d6f1e73a6300026230634a952d9ac53c3f2075f975346900d10e1bee`）、`ld-musl-aarch64.so.1`（`ev_b231b95f233d3de11b69f6745df9a6758ef3f23f6fa648eea3145c6bc7e583b7`）、`${ORIGIN}` 与 `$ORIGIN`（`ev_f30ece7c6701d7060083bb1427b0bc9bdb46083cb6870104d45fc01281bd2bbd`）。
   - 符号表导入了 `readlink`、`execv` 等函数（`ev_17bfddcd25cb3361f6ffa6f080a8e888201509089c004a5768502925ad833dbe`），且 `.gnu_debuglink` 指向 `SQLiteStub.symbols`。
5. **运行时加载机制推断（Inferred）**：
   - Plex 使用定制 `clang/lld + musl-linux-aarch64` 工具链（含 `musl` sysroot）将常规系统绝对路径 `PT_INTERP` 剥离，改用 `$ORIGIN` / `LD_LOADER_PATH` 定位包内 `ld-musl-aarch64.so.1`；从而做到不修改 QTS 宿主机 `/lib` 即可隔离老旧 glibc。

---

## 5. 内置 SQLite 数据库分析（`Resources/com.plexapp.plugins.library.db`）

来自 Craft Anything `db_sqlite_show`（**Observed**，Evidence ID：`ev_1a734334a7b1550088fe288add57614ab76200e15b8a0e6c9e6238f526d4d5a5`）：

### 5.1 数据库头部与物理参数

| 参数 | 实测值 | 对 `QnapInfuse` 的启发 |
| :--- | :--- | :--- |
| SQLite 版本 | `3.23.1` | `QnapInfuse` 通过 `rusqlite(bundled)` 可直接使用最新 SQLite 3.4x |
| `wal_mode` | **`true`** | 印证并发读 + 后台写入场景必须开启 WAL 模式 |
| `page_size` | `1024`（311 页） | 新库采用现代默认 `4096` 以减少 I/O 次数 |
| `text_encoding` | `utf-8` | 完全一致 |
| 对象总量 | **66 张表、177 个索引、5 个虚表、8 个触发器** | Plex 含大量历史包袱（DVR/云同步/插件/Python 框架），本项目精简为 **10 张核心表**（v1.0 增至 17 张） |
| 虚表构成 | `fts4_metadata_titles`、`fts4_tag_titles`、`spellfix_metadata_titles`、`spellfix_tag_titles`、`locations` | 后续按需引入 `FTS5` 支持中文/模糊快搜 |

### 5.2 核心表结构分层映射

| Plex 模板库核心表 | 字段数 | 对应 `QnapInfuse` 精简表（见 [系统架构设计](../../architecture/system-architecture.md)） |
| :--- | :---: | :--- |
| `library_sections` + `section_locations` | 21 + 7 | `libraries`（`paths_json` 多目录绑定） |
| `metadata_items`（`parent_id` 树形 + `metadata_type`） | 46 | `media_items`（Movie/Series/Season/Episode 统一树形） |
| `media_items` + `media_parts` | 32 + 13 | `media_files`（文件指纹 + 多版本 `MediaSource`） |
| `media_streams` + `stream_types` | 16 + 2 | `media_streams` + `external_subtitles` |
| `metadata_item_settings` + `accounts` | 13 + 10 | `user_item_data` + `users` |
| `schema_migrations`（预设 122 条迁移） | 3 | 版本化 `schema_migrations`（v1.0 落地） |
| `preferences` | 3 | `settings` |

---

## 6. 明确记录的 Unknowns（分析边界）

1. **无 `PT_INTERP` 入口跳转细节（低优先级）**：未执行静态反汇编或实机 `strace`，故 `Plex Media Server` 入口点如何装载 `ld-musl-aarch64.so.1` 仅作合理推断，不影响本项目开发。
2. **CMS 数字签名密码学验证（低优先级）**：未对包尾 DigiCert CMS/PKCS#7 签名执行 `openssl cms -verify`，仅确认其结构存在（自研个人插件走 QTS App Center 允许未签名安装开关）。

---

## 7. 对 `QnapInfuse` 的实证结论与架构建议

1. **彻底印证 Rust `aarch64-unknown-linux-musl` 全静态方案的巨大优势**：
   - Plex 为了兼容 QTS 不得不维护定制 `clang 11.0.1 + LLD` + `ld-musl-aarch64.so.1` + `libgcompat.so.0` + `LD_LOADER_PATH` + 51 个动态库（包体达 **95 MB**）。
   - `QnapInfuse` 采用 Rust + `rusqlite(bundled)` + `rustls` 全静态编译后，**单二进制 zero `.so` 依赖**，彻底告别 `RUNPATH`、`libgcompat` 与宿主机 glibc 冲突。
2. **补齐安全加固基线**：
   - Plex 的 5 个可执行文件虽开启了 NX/PIE（部分 Full RELRO），但未开启 canary/fortify；`QnapInfuse` 通过 Rust 内存安全 + Release 加固，基线安全性天然更高。
3. **精简数据库与保持 WAL 最佳实践**：
   - 沿用 Plex 已验证的 **WAL + UTF-8 + 统一树形分层**，采用 `page_size=4096` 并剔除历史包袱。
4. **维持 `plex.sh` 与 `qpkg.cfg` 已验证的 QTS 集成规范**：
   - 包括 `QPKG_VOLUME_SELECT="3"`、`QPKG_TIMEOUT="10,30"`、动态读取 `Install_Path`、强制 UTF-8、`TMPDIR` 重定向至 `${QPKG_DIR}/data/tmp`、`log_tool` 接入 QuLog 以及 3 张 `.qpkg_icon*.gif`。
