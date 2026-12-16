---
translations:
  zh-CN: README.zh-CN.md
---
# AIGate Async Video

Exposes standard OpenAI asynchronous video endpoints (`POST /v1/videos`, `GET /v1/videos/:task_id`, `GET /v1/videos/:task_id/content`) backed by [AIGate](https://github.com/yukkcat/aigate).

Supports local multipart reference uploads bridged via AIGate `/relay`, optional 24-hour R2 or local `/f/*` video solidification with HTTP Range streaming, duration/resolution usage reporting, and automatic refund on failure.

## Setup

1. Deploy [AIGate](https://github.com/yukkcat/aigate) and configure a video channel prefix (for example `/openai` or a custom `[video_async]` TOML rule prefix).
2. Install **AIGate Async Video** from the marketplace.
3. Create a **Task Plugin** channel (type 61) bound to `aigate-async-video`, set **Base URL** to your AIGate channel prefix (default `http://127.0.0.1:18787/openai`), and enter the upstream API key.
4. Optionally configure **AIGate Relay URL** (`relayUrl`), **BRIDGE_SECRET** (`bridgeToken`), and **Upstream Origin Override** (`upstreamOrigin`) in channel plugin settings.
5. Configure per-model billing expressions using `u("seconds")` and `u("resolution")`.

## Endpoints

- `POST /v1/videos`: Submit a text-to-video or image/video-reference generation job.
- `GET /v1/videos/:task_id`: Poll task progress and retrieve final video metadata.
- `GET /v1/videos/:task_id/content`: Stream the generated MP4 with HTTP `206 Partial Content` range support.

## Limits

- Default `allowedHosts` allows `127.0.0.1` and `127.0.0.1:18787`; adjust host configuration if AIGate runs on another host.
- Upload limits: 30 MB per image, 100 MB per video, 20 MB per audio, 100 MB total per request.
