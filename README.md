# QnapMediaHub

A lightweight media data server for **QNAP ARM64 NAS** devices, compiled as a single statically linked Rust binary with zero host glibc / OpenSSL dependencies and **pure Direct Play (zero transcoding)**. It supports both **Infuse Direct Mode (Jellyfin / Emby protocol)** and the **native Plex API (XML / JSON + WebSocket + GDM)**.

## Key Features

- **Lightweight single binary**: Built with Rust (`tokio` + `axum 0.8` + `rusqlite bundled` + `rustls`), producing an ~`11 MB` release binary with zero host shared-library dependencies, ideal for 2–4 GB RAM ARM64 QNAP NAS units.
- **Pure Direct Play & dual-protocol sync**: Serves original media over asynchronous HTTP `206 Range` streaming. Supports Infuse Direct Mode (Jellyfin / Emby on root, `/emby`, and `/jellyfin` prefixes) and the native Plex API (XML / JSON negotiation + WebSocket events + optional GDM UDP `32414` LAN discovery), keeping playback progress and watched state synchronized across all clients.
- **Multi-source scraping & media management**: Supports local NFO files, `.plexignore`, `.plexmatch`, the Plex default metadata agent, TMDB API v3, and zero-key public aggregation sources (IMDb Suggest + Wikidata / Wikipedia + Bangumi + TVMaze). Includes Fix Match, cast avatars, collections/playlists, soft-delete trash, optional `ffprobe` HDR / Dolby Vision track probing, and pure Rust SRT / ASS → WebVTT subtitle conversion.
- **Embedded Web Admin Console**: Bundles a dark-mode console via `rust-embed` (default port `8620`, accessible at `/web`) featuring a poster wall (with backend pagination), HTML5 direct player, multi-user library ACL isolation, live logs/alerts, batch Chinese subtitle download & ZIP pack matching, pause/resume/stop background job controls, scheduled Butler maintenance tasks, hot SQLite backups, and in-app / offline `.qpkg` upgrades.
- **Large-library stability & QNAP isolation**: Uses SQLite WAL read/write pool separation (Schema v10 with `media_people` & `media_extras`, rowid-indexed FTS5 triggers, passive WAL checkpoints), path-scoped incremental scanning, library health audits, optional Kodi `.nfo`/artwork write-back, TMDB Episode Groups / absolute episode ordering, safe hot SQLite restore with progress import/export (QnapMediaHub / Trakt / Jellyfin / Plex), `spawn_blocking` I/O offloading, SSRF/path-traversal guards, hashed session tokens with login rate limiting, and LRU-bounded thumbnail caching. The scanner filters out `.@__thumb`, `@Recycle`, `#recycle`, `@Recently-Snapshot`, and similar system folders by default, keeping all caches and temp files under `${DATA_DIR}/tmp/` instead of the QTS `/tmp` RAM disk.

## Project Structure

```text
qnap-media-hub/
├── src/                    # Rust server core (api/, auth/, core/, db/, config.rs, lib.rs, main.rs, web.rs)
├── web/                    # Embedded Web Admin Console (compiled into the binary via rust-embed)
├── tests/                  # End-to-end integration tests (infuse_e2e, plex_e2e, scraper_e2e, plex_scraper_e2e, scale_stability_e2e, subtitle_batch_e2e, updater_e2e, security_e2e)
├── .github/                # GitHub Actions CI & QNAP QPKG packaging templates (workflows/build-qpkg.yml, qpkg/)
├── docs/                   # Architecture, dev guide, and requirement docs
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

# 3. Verify release build and frontend JS syntax
cargo build --release
node --check web/player.js web/js/*.js
```

> First-boot initialization: no default admin password is pre-configured. On initial startup, a one-time pairing code is written to `${DATA_DIR}/pairing-code.txt` (`0600`), emitted to QTS System Notifications (`log_tool`), and printed to the local console. Open `/web` to verify the pairing code, set your admin account and password, and destroy the pairing code file automatically.

### Common Options & Environment Variables

| CLI Flag | Environment Variable | Default | Description |
| :--- | :--- | :--- | :--- |
| `--data-dir` | `QNAP_MEDIA_HUB_DATA_DIR` | `./data` | Persistent data directory (DB, cache, logs, temp files) |
| `--host` | `QNAP_MEDIA_HUB_HOST` | `0.0.0.0` | HTTP bind host |
| `--port` | `QNAP_MEDIA_HUB_PORT` | `8620` | HTTP listen port |
| — | `QNAP_MEDIA_HUB_FFPROBE` | Auto-detect | Optional path to `ffprobe` (falls back gracefully if absent) |
| — | `RUST_LOG` | `info` | Log filter (use `info,tower_http=debug` for debugging) |

## Automated QPKG Builds (GitHub Actions)

ARM64 QNAP packages (`.qpkg`) are built entirely on GitHub Actions using native `ubuntu-24.04-arm` runners (no local Docker packaging scripts required):

- **Push to `main`**: runs quality gates (including SemVer script self-tests), computes the next version starting from **`v1.0.0`** via Conventional Commits (breaking change → major, `feat:` → minor, other commits → patch), statically compiles `aarch64-unknown-linux-musl`, generates QTS icons from `web/favicon.svg`, packages and verifies the `.qpkg` with QDK2, uploads a 30-day **Workflow Artifact**, and publishes a formal **GitHub Release** (`Latest`, with auto-generated release notes and `SHA256SUMS.txt`).
- **Push a `v*` tag**: builds with the clean tag version (e.g. `1.1.0`) and publishes a formal GitHub Release with auto-generated release notes.
- **Manual trigger (`workflow_dispatch`)**: supports overriding `QPKG_VER` and optionally publishing a GitHub Release.

To install on QNAP QTS, enable **Allow installation of applications without a valid digital signature** in **App Center → Settings → General**, verify the download against `SHA256SUMS.txt`, and upload the `.qpkg` manually. Full CI design details: [GitHub QPKG CI Design](docs/requirements/2026-12-24-github-qpkg-ci/ci-design.md).

### In-App Auto-Update

Once installed, admins can check, download, verify (header, size, SHA-256, and QDK2 tail checksum), and upgrade directly from GitHub Releases under **Settings → System Updates** (`#!/settings/server/updates`). Upgrades back up SQLite (`VACUUM INTO`) before launching a detached QTS installer script, and optional unattended nightly updates only run when no playback sessions are active. Details: [GitHub Auto-Update Design](docs/requirements/2026-12-24-github-auto-update/update-design.md).

## Client Setup

### Infuse (Jellyfin / Emby Protocol)
1. In Infuse, go to **Add Files → Other → Add Jellyfin** (or Emby; the server serves root, `/emby`, and `/jellyfin` prefixes).
2. Enter the server URL `http://<NAS-or-LAN-IP>:8620`, together with the admin (or member) username and password configured during initial pairing.
3. Keep **Direct Mode** enabled for zero-transcoding playback with real-time progress and watched-state sync.

### Plex-Compatible Clients (No Cloud Required)
1. Open the Web Admin Console under Users & Access, or call `POST /api/plex/login` to generate a local `X-Plex-Token`.
2. Point the client to `http://<NAS-or-LAN-IP>:8620` with `X-Plex-Token` (returns XML by default, or JSON with `Accept: application/json`).
3. Playback progress and watched state stay synchronized with Jellyfin / Emby and the Web player; optional GDM LAN discovery (UDP `32414`) can be enabled in settings.

## Documentation

- **Architecture**: [System Architecture](docs/architecture/system-architecture.md)
- **Engineering Standards**: [AGENTS.md](AGENTS.md) · [Development Guide](docs/dev/dev-guide.md) · [CHANGELOG.md](CHANGELOG.md)
