# Development & Contributing Guide

[简体中文](./DEVELOPMENT.zh-CN.md) | **English**

Thank you for contributing to **AIGate**! This guide covers local setup, repository architecture, testing, declarative TOML rule authoring, upstream/pool polling extensions, and New-API companion plugin packaging.

---

## 1. Prerequisites

- **Rust**: Stable toolchain (Edition 2021)
- **Node.js**: 20+ (only required when editing the embedded Vue 3 console under `web/`)
- **Docker**: 24+ with Compose V2 (`docker compose`) for multi-arch container builds and `SO_REUSEPORT` handoff testing

---

## 2. Repository Layout

```text
aigate/
├── src/
│   ├── main.rs               # Binary entry & SO_REUSEPORT listeners (:18787 / :18780 / :18788)
│   ├── config.rs             # RuntimeControls, routes, failover chains, pools, scrubbing & fault detection
│   ├── rules.rs              # Declarative TOML rule engine ([compat], [video_async], [failover])
│   ├── media.rs              # Zero-copy multipart parser & MIME/dimension sniffing
│   ├── moderation.rs         # 2-stage content safety guard (<1ms local + optional AI review)
│   ├── r2.rs                 # Local disk / S3 / Cloudflare R2 streaming & 8MB multipart storage
│   ├── tasks.rs              # Disk-backed native async image task store
│   ├── relay/
│   │   ├── banana.rs         # Gemini dual-protocol relay, thought-draft filter, n-cap & zero-leak URL rewriter
│   │   ├── oai.rs            # OpenAI full /v1/* relay, adaptive bridging, n-batch fan-out & n-cap
│   │   ├── cdn.rs            # Async image submit/poll & media delivery
│   │   └── video_adapter.rs  # Declarative [video_async] -> OpenAI /v1/videos adapter
│   └── ops/
│       ├── mod.rs            # Ops API, 1440m columnar ring buffer, Gzip snapshot cache & node telemetry
│       ├── newapi.rs         # Read-only New-API /api/log, /api/log/export, /api/group & /api/task poller
│       ├── poller.rs         # Upstream balance (New-API / Sub2API) & declarative JSON pool prober
│       ├── feishu.rs         # Deduplicated Feishu ops & low-balance alert cards
│       └── updater.rs        # Docker Unix socket SO_REUSEPORT zero-drop self-updater
├── web/                      # Embedded Vue 3 + Vite + ECharts single-file console (9 locales)
├── rules/                    # 5 official standard declarative TOML protocol rules
├── examples/                 # Vendor rule templates (examples/rules/*.toml) & pool mapping presets
├── plugins/
│   ├── new-api/              # Companion New-API JS plugins (source)
│   └── marketplace/          # Official-spec New-API third-party marketplace source (index.json)
├── skills/aigate/SKILL.md    # Installable AI Agent Skill (`npx skills add yukkcat/aigate`)
├── scripts/zero-drop-deploy.sh
└── tests/e2e_gateway.rs      # End-to-end integration test suite
```

---

## 3. Local Build & Test Workflow

### Frontend (Embedded Single-File SPA)

```bash
cd web
npm install
npm run build
```

This bundles Vue 3 + ECharts into `assets/dashboard.html`, which Rust embeds via `include_str!` at compile time.

### Backend (Rust Unit & E2E Tests)

```bash
# Run full unit + E2E test suite (63 tests)
cargo test --locked

# Build optimized release binary
cargo build --release --locked
```

### Run Locally

```bash
cp .env.example .env
cp config.example.toml config.toml
cargo run
```

---

## 4. Authoring Declarative TOML Rules & Account Pool Schemas

### Protocol Rules (`./rules/*.toml`)
Add a `.toml` file under `rules/` or clone and edit live in **Web Console -> Gateway -> Protocol Rules**:
- See [examples/rules/rule.example.toml](../examples/rules/rule.example.toml) for image `[compat]` options (`model_map`, `gemini_extended_config`, `size_map`, `rename_fields`, `inject_fields`, `response_image_paths`, `bridge_chat_to_images`).
- See [examples/rules/video-async-adapter.toml](../examples/rules/video-async-adapter.toml) for async video `[video_async]` mapping to OpenAI `/v1/videos`.

### Upstream & Account-Pool Providers (`[[pools]]`)
Configure live in **Web Console -> Gateway -> Upstream Nodes** or `config.toml`:
- `new-api`: Supports `sk-` token quota queries or Personal Account Wallet monitoring (`System Access Token` + `api_user_id` via `/api/user/self`).
- `sub2api`: Queries `/v1/usage` across both quota and wallet billing modes.
- `standard-json` (`aigate-pool-v2`): Self-hosted account pools expose declarative `display` (`badge`, `progress`, `metrics`, `rows`) and concurrency slot capacity (`in_flight / limit`); click **Spec Doc** inside the Upstream Node editor modal to copy the exact JSON contract.
- `custom-json`: Maps arbitrary JSON status APIs via dot-notation paths with zero backend changes.

---

## 5. Updating New-API Companion Plugins

When updating any plugin under `plugins/new-api/`:
1. Keep `meta.description` concise (`<= 80` columns) so marketplace list rows do not truncate.
2. Publish changes as a new immutable version directory under `plugins/marketplace/plugins/tasks/<key>/<version>/plugin.js` with bilingual `CHANGELOG.md` and `CHANGELOG.zh-CN.md`.
3. Validate compilation and regenerate `plugins/marketplace/index.json` using New-API's official `tools/pluginindex` (`go run . generate` & `go run . check`).

---

## 6. Release & CI Pipeline

- Pushing to `main` or tagging `vX.Y.Z` triggers `.github/workflows/docker-publish.yml`:
  1. `test`: Runs `cargo test --locked`.
  2. `build`: Parallel native builds on `ubuntu-latest` (`linux/amd64`) and `ubuntu-24.04-arm` (`linux/arm64`).
  3. `merge`: Merges multi-arch OCI manifest via `docker buildx imagetools create` and appends Docker pull & zero-drop instructions to the GitHub Release on `v*` tags.
- `BUILD_ID` binds automatically to `env!("CARGO_PKG_VERSION")`, so bumping `Cargo.toml` updates both binary metadata and `/healthz`.

---

## 7. PR Checklist

- [ ] `cd web && npm run build` succeeds with zero errors (when `web/` changed).
- [ ] `cargo test --locked` passes cleanly with zero compiler warnings.
- [ ] All 9 locale files in `web/src/i18n/` keep 100% key parity (when UI copy changed).
- [ ] No private domains, tokens, server IPs, or personal endpoints exist anywhere in the diff.
