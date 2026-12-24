# QNAP ARM64 QPKG 打包与发布指南

> **目标平台**：QNAP QTS / QuTS hero（`arm_64` / `aarch64`，兼容 QTS 4.3.0+ / 5.x）  
> **参考基准**：`PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg`（Craft Anything 实测剖析见 [Plex QPKG 实测分析](../requirements/2026-12-20-plex-qpkg-study/qpkg-analysis.md)）  
> **配套文档**：[QPKG 打包与发布](./qpkg-release.md) · [系统架构设计](./system-architecture.md) · [开发规范](../dev/dev-guide.md) · [AGENTS.md](../../AGENTS.md)

---

## 一、从 Plex QPKG 实测提炼的打包规范

通过解包分析 `PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg`（`95 MiB`，`2,699` 个归档条目），确认 QNAP QDK v2 为 **4 段式自解压包**：

| 区段 | Plex 实测偏移 / 大小 | 作用 |
| :--- | :--- | :--- |
| 1. Shell 安装头 | `0 .. 4379`（`4,379 B`） | 校验 `/mnt/HDA_ROOT`、`uname -m` 匹配 `aarch64`、从 `/etc/config/smb.conf` 解析 `QPKG_BASE`，成功返回 `exit 10` |
| 2. 控制归档 | `+4379`，外层 tar `20,480 B` | 内含 `control.tar.gz`：`built_info`、`qpkg.cfg`、`package_routines`、`qinstall.sh` |
| 3. 数据归档 | `+24,859`，`99,915,795 B` | `data.tar.gz`，平铺安装到 `${QPKG_DIR}` |
| 4. 尾部签名与尾标 | 文件末尾 | DigiCert CMS/PKCS#7 数字签名（商业包）+ `QNAPQPKG` 尾标 |

### 直接复用的 6 条生产最佳实践

1. **动态获取安装路径**：统一通过 `/sbin/getcfg -f /etc/config/qpkg.conf QnapMediaHub Install_Path` 读取，自动兼容多卷、QuTS hero ZFS 与卷迁移。
2. **安全升级不丢数据**：`pkg_pre_install` 仅清理旧程序资源，**绝不触碰 `${QPKG_DIR}/data`**；`pkg_post_install` 用 `mkdir -p` 初始化数据目录并设 `SYS_QPKG_SERVICE_ENABLED="TRUE"`。
3. **进程守护防 PID 复用**：`start` 前检查 `Enable == TRUE`；检查 PID 文件时同时校验 `/proc/$PID` 与 `/proc/$PID/comm`。
4. **接入 QTS QuLog 系统日志**：使用 `/sbin/log_tool -t <0|1|2> -a "<msg>"` 记录启停与故障。
5. **强制 UTF-8 与重定向 `TMPDIR`**：导出 `LC_ALL=en_US.UTF-8`、`LANG=en_US.UTF-8` 防止中文路径乱码；将 `TMPDIR` 指到 `${QPKG_DIR}/data/tmp` 保护 ~64MB 系统 `/tmp` 内存盘。
6. **优雅停机与可选共享暴露**：`stop` 先发 `kill -15` 等待最多 15s 让 Rust 完成 SQLite WAL checkpoint（配合 `QPKG_TIMEOUT="10,30"`），超时再 `kill -9` 兜底；若用户创建了共享目录 `/share/QnapMediaHubData`，自动 `mount --bind` 并在停机/迁移前安全 `umount -f`。

### QTS 图标规范

QDK `qinstall.sh` 会自动将 3 张图标从 `${QPKG_DIR}` 复制到 `/home/httpd/RSS/images/`：
- `qpkg/icons/QnapMediaHub.gif`（`64×64` 常规图标）
- `qpkg/icons/QnapMediaHub_80.gif`（`80×80` App Center 大图标）
- `qpkg/icons/QnapMediaHub_gray.gif`（`64×64` 停用灰态图标）

---

## 二、本项目 QDK 工程结构与关键配置

```text
qpkg/
├── qpkg.cfg                  # QPKG_ARCH="arm_64"、QPKG_VOLUME_SELECT="3"、QPKG_TIMEOUT="10,30"
├── package_routines          # pkg_pre_install / pkg_post_install / PKG_PRE_REMOVE
├── icons/                    # 3 张标准 GIF89a 图标
├── shared/
│   └── QnapMediaHub.sh         # 服务启停守护脚本（QPKG_SERVICE_PROGRAM）
└── arm_64/                   # 构建阶段写入 ARM64 静态二进制
    ├── qnap-media-hub           # （.gitignore 已忽略）
    └── bin/                  # （full 档位）静态 ARM64 ffmpeg & ffprobe
scripts/
├── Dockerfile.build          # 多阶段：rust:alpine musl 编译 + QNAP QDK2 qbuild 打包
└── build-qpkg.sh             # 一键构建与 SHA-256 校验入口
```

对应实际文件：[qpkg.cfg](../../qpkg/qpkg.cfg)、[package_routines](../../qpkg/package_routines)、[QnapMediaHub.sh](../../qpkg/shared/QnapMediaHub.sh)、[Dockerfile.build](../../scripts/Dockerfile.build)、[build-qpkg.sh](../../scripts/build-qpkg.sh)。

---

## 三、纯轻量单档位打包策略（v1.0 纯 Direct Play 定案）

> 按用户需求采用 **纯 Direct Play 零转码架构**，不再内置 `ffmpeg` 视频转码或打包 `full` 档位。

| 档位 | 目标产物 | 包含内容 | 预计体积 | 适用场景 |
| :--- | :--- | :--- | :---: | :--- |
| **`lite`**（默认唯一） | `dist/QnapMediaHub_<ver>_arm_64.qpkg` | 纯 Rust `aarch64-musl` 单二进制 + QDK 脚本 + 图标 | **~8–12 MB** | Infuse / Plex / Web 纯直连零转码（可选自行放置 `bin/ffprobe` 增强轨道探测） |

> 相比 Plex 原包（`95 MB`、51 个动态库）极致精简。

---

## 四、本地一键构建流程

依赖本机 **OrbStack** 或 **Docker Desktop**（`linux/arm64` 原生高速构建，无模拟开销）：

```bash
# 1. 启动 OrbStack（如未启动）
open -a OrbStack

# 2. 一键编译 ARM64 musl 静态二进制 + QDK2 打包
./scripts/build-qpkg.sh
```

**构建验收**：
- `file` 检查 `qnap-media-hub` 必须为 `ELF 64-bit LSB executable, ARM aarch64, statically linked`；
- 输出目录 `dist/` 下生成 `.qpkg` 与对应 SHA-256 校验值。

---

## 五、QNAP 实机安装与 SSH 调试

1. **开启未签名安装**：因自研包无商业代码签名（对比 Plex 的 DigiCert 签名），首次安装前须在 **App Center → 设置 → 常规** 勾选 **「允许安装没有有效数字签名的应用程序」**。
2. **手动上传安装**：上传 `dist/QnapMediaHub_1.0.0_arm_64.qpkg`，安装完成后自动启用并监听 `:8620`。
3. **SSH 常用排障命令**：
   ```sh
   # 查询实际安装路径
   getcfg -f /etc/config/qpkg.conf QnapMediaHub Install_Path
   # 手动启停与查看状态
   /etc/init.d/QnapMediaHub.sh restart
   /etc/init.d/QnapMediaHub.sh status
   # 查看引导与请求日志
   tail -f "$(getcfg -f /etc/config/qpkg.conf QnapMediaHub Install_Path)/data/logs/bootstrap.log"
   # 查看真实内存占用（RSS 单位 KB）
   ps -o pid,rss,comm | grep qnap-media-hub
   ```
