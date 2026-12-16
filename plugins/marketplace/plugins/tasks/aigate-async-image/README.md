---
translations:
  zh-CN: README.zh-CN.md
---
# AIGate Async Image

Exposes unified asynchronous image generation and multimodal editing endpoints (`POST /v1/images/tasks` and `GET /v1/images/tasks/:task_id`) backed by [AIGate](https://github.com/yukkcat/aigate)'s `/async-image/*` task engine.

Supports multi-image `n` fan-out, multipart file uploads, resolution-tier billing (`1k`, `2k`, `4k`, `8k`), and automatic refund on task failure.

## Setup

1. Deploy [AIGate](https://github.com/yukkcat/aigate) and configure your image channel prefixes (for example `/gemini` or `/openai`).
2. Install **AIGate Async Image** from the marketplace.
3. Create a **Task Plugin** channel (type 61) bound to `aigate-async-image`, set **Base URL** to your AIGate origin (default `http://127.0.0.1:18787`), and enter the upstream API key.
4. Optionally set **AIGate Channel Prefix** (`route`), **Bridge Secret** (`bridgeToken`), and **Upstream Origin Override** (`upstreamOrigin`) in channel plugin settings.
5. Configure per-model billing expressions using `u("image_count")` and `u("resolution_tier")`.

## Endpoints

- `POST /v1/images/tasks`: Submit an async image generation or edit job (JSON or `multipart/form-data`).
- `GET /v1/images/tasks/:task_id`: Poll task progress and retrieve generated image URLs or Base64 outputs.

## Limits

- Default `allowedHosts` allows `127.0.0.1` and `127.0.0.1:18787`; for cross-host AIGate deployments, update the channel Base URL host and allowlist as required by your gateway.
- Upload limits: 50 MB per file, 100 MB total per request, up to `n = 10` images per task.
