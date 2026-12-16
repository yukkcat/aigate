# AIGate 异步画图

对接 [AIGate](https://github.com/yukkcat/aigate) 内置异步任务引擎（`/async-image/*`），在 New-API 上提供统一的 `POST /v1/images/tasks` 提交与 `GET /v1/images/tasks/:task_id` 轮询接口。

支持 `n` 批量并发出图、本地 Multipart 多图与多模态文件上传、按实际成功张数与分辨率档位（`1k` / `2k` / `4k` / `8k`）计费，以及任务失败自动退费。

## 配置步骤

1. 启动 [AIGate](https://github.com/yukkcat/aigate) 并配置对应画图渠道前缀（如 `/gemini` 或 `/openai`）。
2. 在插件市场安装 **AIGate 异步画图**。
3. 新建 **任务插件** 类型渠道（type 61），绑定 `aigate-async-image`，将 **Base URL** 设为 AIGate 地址（默认 `http://127.0.0.1:18787`），填入上游 API Key。
4. 按需在渠道插件配置中填写 **AIGate 渠道前缀**（`route`）、**网关 BRIDGE_SECRET**（`bridgeToken`）与 **动态上游地址覆盖**（`upstreamOrigin`）。
5. 按需在定价设置中使用 `u("image_count")` 与 `u("resolution_tier")` 配置按张或按档位计费表达式。

## 接口列表

- `POST /v1/images/tasks`：提交异步文生图或改图任务（支持 JSON 与 `multipart/form-data`）。
- `GET /v1/images/tasks/:task_id`：轮询任务进度并获取生成的图片外链或 Base64 结果。

## 使用限制

- 默认 `allowedHosts` 仅放行 `127.0.0.1` 与 `127.0.0.1:18787`；跨机部署时请确认目标网关主机已在放行范围内。
- 单文件上传上限 50 MB、单次请求总计上限 100 MB、单任务最多请求 `n = 10` 张图。
