# New-API Companion Plugins for AIGate

本目录提供与 AIGate 配套使用的三款 `New-API` (Plugin API v1) 原生插件，并在 [../marketplace/index.json](../marketplace/index.json) 提供第三方插件市场源，支持一键安装与更新。

## 一键接入 New-API 插件市场（推荐）

在 New-API 管理员后台进入 **任务插件 -> 插件市场 -> 管理插件源**，添加以下源地址即可可视化一键安装与更新全部 3 款插件：

```text
https://raw.githubusercontent.com/yukkcat/aigate/main/plugins/marketplace/index.json
```

## 插件清单

1. **`aigate-dual-protocol.js`（双协议零开销直通插件）**
   - 作用：让单个 `New-API` 渠道同时服务 **Gemini 原生协议** (`:generateContent` / `:streamGenerateContent`) 与 **OpenAI 协议** (`/v1/images/generations`、`/v1/images/edits`、`/v1/chat/completions`)。
   - 性能：纯声明式 `meta.relay` 路由表 + `pass_through_body_enabled: true`，请求热路径 100% 运行于 `New-API` 的 Go 转发引擎，零 JS 虚拟机开销，后续新增生图参数或上线新模型无需更新插件代码。
   - 渠道 Base URL 示例：
     - 本机回环直连：`http://127.0.0.1:18787/gemini`（Docker 桥接网络可填 `http://172.18.0.1:18787/gemini`）
     - 跨机纯 IP 直连（免 DNS 解析与反代绕行）：`http://<AIGATE_HOST_IP>:18787/gemini`

2. **`aigate-async-image.js`（统一异步生图与多模态改图任务插件）**
   - 作用：在 `New-API` 上暴露统一的 `POST /v1/images/tasks` 提交与 `GET /v1/images/tasks/:task_id` 轮询接口，对接 AIGate 的 `/async-image/*` 无数据库异步任务引擎。
   - 支持特性：`n > 1` 并发扇出生成、本地 `multipart/form-data` 多图/PDF/视频文件零落盘流式上传、无提示词超分/图层拆解/矢量分层、按实际成功出图张数与分辨率档位 (`1k` / `2k` / `4k` / `8k`) 结算、任务失败自动退费。
   - 注意：导入 `New-API` 后台前，若采用跨机纯 IP 直连，请将目标网关 IP:端口加入插件 `meta.allowedHosts` 数组中。

3. **`aigate-async-video.js`（统一 OpenAI `/v1/videos` 异步视频与 24h R2 固化任务插件）**
   - 作用：在 `New-API` 上暴露标准 `POST /v1/videos`、`GET /v1/videos/:task_id` 与 `GET /v1/videos/:task_id/content` 异步视频接口，对接 AIGate 网关渠道（如 `http://127.0.0.1:18787/openai`）。
   - 支持特性：本地参考图/视频/音频经 AIGate `/relay` 直传、成品 MP4 自动流式转存至 24h Cloudflare R2 或本地 `/f/*` 脱敏直链（含 HTTP `206` 断点拖动分片播放）、按时长与分辨率结算、任务失败自动退费。

## OpenAI Images 输入/输出 Token 统计说明

- 当客户端以 OpenAI `/v1/images/*` 协议调用 Gemini/Banana 系列模型时，AIGate 会自动将上游真实返回的 `usageMetadata` (`promptTokenCount` / `candidatesTokenCount`) 无损映射为标准 OpenAI `usage` (`input_tokens` / `output_tokens` / `total_tokens`)，`New-API` 日志会自动显示真实输入输出 Token。
- 对于不返回 `usage` 字段的第三方按次计费 (`UsePrice=true`) OpenAI 生图渠道，可在 `New-API` 渠道自定义请求头中添加 `X-Backfill-Usage: 1`（或在网关 `.env` 开启 `BACKFILL_IMAGE_USAGE=true`），由网关自动估算并补齐输入输出 Token 以便后台统计展示。
