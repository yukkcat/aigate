---
changelogVersion: 1
plugin: "aigate-async-video"
version: "1.0.1"
locale: "zh-CN"
---
# 更新日志

## [1.0.1]

### 新增

- 通过 AIGate 暴露标准 OpenAI 异步视频接口（`POST /v1/videos`、`GET /v1/videos/:task_id`、`GET /v1/videos/:task_id/content`）。
- 支持本地参考图/视频/音频经 `/relay` 桥接上传、HTTP 分片视频流播放，并上报 `seconds` 与 `resolution`（`480p` / `720p` / `1080p` / `4k`）用量。
