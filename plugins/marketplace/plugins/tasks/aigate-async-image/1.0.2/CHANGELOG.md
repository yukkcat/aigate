---
changelogVersion: 1
plugin: "aigate-async-image"
version: "1.0.2"
locale: "en"
translations:
  zh-CN: "CHANGELOG.zh-CN.md"
---
# Changelog

## [1.0.2]

### Added

- Submit and poll asynchronous image generation and multimodal editing tasks through `POST /v1/images/tasks` and `GET /v1/images/tasks/:task_id` via AIGate.
- Support JSON and `multipart/form-data` uploads, multi-image batch counts up to `n = 10`, and usage reporting for `image_count` and `resolution_tier` (`1k`, `2k`, `4k`, `8k`).
