<div align="center">

<picture>
  <source media="(prefers-color-scheme: light)" srcset="./assets/logo-mark-light.svg" />
  <img src="./assets/logo-mark-dark.svg" alt="AIGate Logo" width="72" height="72" />
</picture>

# AIGate

**Single-Binary, Zero-DB Rust AI Multi-Protocol Gateway, Upstream & Pool Failover Engine, and Live Ops Console**

**English** | [简体中文](./README.zh-CN.md) | [繁體中文](./docs/i18n/README.zh-TW.md) | [日本語](./docs/i18n/README.ja.md) | [한국어](./docs/i18n/README.ko.md) | [Français](./docs/i18n/README.fr.md) | [Deutsch](./docs/i18n/README.de.md) | [Русский](./docs/i18n/README.ru.md) | [Tiếng Việt](./docs/i18n/README.vi.md)

[![Version v0.1.14](https://img.shields.io/badge/version-v0.1.14-111827)](https://github.com/yukkcat/aigate/releases/tag/v0.1.14)
[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)](https://www.rust-lang.org/)
[![Vue 3](https://img.shields.io/badge/Vue%203-ECharts-42b883?logo=vuedotjs)](https://vuejs.org/)
[![Zero-DB](https://img.shields.io/badge/Zero--DB-In--Memory-10b981)](#core-capabilities--architecture)
[![Zero-Drop](https://img.shields.io/badge/Hot%20Swap-Zero--Drop-3b82f6)](#zero-drop-production-upgrade-so_reuseport)
[![i18n](https://img.shields.io/badge/i18n-9%20Langs-6366f1)](#ui-showcase)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)

<p align="center">
  <a href="https://github.com/yukkcat/aigate/releases/tag/v0.1.14">v0.1.14 Release</a>
  &nbsp;|&nbsp; <a href="./CHANGELOG.md">Changelog</a>
  &nbsp;|&nbsp; <a href="./docs/DEVELOPMENT.md">Documentation</a>
</p>

<br />

<img src="./docs/screenshots/en/dashboard-dark.png" alt="AIGate Operations Console (Dark)" width="100%" />

</div>

---

## Highlights

**AIGate** unifies multimodal protocol normalization, ordered multi-tier failover, upstream balance & account-pool telemetry, multi-image `n` fan-out & output capping, zero-OOM streaming media solidification, content safety guards, and real-time observability inside a **single self-contained Rust binary** with an embedded Vue 3 + ECharts console and **zero external database dependency**.

| Capability | Highlights |
| :--- | :--- |
| **Deployment Footprint** | **Single Rust binary** + embedded single-file SPA, zero external database, flat low RAM usage |
| **Protocol Compatibility** | **OpenAI Full `/v1/*` + Gemini Native + Veo + Native Async Tasks + Declarative TOML Adapter** |
| **Unified Gateway Workspace** | **Forwarding Routes, Upstream Channels & Account Pools, and Protocol Rules** managed in one hot-reload workspace with **single-source-of-truth credential & `modelMap` inheritance** and **per-route timeout (`30s-1800s`)** |
| **Upstream Balance & Pool Telemetry** | **Live New-API (API Key + optional Personal Wallet) & Sub2API balance monitoring**, strict ASCII key validation, 1-click upstream `/v1/models` fetch, low-balance alerts, and **declarative JSON account-pool rendering** (`aigate-pool-v2` or custom JSONPath mapping with live slot concurrency) |
| **Ordered Multi-Tier Failover** | **Cascading `#1 -> #2 -> #3` failover chains** with free-slot load balancing, per-node model remapping, model allowlists, and **2K/4K/8K pixel-shrink detection & redraw** |
| **Multi-Image Batching & Billing Guard** | **Global `n=1..20` parallel fan-out (default `10`)**, automatic **Gemini `thought: true` draft filtering**, and **strict `requested_n` output capping** so upstream drafts never over-bill downstream callers |
| **Zero-Leak Media & Video Pipeline** | **Zero-OOM streaming**: Local `64KB` `206 Range` or **8MB S3/R2 Multipart Upload**, plus automatic rehosting & scrubbing of embedded upstream image URLs across JSON, Markdown, and Gemini `text` parts |
| **Upgrades & Observability** | **Kernel `SO_REUSEPORT` zero-drop hot swap** (`0ms` outage, `300s` drain), **read-only New-API & Sub2API site log poller** (with gap self-healing & live group concurrency), and optional isolated public `/status` page |

---

## UI Showcase

<table>
  <tr>
    <td width="50%">
      <strong>Gateway Workspace: Forwarding Routes &amp; Multi-Tier Failover</strong><br />
      <img src="./docs/screenshots/en/gateway-routes-dark.png" alt="AIGate Forwarding Routes & Failover" width="100%" />
    </td>
    <td width="50%">
      <strong>Gateway Workspace: Upstream Balances &amp; Declarative Account Pools</strong><br />
      <img src="./docs/screenshots/en/gateway-upstreams-dark.png" alt="AIGate Upstream Balances & Account Pools" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>Operations Console (Light Mode, Card View)</strong><br />
      <img src="./docs/screenshots/en/dashboard-light.png" alt="AIGate Operations Console Light" width="100%" />
    </td>
    <td width="50%">
      <strong>Public Isolated Status Page (<code>/status</code> Guest Mode)</strong><br />
      <img src="./docs/screenshots/en/status-public.png" alt="AIGate Public Status Page" width="100%" />
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <strong>Responsive Mobile Console (Live Overview / Forwarding Routes / Upstream Balances &amp; Account Pools)</strong><br />
      <img src="./docs/screenshots/en/mobile-showcase.png" alt="AIGate Mobile Responsive Console" width="100%" />
    </td>
  </tr>
</table>

- **9-Language Native i18n**: Supports `en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `fr`, `de`, `ru`, and `vi` with automatic browser locale matching.
- **Responsive Desktop & Native iOS Mobile Layout**: Switch seamlessly between **Card View** and **Table View** on Overview, Forwarding Routes, and Upstream Channels with natural full-page scrolling, tabular number alignment, color-coded `2xx/400/451/429/5xx` status pills, and a frosted iOS bottom tab bar on mobile (`<= 820px`).
- **System / Light / Dark Theme**: Injected before first paint for zero flash.
- **Release Center & 1-Click Zero-Drop Update**: Click the version pill in the navbar to read categorized GitHub Release notes, or opt into `SELF_UPDATE_ENABLED=true` to run `SO_REUSEPORT` zero-drop container upgrades straight from the browser.

---

## System Architecture

```mermaid
flowchart LR
    Client["Clients / New-API / Sub2API / SDKs"] --> Listener["Gateway Listener (SO_REUSEPORT)"]
    Listener --> Guard["Two-Stage Content Guard (<1ms Local + Optional AI)"]
    Guard --> Adapter["Multi-Protocol Adapter & Declarative TOML Engine"]
    Adapter --> Fanout["Global n-Batch Fan-Out (n=1..20 -> Parallel n=1 + n-Cap)"]
    Fanout --> Router["Route Scheduler, Shrink Inspector & #1->#2->#3 Failover Chain"]
    Router --> Primary["Primary Upstreams (OpenAI / Gemini / Video)"]
    Router --> Pools["Monitored Upstreams & Self-Hosted Account Pools"]
    Primary --> Media["Zero-OOM Media Rehoster & Thought-Draft Filter (Local / S3 / R2)"]
    Pools --> Media
    Media --> Scrubber["Zero-Leak URL Rewriter, Fault Masker & Safety Normalizer"]
    Scrubber --> Client

    Poller["Read-Only New-API & Sub2API Log Poller + Balance & Pool Prober"] --> Ring["In-Memory 1440m Ring Buffer + DashMap"]
    Router -.-> Ring
    Ring --> Cache["Gzip + 5s Pre-Serialized Snapshot Cache"]
    Cache --> Console["Embedded Vue 3 + ECharts Console (/ops/dashboard & /status)"]
    Ring --> Alerts["Deduplicated Feishu Ops & Low-Balance Alerts"]
```

---

## Core Capabilities & Architecture

### 1. Unified Gateway Workspace (`Routes | Upstream Channels | Protocol Rules`)

- **Forwarding Routes**: Bind any route prefix (such as `/openai` or `/gemini`) to registered **Upstream Channels** (`primary_pools`, automatically inheriting API keys, `modelMap`, and protocol semantics) or a custom origin URL; toggle failover and **2K/4K/8K pixel-shrink redraw** in one click, set optional per-route `timeout_sec` (`30s-1800s`), and chain `#1 -> #2 -> #3` backup tiers with model allowlists, custom retry/abort status codes & error keywords, and per-route overrides.
- **Upstream Channels & Balance Telemetry**:
  - **`new-api`**: Always stores the forwarding API key (`sk-...`) cleanly with strict ASCII key validation, 2-column visual `modelMap` editor + 1-click `/v1/models` fetch, plus an optional collapsible **Personal Wallet Monitor** (`System Access Token` + `New-Api-User` via `/api/user/self`) and low-balance alert thresholds.
  - **`sub2api`**: Monitors Sub2API nodes across both quota-limited and wallet modes (`/v1/usage`), tracking remaining balance, today's spend, and total usage.
  - **`relay-only`**: Lightweight connectivity probe and live request telemetry (success rate, P95/peak latency, status breakdown) without balance polling.
- **Declarative Account-Pool Rendering**:
  - **`standard-json` (`aigate-pool-v2`)**: Self-hosted account pools return a declarative `display` JSON block (`badge`, `progress`, `metrics`, `rows`) rendered natively on both cards and table views, including live slot concurrency (`in_flight / limit`).
  - **`custom-json`**: Map any existing JSON status endpoint via dot-notation paths (`online_accounts`, `total_accounts`, `concurrency_used`, `concurrency_limit`, and custom metric rows) without modifying your pool service.

### 2. Protocol Coverage & Billing Integrity

| Surface | Supported Capabilities |
| :--- | :--- |
| **OpenAI Full `/v1/*`** | Covers `/v1/images/*` (JSON & zero-copy Multipart), `/v1/chat/completions`, `/v1/responses` (SSE & non-streaming), `/v1/videos` (zero-copy `/content` HTTP `206` range streaming), `/v1/audio/*`, `/v1/embeddings`, and `/v1/moderations`. Rules with `bridge_chat_to_images = true` deterministically convert Chat/Responses into image calls; `false` passes native multimodal chat/Codex traffic straight through |
| **Gemini Native, Interactions & Video** | Covers `:generateContent`, `:streamGenerateContent` (multi-image, PDF, MP4, YouTube URLs, native 1K-8K `imageConfig`, transparent multi-layer PNG/SVG), `/v1beta/interactions` (with multi-pool sticky session binding), `/upload/v1beta/files`, and `:predictLongRunning` + `/v1beta/operations/{id}` video operations (with bidirectional OpenAI `/v1/videos` conversion). `gemini-dual` unifies Gemini Native, OpenAI `/v1/images/*`, `/v1/chat/completions`, `/v1/responses`, `/v1/videos`, and async `/v1/images/tasks` on a single prefix |
| **Thought-Draft Filter & `n`-Cap** | Automatically excludes Gemini `"thought": true` intermediate scratchpad images (preventing both over-billing and false 2K/4K shrink alerts) and caps returned `data[]` to `requested_n` (keeping final rendered outputs while preserving explicit `svg_layering` / `background=transparent` multi-layer outputs) |
| **Zero-Leak Media Rehosting** | Rehosts generated images (`b64_json`, `inlineData`, `fileData`, Markdown image links, and trailing Gemini `text` mirror URLs) to your own R2/S3 bucket or local `/f/{key}` CDN so upstream storage domains never leak to downstream clients |
| **Async Tasks & New-API Plugins** | Built-in disk-backed async task engine (`POST /v1/images/tasks`, `GET /v1/images/tasks/{id}`) plus 3 companion New-API plugins ([Plugin Setup Guide](./plugins/new-api/README.md)) |
| **Declarative TOML Rules** | 6 pure standard rules in `./rules/*.toml` (`openai-image`, `gemini-dual`, `video-standard`, `gemini-video`, `openai-standard`, `gemini-standard`) + third-party JSON, `[image_async]`, and `[video_async]` templates in `./examples/rules/*.toml`, with live custom rule cloning & editing in the Web UI |

<details>
<summary><strong>Engineering Implementation Details (For Developers)</strong></summary>

- **Zero-DB Telemetry Engine**: `DashMap` + atomic counters + 1440-minute columnar ring buffer with async JSON snapshots. `/ops/stats` builds off-loop in `spawn_blocking`, pre-serializes into shared `Bytes` cached for 5 seconds, and serves via `tower-http` Gzip (~10x smaller payload).
- **Read-Only New-API & Sub2API Dual-Ecosystem Poller**: Natively polls vanilla New-API (`/api/log/`, `/api/log/export`, `/api/group/`, `/api/task` with minute-gap self-healing) and Sub2API (`/api/v1/admin/usage`, `/api/v1/admin/ops/errors`, `/api/v1/admin/groups/all`, `/api/v1/admin/ops/concurrency` via `admin-...` or scoped `adm_sc_...` keys), automatically excluding downstream customer wallet/rate-limit rejections from upstream fault alerts.
- **Two-Stage Content Guard & Custom Safety Response**: Stage 1 checks local keywords/regex in `<1ms`; Stage 2 optionally calls external AI moderation (`Chat SAFE/BLOCK` or `/v1/moderations`, 5m SHA-256 cache, `Fail-Open`, inline tester). Customize safety HTTP status (`400-499`, default `451`) and message live; tagged via `x-aigate-safety: blocked` so effective success rate stays unpolluted. Upstream billing/quota errors mask cleanly to `HTTP 503` with deduplicated Feishu alerts.

</details>

---

## Configuration Boundary

| Layer | Responsibility | Where to Edit |
| :--- | :--- | :--- |
| **Bootstrap Core** (`.env`) | Listening ports (`PORT`, `MONITOR_PORT`), `DATA_DIR`, `OPS_PASSWORD`, `BRIDGE_SECRET`, and optional self-update flags | Copy [.env.example](./.env.example) to `.env` once at startup |
| **Runtime Operations** (Web UI) | Forwarding routes, `#1 -> #2 -> #3` failover chains, upstream balance nodes & custom JSON account pools, TOML protocol rules, global `n=1..20` fan-out, global upstream timeout (default `10m / 600s`), Local vs S3/R2 storage, 2-stage content guard, New-API monitor sites, and Feishu alerts | Live in **Web Console** (`/ops/dashboard`) with instant hot reload, or declaratively in [config.example.toml](./config.example.toml) |

---

## Quick Start

### Option 1: Prebuilt Multi-Arch Image (Recommended, `linux/amd64` & `linux/arm64`)

```bash
git clone https://github.com/yukkcat/aigate.git
cd aigate
cp .env.example .env
mkdir -p data && cp config.example.toml data/config.toml
docker compose pull && docker compose up -d
```

### Option 2: Build from Source

```bash
docker compose up -d --build
```

> Tip: Adjust `PORT` (default `18787`) and `MONITOR_PORT` (default `18788`) in `.env` to match your reverse proxy setup. Bare-metal runs load `./config.toml` or `./data/config.toml`; Docker Compose mounts `./data:/app/data`.

- **Gateway Endpoint**: `http://127.0.0.1:18787`
- **Operations Console (Admin)**: `http://127.0.0.1:18788/ops/dashboard`
- **Public Status Page (Optional, Guest Mode)**: `http://127.0.0.1:18788/status`

---

## Zero-Drop Production Upgrade (`SO_REUSEPORT`)

- **Web UI 1-Click Update (Opt-In)**: Set a strong `OPS_PASSWORD` (`>= 8` chars, non-default) and `SELF_UPDATE_ENABLED=true` in `.env`, uncomment the `/var/run/docker.sock` mount in [docker-compose.yml](./docker-compose.yml), then click the version badge in the console navbar to upgrade with zero downtime.
  > Security note: Mounting `/var/run/docker.sock` grants host Docker control. Enable Web UI self-update only with a strong `OPS_PASSWORD` on a trusted admin network; for strict container isolation, omit `docker.sock` and use the CLI script below.
- **CLI Script Upgrade**:

```bash
docker compose pull
CONTAINER_NAME=aigate SERVICE_NAME=aigate AIGATE_IMAGE_TAG=v0.1.14 EXPECTED_VERSION=0.1.14 ./scripts/zero-drop-deploy.sh
```

The script verifies live container overlap (`old_running=true, new_running=true`), confirms `reuseport=true` and `/healthz`, rolls back automatically on failure, and drains in-flight requests for up to `300s`.

---

## AI Agent Skill

Let your coding agent (Claude Code, Codex, Cursor, Antigravity, etc.) deploy AIGate, write custom TOML protocol rules, configure upstream balance nodes & custom JSON pools, wire New-API plugins, and execute safe `SO_REUSEPORT` zero-drop upgrades automatically:

```bash
npx skills add yukkcat/aigate
```

Skill specification: [skills/aigate/SKILL.md](./skills/aigate/SKILL.md).

---

## Development & Contributing

```bash
# Build embedded Vue 3 + ECharts single-file console
cd web && npm install && npm run build

# Run full Rust unit & end-to-end test suite (90 tests)
cd .. && cargo test --locked
```

For repository architecture, declarative TOML rule authoring, New-API companion plugin packaging, and multi-arch CI pipelines, see the [Development & Contributing Guide](./docs/DEVELOPMENT.md).

## Contact & Community

- **QQ Group**: [AiGate Group (1103851046)](https://qm.qq.com/q/L0I8BEaqas)
- **Community Support**: [Linux.do](https://linux.do)
- **Bug Reports & Feature Requests**: Open a ticket in [GitHub Issues](https://github.com/yukkcat/aigate/issues)
- **Rules & Deployment Sharing**: Join [GitHub Discussions](https://github.com/yukkcat/aigate/discussions) to share custom TOML adapter templates and pool mappings
- **New-API Plugin Marketplace Source**: Add `https://raw.githubusercontent.com/yukkcat/aigate/main/plugins/marketplace/index.json` in New-API (**Task Plugins -> Marketplace**) for 1-click installation and updates

## Contributors

<a href="https://github.com/yukkcat/aigate/graphs/contributors">
  <img alt="AIGate Contributors" src="https://contrib.rocks/image?repo=yukkcat/aigate" />
</a>

## License

Released under the [Apache-2.0 License](./LICENSE). Free for personal, open-source, and commercial use.
