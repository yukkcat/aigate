---
changelogVersion: 1
plugin: "aigate-async-image"
version: "1.0.2"
locale: "zh-CN"
---
# 更新日志

## [1.0.2]

### 新增

- 通过 AIGate 提供统一异步画图任务提交（`POST /v1/images/tasks`）与状态轮询（`GET /v1/images/tasks/:task_id`）。
- 支持 JSON 与 `multipart/form-data` 多模态文件上传、单任务最多 `n = 10` 张批量出图，并上报 `image_count` 与 `resolution_tier`（`1k` / `2k` / `4k` / `8k`）用量。
