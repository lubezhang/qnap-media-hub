# 后端工程可维护性与大规模稳定性治理验证记录

> **日期**：2026-12-23  
> **范围**：纯后端稳定性治理与 4 大核心模块按域拆分（保留既有未提交改动，零新增 Cargo 依赖，`web/` 前端保持不变）  
> **关联规范**：[开发规范与作业指南](../../dev/dev-guide.md) · [系统架构设计](../../architecture/system-architecture.md)

---

## 一、核心治理项清单

1. **SQLite WAL 读写分离连接池（`src/db/mod.rs`）**
   - 将原单 `Arc<Mutex<Connection>>` 升级为「1 主写连接 + 4 槽位只读池 `ReadPool`」（`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` + `PRAGMA query_only = ON`）。
   - `read_lock()` 优先 `try_lock()` 轮询空闲连接，全忙时按原子游标轮转阻塞获取；`:memory:` 或只读打开失败时自动降级复用写连接。
   - 所有包含写入、事务、`PRAGMA optimize`、`wal_checkpoint`、`VACUUM INTO` 的方法（含 `get_user_by_token`、`get_or_create_machine_id`）均严格走 `write_lock()`。
   - 暴露 `run_in_write_transaction` 供批量事务与并发读写压测使用。

2. **Schema v7 无损迁移：复合索引 + SQLite FTS5 `trigram`（`src/db/migrations.rs`、`src/db/media.rs`）**
   - `LATEST_SCHEMA_VERSION` 升级至 `7`，新增 8 个高频复合/部分索引：
     - `idx_media_items_lib_trash_type_sort`、`idx_media_items_lib_trash_type_added`、`idx_media_items_type_trash_added`
     - `idx_media_items_tmdb`、`idx_media_items_imdb`、`idx_media_items_plex_guid`（均为 `WHERE ... IS NOT NULL` 部分索引）
     - `idx_media_files_item_seen`、`idx_user_item_data_item_user`
   - 新增普通存储 FTS5 虚拟表 `media_items_fts`（`tokenize = 'trigram'`）及 `AFTER INSERT / UPDATE / DELETE` 自动同步触发器，并在迁移中幂等回填存量数据。
   - `query_items` 检索接入 FTS5：`>= 3` 个非空白字符走 FTS5 短语转义匹配；`< 3` 字符（如 1–2 字中文片名）保留 `LIKE` 安全回退，确保零漏召回。

3. **消除三套协议全链路 N+1 查询风暴**
   - 在 `src/db/models.rs`、`src/db/media.rs`、`src/db/files.rs` 新增 `BatchLoadOpts`、`MediaBatchContext` 及按 500 条分块的批量加载接口（`batch_get_user_item_data`、`batch_list_media_files`、`batch_list_streams`、`batch_list_subtitles`、`batch_get_stream_prefs`、`batch_count_unwatched_episodes`、`batch_get_item_titles`、`load_media_batch_context`）。
   - 同步改造 **Admin**（`src/api/admin_media.rs`、`src/api/admin.rs`）、**Jellyfin/Emby**（`src/api/jellyfin.rs`）与 **Plex**（`src/api/plex/nodes.rs`、`src/api/plex/library.rs`、`src/api/plex/manage.rs`）全部列表渲染路径。

4. **扫描器批处理极速路径 + 缩略图缓存 LRU 容量上限**
   - `src/db/files.rs` 新增 `list_library_file_fingerprints` 与单写事务分块 `batch_touch_media_files_seen`。
   - `src/core/scanner/mod.rs` 在扫描开始前预加载全库指纹快照，未变更文件跳过单条 DB 读写并以 500 条/批刷新 `last_seen_at`（失败直接返回错误，防止后续 `prune_stale_files` 误删）；扫盘结束前统一刷盘。
   - `AppSettings`（`src/db/models.rs`、`src/db/admin.rs`）新增 `thumb_cache_max_mb`（默认 `512` MB，`0` 不限制）。
   - `src/core/scheduler.rs` 新增 `enforce_dir_size_limit`，超限时按修改时间从旧到新裁剪至上限的 80% 水位，并接入 `cleanup_thumbs` 维护任务。

5. **4 大核心超大模块按域拆分**
   - 保持全部对外导出路径与签名 100% 向后兼容；清理拆分产生的未使用 import 与两处 `private_interfaces` 警告。

---

## 二、模块拆分前后行数对比

| 原单文件 | 拆分前 | 拆分后结构 |
| :--- | ---: | :--- |
| `src/db/mod.rs` | 4,016 行 | `mod.rs`（339）+ `users.rs`（267）+ `libraries.rs`（270）+ `media.rs`（1,539）+ `files.rs`（830）+ `playback.rs`（390）+ `collections.rs`（452）+ `admin.rs`（559） |
| `src/core/scanner.rs` | 2,560 行 | `mod.rs`（457）+ `movie.rs`（528）+ `episode.rs`（709）+ `other.rs`（134）+ `maintenance.rs`（805） |
| `src/core/public_meta.rs` | 2,891 行 | `mod.rs`（1,233）+ `models.rs`（147）+ `sources.rs`（710）+ `wiki_parser.rs`（672）+ `tests.rs`（160） |
| `src/api/plex/routes.rs` | 1,911 行 | `routes.rs`（4 行门面）+ `nodes.rs`（321）+ `library.rs`（715）+ `playback.rs`（226）+ `manage.rs`（721） |

---

## 三、验证门禁与压测实测数据

### 3.1 万级大库压测（`tests/scale_stability_e2e.rs`，Debug 模式）

| 用例 | 结果 | 关键实测指标 |
| :--- | :---: | :--- |
| `schema_v7_migration_and_fts5_search` | 通过 | 覆盖 1–2 字中文、3+ 字中文、英文大小写、引号转义、演职员筛选及 INSERT/UPDATE/DELETE 触发器同步 |
| `schema_v6_to_v7_upgrade_backfills_fts5` | 通过 | 模拟 v6 存量库无损升级至 v7 并自动回填 FTS5 索引 |
| `wal_read_pool_not_blocked_by_writer` | 通过 | 300ms 写事务持有锁期间并发读总耗时 **`0 ms`** |
| `scale_10k_items_search_batch_and_incremental_touch` | 通过 | 10,000 条目：FTS5 检索 **`0 ms`** · 100 条分页+全量批量预加载 **`24 ms`** · 万级指纹预加载+批量 touch **`70 ms`**（造数 `19,778 ms`） |
| `thumb_cache_lru_size_limit` | 通过 | 超限触发 80% 水位裁剪，最旧文件优先淘汰 |

### 3.2 回归测试与构建门禁

- `cargo test --lib`：**43 passed, 0 failed**（`16.45s`）
- `cargo test --test infuse_e2e`：**1 passed, 0 failed**（`97.09s`）
- `cargo test --test plex_e2e`：**2 passed, 0 failed**（含已同步更新至 v7 断言的 `schema_v1_migrates_losslessly_to_v4`）
- `cargo test --test plex_scraper_e2e`：**2 passed, 0 failed**（含已同步更新至 v7 断言的 `schema_migrates_v5_database_to_v6_idempotently`）
- `cargo test --test scraper_e2e`：**5 passed, 0 failed**（`27.05s`）
- `cargo test --test scale_stability_e2e`：**5 passed, 0 failed**（`26.24s`）
- `cargo build --release`：通过（`1m 25s`，产物 `target/release/qnap-infuse` **`11 MB`**）
- `sh -n qpkg/shared/QnapInfuse.sh && sh -n qpkg/package_routines && bash -n scripts/build-qpkg.sh`：通过（`SHELL_OK`）

> 备注：全量测试中仅 `tests/plex_e2e.rs` 与 `tests/plex_scraper_e2e.rs` 各 1 处旧版本硬编码断言（`6` → `7`）已同步更新并通过。`tests/` 中已检索确认无其他硬编码旧版本号断言。
