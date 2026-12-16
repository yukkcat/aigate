---
changelogVersion: 1
plugin: "aigate-async-video"
version: "1.0.1"
locale: "en"
translations:
  zh-CN: "CHANGELOG.zh-CN.md"
---
# Changelog

## [1.0.1]

### Added

- Expose standard OpenAI video endpoints (`POST /v1/videos`, `GET /v1/videos/:task_id`, `GET /v1/videos/:task_id/content`) backed by AIGate.
- Support local multipart reference uploads via AIGate `/relay`, HTTP range video content streaming, and usage reporting for `seconds` and `resolution` (`480p`, `720p`, `1080p`, `4k`).
