# 自建元数据代签代理部署指南（Plex `/services/tmdb` 同构方案）

> **设计目标**：复刻 Plex `TheMovieDB.bundle` → `/services/tmdb` → 云端代理代签的解耦架构，让 NAS 端的 `QnapInfuse` 插件无需填写 TMDB API Key 即可完成在线刮削、候选搜索与海报缓存；同时严守合规边界，使用用户自有 TMDB API Key 部署在个人边缘节点或 VPS 上，不依赖或盗用 Plex 私有云端接口。  
> **配套文档**：[Plex 刮削逻辑提取与集成](../2026-12-21-plex-scraper-study/scraper-analysis.md) · [系统架构设计](../../architecture/system-architecture.md) · [开发规范与作业指南](../../dev/dev-guide.md)

---

## 1. 架构与协议契约

```text
QnapInfuse (NAS 端，免填 TMDB Key)
   │  GET /services/tmdb?uri=/search/movie%3Fquery%3D...
   │  GET /services/tmdb/image/w185/poster.jpg
   │  Header: X-Proxy-Token: <可选口令>
   ▼
自建元数据代签代理 (Cloudflare Worker 或 qnap-infuse proxy)
   │  1. 校验可选 PROXY_TOKEN
   │  2. 严格白名单校验 uri / 图片尺寸与文件名（防 SSRF / 路径穿越）
   │  3. 剥离客户端传入的 api_key，注入服务端 TMDB_API_KEY
   │  4. 边缘/HTTP 缓存（JSON 24h，图片 30d）
   ▼
TMDB v3 API & 图片 CDN
```

### 接口列表
| 端点 | 说明 | 缓存策略 |
| :--- | :--- | :--- |
| `GET /health` | 健康检查，返回 `{"ok": true, "service": "qnap-infuse-metadata-proxy", "protocol": "plex-services-tmdb"}` | 无 |
| `GET /services/tmdb?uri=<URL编码相对URI>` | 仅允许 `/configuration`、`/search/{movie,tv}`、`/movie/{id}[/images\|/external_ids]`、`/tv/{id}[/images\|/external_ids\|/season/{s}[/episode/{e}]]`、`/find/{ext_id}` | `max-age=86400` |
| `GET /services/tmdb/image/{size}/{file}` | 仅允许尺寸 `w92`、`w154`、`w185`、`w300`、`w342`、`w500`、`w780`、`w1280`、`original` 与安全单层文件名 | `max-age=2592000` |

> 若代理端设置了 `PROXY_TOKEN`，客户端需通过 `X-Proxy-Token` 请求头、`Authorization: Bearer <token>` 或 `?token=<token>` 传递口令（未匹配返回 `401`）。

---

## 2. 方案 A：免费部署 Cloudflare Worker（推荐）

源码位于 `proxy/cloudflare-worker/`（纯 Web Fetch API，零运行时依赖，内置 `caches.default` 边缘缓存）。

```bash
cd proxy/cloudflare-worker

# 1. 登录 Cloudflare（首次）
npx wrangler login

# 2. 设置你的 TMDB v3 API Key（加密存储，不写入代码）
npx wrangler secret put TMDB_API_KEY

# 3. （强烈推荐）设置访问口令，防止他人白嫖额度
npx wrangler secret put PROXY_TOKEN

# 4. 部署上线（记录输出的 *.workers.dev 域名）
npx wrangler deploy
```

部署后验证：
```bash
curl -sS https://<你的域名>.workers.dev/health
```

---

## 3. 方案 B：VPS / Docker 自托管（`qnap-infuse proxy`）

### 方式一：直接使用单二进制子命令
```bash
TMDB_API_KEY="你的TMDB_v3_Key" \
PROXY_TOKEN="可选访问口令" \
./target/release/qnap-infuse proxy --host 0.0.0.0 --port 8787
```

支持的参数与环境变量：
- `--host` / `PROXY_HOST`（默认 `0.0.0.0`）
- `--port` / `PROXY_PORT`（默认 `8787`）
- `--tmdb-api-key` / `TMDB_API_KEY`（必填）
- `--proxy-token` / `PROXY_TOKEN`（可选）
- `--tmdb-api-base` / `TMDB_API_BASE`（默认 `https://api.themoviedb.org/3`）
- `--tmdb-image-base` / `TMDB_IMAGE_BASE`（默认 `https://image.tmdb.org/t/p`）
- `--http-proxy` / `HTTP_PROXY`（可选）

### 方式二：Docker Compose 一键启动
源码位于 `proxy/Dockerfile` 与 `proxy/docker-compose.yml`：

```bash
cd proxy
TMDB_API_KEY="你的TMDB_v3_Key" PROXY_TOKEN="可选访问口令" docker compose up -d --build
```

---

## 4. 在 QnapInfuse Web 控制台配置免 Key 代理

1. 打开 `http://<NAS地址>:8620` 登录管理员账号；
2. 进入左侧 **「系统设置」**；
3. 填写 **「元数据代理地址（免填 TMDB Key，复刻 Plex 模式）」**：如 `https://<你的域名>.workers.dev` 或 `http://<VPS地址>:8787`；
4. 若代理端设置了口令，填写 **「元数据代理访问口令（可选）」**；
5. **TMDB API Key (v3)** 保持留空，点击 **「保存设置」**；
6. 若 **TMDB 图片 CDN Base URL** 保持默认（`https://image.tmdb.org/t/p`）或留空，图片会自动经由代理 `/services/tmdb/image/{size}/{file}` 拉取并缓存。

---

## 5. 配套优化：中英混排片名自动拆分搜索

对于形如 `哪吒Nezha Birth of the Demon Child (2019)`、`流浪地球2 The Wandering Earth II` 的中英混排片名，当整串查询无结果或最高分低于 `75` 时，`QnapInfuse` 会自动拆出 CJK 段（保留紧贴汉字的数字）与 Latin 段分别检索，按 TMDB ID 合并去重并保留最高 Levenshtein 评分，显著提升刮削与 Fix Match 命中率。
