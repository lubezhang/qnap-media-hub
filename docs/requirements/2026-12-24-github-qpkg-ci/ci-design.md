# GitHub Actions 自动构建 QNAP QPKG 机制设计

> **目标**：推送 `main` 分支（或 `v*` 标签）后，完全在 GitHub Actions 云端自动完成测试门禁、ARM64 musl 全静态编译、QTS 图标生成、QDK2 `.qpkg` 打包校验与产物分发，不在仓库内维护本地打包脚本或二进制图标。  
> **配套文档**：[开发规范](../../dev/dev-guide.md) · [系统架构设计](../../architecture/system-architecture.md) · [AGENTS.md](../../../AGENTS.md)

---

## 1. 文件布局

```text
.github/
├── workflows/
│   └── build-qpkg.yml              # CI 验证 + ARM64 QPKG 构建与发布工作流
└── qpkg/
    ├── next-version.py             # 基于 Git tag + Conventional Commits 计算下一个 SemVer 版本号
    ├── qpkg.cfg                    # QDK v2 配置模板（CI 构建时动态写入 QPKG_VER）
    ├── package_routines            # 安装/升级/卸载钩子（绝不删除 ${QPKG_DIR}/data）
    └── shared/
        └── QnapMediaHub.sh         # QTS 服务启停守护脚本（BusyBox POSIX sh）
```

> 3 张 QTS GIF89a 图标（`64×64`、`80×80`、`64×64` 灰度）在 CI 构建阶段直接由 `web/favicon.svg` 通过 `rsvg-convert` + ImageMagick 实时生成并校验文件头与尺寸，无需向 Git 提交二进制图标。

---

## 2. 触发策略与发布通道

| 触发事件 | 执行 Job | 版本号（`QPKG_VER`） | 产物与分发 |
| :--- | :--- | :--- | :--- |
| `pull_request` → `main` | `verify` | — | 仅执行质量门禁（不打包、不发布） |
| `push` → `main` | `verify` → `build-qpkg` | 首次无 `vX.Y.Z` tag 时为 **`1.0.0`**；后续按 Conventional Commits 自动递增（破坏性变更 → `major+1`，`feat:` → `minor+1`，其余 → `patch+1`） | 上传 Workflow Artifact（保留 30 天）+ 发布**正式 GitHub Release**（`prerelease: false`、`make_latest: true`、自动生成 Release Notes，清理旧 `main-latest`） |
| `push` → `v*` Tag | `verify` → `build-qpkg` | 去掉 `v` 前缀的干净版本号（如 `1.1.0`） | 上传 Workflow Artifact + 发布正式 GitHub Release（自动生成 Release Notes） |
| `workflow_dispatch` | `verify` → `build-qpkg` | 可选手动覆盖 `qpkg_version`，否则同 `main` 规则 | 上传 Workflow Artifact；可选勾选 `publish_release` 发布正式 Release |

---

## 3. Runner 选型与核心阶段

1. **原生 ARM64 Runner**：使用 `ubuntu-24.04-arm`（公开仓库免费原生 ARM64），避免 QEMU 模拟编译耗时。
2. **`verify` 质量门禁**：
   - JS 语法检查：`node --check web/player.js web/js/*.js`
   - QPKG Shell 与 SemVer 脚本自检：`sh -n .github/qpkg/shared/QnapMediaHub.sh`、`sh -n .github/qpkg/package_routines`、`python3 .github/qpkg/next-version.py --self-test`
   - 确定性测试与编译检查：`cargo test --lib`、`scraper_e2e`、`plex_scraper_e2e`、`scale_stability_e2e`、`plex_e2e::schema_v1_migrates_losslessly_to_v4`、`cargo test --no-run`
3. **`build-qpkg` 容器化编译与打包**：
   - 使用 `rust:1.92-alpine` 配合 `actions/cache@v4`（缓存 Cargo registry/git/target）执行 `cargo build --release --locked --target aarch64-unknown-linux-musl`；
   - 使用 `file` 强断言产物为 `ELF 64-bit LSB`、`ARM aarch64`、`statically linked`；
   - 在容器退出前执行 `chown -R` 将缓存与输出目录归还宿主机用户，保证 `actions/cache@v4` 正常保存缓存；
   - 由 `web/favicon.svg` 生成并校验 `GIF89a` 图标与尺寸；
   - 使用 `alpine:3.20` + 官方 QNAP `QDK2` (`qbuild`) 打包，并以 Python 强断言 `.qpkg` 体积、`QNAPQPKG  ` 尾标及尾部加密校验和；
   - 生成 `SHA256SUMS.txt` 并写入 `$GITHUB_STEP_SUMMARY` 构建摘要。

---

## 4. QNAP QTS 安装说明

1. 在 QTS **App Center → 设置 → 常规** 中勾选 **「允许安装没有有效数字签名的应用程序」**。
2. 从 GitHub Releases（`Latest` 正式版本）或 Actions Artifacts 下载 `.qpkg` 与 `SHA256SUMS.txt` 并校验 SHA-256。
3. 在 App Center 手动上传安装 `.qpkg`；安装后自动启用并监听 `:8620`。
4. 升级或重装时 `package_routines` 仅初始化缺失目录，绝不删除 `${QPKG_DIR}/data/`。
