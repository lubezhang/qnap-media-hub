# QnapMediaHub Agent Execution Guidelines

This document defines long-lived execution rules and permission boundaries for Agents and contributors working in this repository. Refer to the linked documentation as needed for detailed conventions, architecture, module contracts, packaging steps, and design specs. Always treat the current source code, configuration, and confirmed contracts as the source of truth:
- **Architecture & Release**: [System Architecture](docs/architecture/system-architecture.md) · [QNAP QPKG Packaging & Release](docs/architecture/qpkg-release.md)
- **Engineering Standards & Guardrails**: [Development Guide](docs/dev/dev-guide.md)
- **Requirements & Proposals**: [Requirements Directory](docs/requirements/)

---

## 1. Engineering Standards

- Strictly follow [Development Guide](docs/dev/dev-guide.md) for layering, dependency boundaries, Rust/frontend conventions, and pre-commit verification gates (`cargo test`, `cargo build --release`, `sh -n`):
  - Use `{param}` and `/{*path}` for `axum 0.8` route parameters; never use `:param`.
  - Disable default OpenSSL features for `reqwest` and use `rustls-tls`; use `bundled` static linking with WAL mode for `rusqlite`.
  - Never write cache or temporary transcoding files to the QTS `/tmp` RAM disk; keep all temporary files under `${DATA_DIR}/tmp/`.
  - Keep the scanner ignoring system directories such as `.@__thumb`, `@Recycle`, `#recycle`, and `@Recently-Snapshot` by default.
  - Upgrade and reinstall hooks must never delete the `${QPKG_DIR}/data/` user data directory.
  - Never commit `*.qpkg`, `*.db*`, plaintext passwords, or full tokens to Git, and never write credentials or tokens to logs.
  - Whenever Infuse / Plex / Admin APIs change, add or update end-to-end regression tests in [infuse_e2e.rs](tests/infuse_e2e.rs).
- Always verify the real data source, call chain, and owning layer before making changes, and fix issues in the owning layer. Never mask upstream defects with hardcoding or fallback display values.
- Any analysis of the reference package `PlexMediaServer-1.43.5.11079-b3b13e506-aarch64.qpkg` must remain read-only static analysis. Never execute the target binaries or leave unpacked files in the workspace.
- Write all Git commit messages in English following Conventional Commits (e.g., `feat: ...`, `fix: ...`, `docs: ...`, `refactor: ...`).

## 2. Documentation Standards

- **Documentation layout**: Keep all project documentation under `docs/` ([README.md](README.md) holds only onboarding instructions and an index). Do not create stray temporary `.md` files:
  - `docs/architecture/`: Layered system architecture, core flows, tech stack decisions, and QPKG build/release guides (e.g., `system-architecture.md`, `qpkg-release.md`).
  - `docs/dev/`: General engineering conventions, environment setup, common playbooks, and verification gates (e.g., `dev-guide.md`).
  - `docs/requirements/`: Feature requirements, technical investigations, design docs, implementation plans, and verification notes.
- **Requirement directory naming**:
  - Place each feature or study in its own subdirectory under `docs/requirements/<requirement-dir>/`.
  - **Format**: `YYYY-MM-DD-` + **at most 3 English words** (all-lowercase kebab-case; no non-ASCII/Chinese characters).
  - Standard abbreviations (such as `qpkg`, `api`, `plex`, `opt`, `auth`, `sync`, `hls`) are allowed and encouraged, e.g., `2026-12-20-plex-qpkg-study`, `2026-12-21-plex-core-replica`.
- **Files inside requirement directories**:
  - Omit the repeated date prefix; use **all-lowercase English kebab-case** with **at most 3 words** (excluding the file extension).
  - Use clear, semantic names. Recommended suffixes: `*-design.md` (design), `*-plan.md` (implementation plan), `*-api.md` / `*-contract.md` (API/contract), `*-analysis.md` (analysis), `*-verify.md` (verification).
- **Assets and relative links**:
  - Store requirement screenshots and static assets inside the corresponding requirement directory, following the same all-English, max-3-words rule (e.g., `infuse-error.png`).
  - Use **relative paths** for all internal doc links and image references (e.g., `./replica-plan.md`, `../../dev/dev-guide.md`). **Never hardcode machine-specific absolute paths** (`file:///` or `/Users/...`). When moving directories, renaming files, or updating architecture/release docs, verify and fix affected internal relative links.
