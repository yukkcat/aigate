# AIGate 异步视频

对接 [AIGate](https://github.com/yukkcat/aigate) 网关与声明式异步视频适配引擎，在 New-API 上提供标准 OpenAI `POST /v1/videos`、`GET /v1/videos/:task_id` 与 `GET /v1/videos/:task_id/content` 接口。

支持本地参考图/视频/音频经 AIGate `/relay` 转外链、可选 24 小时 R2 或本地 `/f/*` 脱敏固化与 HTTP `206` 拖动分片播放、按时长与分辨率计费及失败自动退费。

## 配置步骤

1. 启动 [AIGate](https://github.com/yukkcat/aigate) 并配置视频渠道前缀（如 `/openai` 或自定义 `[video_async]` TOML 规则前缀）。
2. 在插件市场安装 **AIGate 异步视频**。
3. 新建 **任务插件** 类型渠道（type 61），绑定 `aigate-async-video`，将 **Base URL** 设为 AIGate 渠道前缀（默认 `http://127.0.0.1:18787/openai`），填入上游 API Key。
4. 按需在渠道插件配置中填写 **AIGate /relay 桥接地址**（`relayUrl`）、**网关 BRIDGE_SECRET**（`bridgeToken`）与 **动态上游地址覆盖**（`upstreamOrigin`）。
5. 按需在定价设置中使用 `u("seconds")` 与 `u("resolution")` 配置按秒或按分辨率档位计费表达式。

## 接口列表

- `POST /v1/videos`：提交文生视频或图/视频参考生成任务。
- `GET /v1/videos/:task_id`：轮询视频任务状态与最终元数据。
- `GET /v1/videos/:task_id/content`：流式拉取成品 MP4，支持 HTTP `206 Partial Content` 分片拖动。

## 使用限制

- 默认 `allowedHosts` 仅放行 `127.0.0.1` 与 `127.0.0.1:18787`；跨机部署时请确认目标网关主机配置。
- 上传大小限制：单图 30 MB、单视频 100 MB、单音频 20 MB、单次请求总计上限 100 MB。
