---
name: aigate
description: Deploy, configure, troubleshoot, and extend AIGate (single-binary zero-DB Rust AI multi-protocol gateway, upstream balance & account-pool failover engine, and New-API ops console). Use when setting up AIGate with Docker Compose, managing forwarding routes and ordered multi-tier failover chains, connecting New-API/Sub2API balance nodes or declarative JSON account pools, writing TOML image/video adapter rules, wiring New-API companion plugins, or performing zero-drop SO_REUSEPORT upgrades.
---

# AIGate Operator & Integration Skill

Use this skill whenever helping a user deploy, configure, integrate, or upgrade **AIGate** (`https://github.com/yukkcat/aigate`).

## 1. Core Architecture & Ports

AIGate is a single-binary Rust server with an embedded Vue 3 + ECharts console and **zero external database dependency**:
- **Gateway Listener** (`PORT`, default `18787`): Multi-protocol AI relay (`/openai/v1/*`, `/gemini/v1beta/*`, `/v1/images/tasks`, custom route prefixes) and local media streaming (`/f/{key}` with HTTP `206 Partial Content`).
- **Ops Console & Monitor** (`MONITOR_PORT`, default `18788`): Admin console (`/ops/dashboard`), optional isolated public status page (`/status`), health endpoint (`/healthz`), read-only New-API poller (`/api/log/`, `/api/log/export`, `/api/group/`, `/api/task`), and upstream balance / account-pool prober.
- **Direct Peer Listener** (`DIRECT_PEER_PORT`, default `18780`): Optional peer/cross-host direct relay listener.
- **Configuration Split**:
  - `.env` holds ONLY cold-start essentials (`PORT`, `MONITOR_PORT`, `DATA_DIR`, `OPS_PASSWORD`, `BRIDGE_SECRET`, optional `SELF_UPDATE_ENABLED=true`).
  - Everything else (forwarding routes, `#1 -> #2 -> #3` failover chains, 2K/4K/8K pixel-shrink redraw, upstream balance nodes, declarative JSON account pools, TOML protocol rules, global `n=1..20` multi-image fan-out, Local vs S3/R2 storage, 2-stage content safety guard, New-API monitor sites, and Feishu alerts) hot-reloads live in `/ops/dashboard` (**Gateway** workspace & **Settings**) with zero restart.

## 2. Deployment & 1-Click Zero-Drop Self-Update

Standard multi-arch (`linux/amd64` & `linux/arm64`) deployment:

```bash
git clone https://github.com/yukkcat/aigate.git
cd aigate
cp .env.example .env
# Edit OPS_PASSWORD and BRIDGE_SECRET in .env
docker compose pull && docker compose up -d
```

To enable **1-click `SO_REUSEPORT` zero-drop updates** inside the Web UI (requires a strong non-default `OPS_PASSWORD` of at least 8 characters):
1. Set a strong `OPS_PASSWORD` and `SELF_UPDATE_ENABLED=true` in `.env`.
2. Uncomment `- /var/run/docker.sock:/var/run/docker.sock` in `docker-compose.yml` (must keep `network_mode: host`; omit `docker.sock` and use the CLI script below if strict container isolation is preferred).

### Mandatory Zero-Drop Upgrade Rule (CLI)

**NEVER** run `docker stop` or `docker restart` on a live AIGate container before launching the replacement. Stopping first closes the listening socket while slow image/video requests drain for up to `300s`, causing `ECONNREFUSED` errors for new traffic.

Always use overlapping start-new-before-stop-old handoff via `./scripts/zero-drop-deploy.sh`:

```bash
docker compose pull
CONTAINER_NAME=aigate SERVICE_NAME=aigate AIGATE_IMAGE_TAG=v0.1.1 EXPECTED_VERSION=0.1.1 ./scripts/zero-drop-deploy.sh
```

The script renames the running container without stopping it, starts the new container in a fresh Compose project slot (`-p`), verifies `old_running=true && new_running=true`, `reuseport=true`, and target `/healthz`, and only then gracefully drains the old container (`-t 300`).

## 3. Unified Gateway Workspace (`Forwarding Routes | Upstream Nodes | Protocol Rules`)

- **Forwarding Routes**: Each route binds a URL prefix (e.g. `/openai`, `/gemini`) to a primary upstream or account pool, exposes quick toggles for **Failover** and **2K/4K/8K Shrink Redraw**, and supports an ordered `#1 -> #2 -> #3` failover chain (free-slot load balancing within a tier, strict ordered cascade across tiers, per-tier model allowlists, status triggers, and per-node model remapping).
- **Upstream Nodes & Account Pools (`provider`)**:
  - `new-api`: Live balance + probe via `sk-` API key quota OR Personal Account Wallet (`System Access Token` + `api_user_id` querying `/api/user/self`), plus low-balance alerts.
  - `sub2api`: Live `/v1/usage` balance + probe supporting both quota and wallet modes.
  - `relay-only`: Connectivity probe and live request telemetry without balance queries.
  - `standard-json` (`aigate-pool-v2`): Self-hosted account pools exposing declarative `display` (`badge`, `progress`, `metrics`, `rows`) and live slot concurrency.
  - `custom-json`: Maps arbitrary JSON pool endpoints via dot-notation paths.
- **Protocol Rules (`./rules/*.toml`)**:
  Built-in standard rules: `openai-image`, `gemini-dual`, `video-standard`, `openai-standard`, `gemini-standard` (plus vendor adapter examples in `./examples/rules/*.toml`). Clone or edit live in **Gateway -> Protocol Rules** to wrap custom third-party image (`[compat]`, including `model_map` and `gemini_extended_config`) or async video (`[video_async]`) APIs without editing Rust code.

## 4. Integrating with New-API

- **Standard Sync OpenAI / Failover / Guard**: Create a standard OpenAI channel in New-API and set `Base URL` to `http://127.0.0.1:18787/<prefix>` (or your reverse-proxy domain / peer IP when cross-host).
- **Companion Plugins (1-Click Marketplace Install)**:
  In New-API Admin -> **Task Plugins -> Marketplace -> Manage Sources**, add:
  ```text
  https://raw.githubusercontent.com/yukkcat/aigate/main/plugins/marketplace/index.json
  ```
  1. `aigate-dual-protocol`: Zero-JS native Go passthrough serving both Gemini (`:generateContent` / `:streamGenerateContent`) and OpenAI (`/v1/images/*`, `/v1/chat/completions`) from one channel (`Base URL`: `http://127.0.0.1:18787/gemini`).
  2. `aigate-async-image`: Unified `POST /v1/images/tasks` and `GET /v1/images/tasks/:task_id` with `image_count` / `resolution_tier` billing and auto-refund on failure.
  3. `aigate-async-video`: Standard OpenAI `POST /v1/videos`, `GET /v1/videos/:task_id`, and `GET /v1/videos/:task_id/content` with `/relay` multipart bridging and auto-refund on failure.
- **Read-Only Dashboard Monitoring**:
  In **Settings -> Sites & Alerts**, add your New-API site origin, admin `user_id`, and read-only System Access Token. AIGate polls `/api/log/`, `/api/log/export`, `/api/group/`, and `/api/task` without double-counting.

## 5. Key Operational Protections & Verification

- **Gemini Thought-Draft Filter & `n`-Cap**: AIGate automatically skips Gemini `"thought": true` draft images (avoiding false shrink alerts and over-billing) and caps output `data[]` to `requested_n` (preserving explicit `svg_layering` / `background=transparent` multi-layer outputs).
- **Zero-Leak Media Rehosting**: Rehosts generated images across `b64_json`, `inlineData`, `fileData`, Markdown image links, and trailing Gemini `text` mirror URLs to Local (`/f/{key}`) or S3 / Cloudflare R2 so upstream domains never leak.
- **Health Check**:
  ```bash
  curl -fsS http://127.0.0.1:18788/healthz
  ```
  Verify `"ok": true` and `"version"` matches your target release.
