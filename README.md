# QnapMediaHub

A lightweight media data server for **QNAP ARM64 NAS** devices, compiled as a single statically linked Rust binary with zero host glibc / OpenSSL dependencies and **pure Direct Play (zero transcoding)**. It supports both **Infuse Direct Mode (Jellyfin / Emby protocol)** and the **native Plex API (XML / JSON + WebSocket + GDM)**.

## Key Features

- **Lightweight single binary**: Built with Rust (`tokio` + `axum 0.8` + `rusqlite bundled` + `rustls`), producing an ~`11 MB` release binary with zero host shared-library dependencies, ideal for 2–4 GB RAM ARM64 QNAP NAS units.
- **Pure Direct Play & dual-protocol sync**: Serves original media over asynchronous HTTP `206 Range` streaming. Supports Infuse Direct Mode (Jellyfin / Emby on root, `/emby`, and `/jellyfin` prefixes) and the native Plex API (XML / JSON negotiation + WebSocket events + optional GDM UDP `32414` LAN discovery), keeping playback progress and watched state synchronized across all clients.
- **Multi-source scraping & media management**: Supports local NFO files, `.plexignore`, `.plexmatch`, the Plex default metadata agent, TMDB API v3, and zero-key public aggregation sources (IMDb Suggest + Wikidata / Wikipedia + Bangumi + TVMaze). Includes Fix Match, cast avatars, collections/playlists, soft-delete trash, optional `ffprobe` HDR / Dolby Vision track probing, and pure Rust SRT / ASS → WebVTT subtitle conversion.
- **Embedded Web Admin Console**: Bundles a dark-mode console via `rust-embed` (default port `8620`, accessible at `/web`) featuring a poster wall, HTML5 direct player, multi-user library ACL isolation, live logs/alerts, webhooks, scheduled Butler maintenance tasks, and hot SQLite backups.
- **Large-library stability & QNAP isolation**: Uses SQLite WAL read/write pool separation, FTS5 full-text search, and LRU-bounded thumbnail caching. The scanner filters out `.@__thumb`, `@Recycle`, `#recycle`, `@Recently-Snapshot`, and similar system folders by default, keeping all caches and temp files under `${DATA_DIR}/tmp/` instead of the QTS `/tmp` RAM disk.

## Project Structure

```text
qnap-media-hub/
├── src/                    # Rust server core (api/, auth/, core/, db/, config.rs, lib.rs, main.rs, web.rs)
├── web/                    # Embedded Web Admin Console (compiled into the binary via rust-embed)
├── tests/                  # End-to-end integration tests (infuse_e2e.rs, plex_e2e.rs, scraper_e2e.rs, plex_scraper_e2e.rs, scale_stability_e2e.rs)
├── qpkg/                   # QNAP ARM64 QDK v2 package template (qpkg.cfg, package_routines, shared/QnapMediaHub.sh, icons/)
├── scripts/                # Containerized ARM64 musl build/packaging & icon scripts (Dockerfile.build, build-qpkg.sh, gen-icons.py)
├── docs/                   # Architecture, QPKG release, dev guide, and requirement docs
├── AGENTS.md               # Agent execution rules, engineering guardrails, and doc standards
└── CHANGELOG.md            # Release changelog
```

## Quick Start & Verification

```bash
# 1. Run locally for development (macOS / Linux, default port 8620)
cargo run --release -- --data-dir ./data --port 8620
# Or execute the built release binary directly:
./target/release/qnap-media-hub --data-dir ./data --port 8620

# 2. Run unit and end-to-end integration tests
cargo test

# 3. Verify release build, frontend JS syntax, and QPKG shell scripts
cargo build --release
node --check web/player.js web/js/*.js
sh -n qpkg/shared/QnapMediaHub.sh && sh -n qpkg/package_routines && bash -n scripts/build-qpkg.sh

# 4. Cross-compile and package the ARM64 .qpkg in Docker (requires OrbStack / Docker)
./scripts/build-qpkg.sh
```

> Default admin credentials: `admin` / `admin123` (please change the password under System Settings after first login).

### Common Options & Environment Variables

| CLI Flag | Environment Variable | Default | Description |
| :--- | :--- | :--- | :--- |
| `--data-dir` | `QNAP_MEDIA_HUB_DATA_DIR` | `./data` | Persistent data directory (DB, cache, logs, temp files) |
| `--host` | `QNAP_MEDIA_HUB_HOST` | `0.0.0.0` | HTTP bind host |
| `--port` | `QNAP_MEDIA_HUB_PORT` | `8620` | HTTP listen port |
| — | `QNAP_MEDIA_HUB_FFPROBE` | Auto-detect | Optional path to `ffprobe` (falls back gracefully if absent) |
| — | `RUST_LOG` | `info` | Log filter (use `info,tower_http=debug` for debugging) |

## QNAP ARM64 QPKG Installation

1. In QTS **App Center → Settings → General**, enable **Allow installation of applications without a valid digital signature**.
2. Manually upload `dist/QnapMediaHub_1.0.0_arm_64.qpkg`. Once installed, the service starts automatically on port `:8620`.
3. Optionally create a `/share/QnapMediaHubData` shared folder to automatically `mount --bind` the data directory for convenient access to logs and backups.
4. Manage the service via `/etc/init.d/QnapMediaHub.sh {start|stop|restart|status}` (upgrades and reinstalls never delete `${QPKG_DIR}/data/`).

> For full packaging, tail-checksum verification, and SSH troubleshooting details, see [QNAP QPKG Packaging & Release](docs/architecture/qpkg-release.md).

## Client Setup

### Infuse (Jellyfin / Emby Protocol)
1. In Infuse, go to **Add Files → Other → Add Jellyfin** (or Emby; the server serves root, `/emby`, and `/jellyfin` prefixes).
2. Enter the server URL `http://<NAS-or-LAN-IP>:8620`, username `admin`, and password `admin123`.
3. Keep **Direct Mode** enabled for zero-transcoding playback with real-time progress and watched-state sync.

### Plex-Compatible Clients (No Cloud Required)
1. Open the Web Admin Console under Users & Access, or call `POST /api/plex/login` to generate a local `X-Plex-Token`.
2. Point the client to `http://<NAS-or-LAN-IP>:8620` with `X-Plex-Token` (returns XML by default, or JSON with `Accept: application/json`).
3. Playback progress and watched state stay synchronized with Jellyfin / Emby and the Web player; optional GDM LAN discovery (UDP `32414`) can be enabled in settings.

## Documentation

- **Architecture & Release**: [System Architecture](docs/architecture/system-architecture.md) · [QNAP QPKG Packaging & Release](docs/architecture/qpkg-release.md)
- **Engineering Standards**: [AGENTS.md](AGENTS.md) · [Development Guide](docs/dev/dev-guide.md) · [CHANGELOG.md](CHANGELOG.md)
