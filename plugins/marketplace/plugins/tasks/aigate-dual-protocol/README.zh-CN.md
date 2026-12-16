# AIGate 双协议直通

通过单个 New-API 渠道同时承接 **Gemini 原生协议**（`:generateContent`、`:streamGenerateContent`）与 **OpenAI 画图/对话协议**（`/v1/images/generations`、`/v1/images/edits`、`/v1/chat/completions`），后端对接 [AIGate](https://github.com/yukkcat/aigate) 多协议兼容网关。

所有路由均通过 `meta.relay` 与 `pass_through_body_enabled: true` 声明，热路径完全在 New-API 原生 Go 引擎执行，零 JS 虚拟机开销，上新模型或扩展参数无需改动插件。

## 配置步骤

1. 启动 [AIGate](https://github.com/yukkcat/aigate) 并配置双协议入口前缀（如 `/gemini`）。
2. 在插件市场安装 **AIGate 双协议直通**。
3. 新建 **任务插件** 类型渠道（type 61），绑定 `aigate-dual-protocol`。
4. 将 **Base URL** 填为 AIGate 渠道前缀（默认 `http://127.0.0.1:18787/gemini`），填写对应上游 API Key。
5. 在渠道模型列表添加需要对外暴露的模型名即可。

## 支持接口

- `POST /v1beta/models/{model}:generateContent`
- `POST /v1beta/models/{model}:streamGenerateContent`
- `POST /v1/models/{model}:generateContent`
- `POST /v1/models/{model}:streamGenerateContent`
- `POST /v1/images/generations`
- `POST /v1/images/edits`
- `POST /v1/chat/completions`

## 使用限制

- 需要可连通的 AIGate 网关实例并配置对应路由前缀。
- 请求体整包透传，完整保留 8K 分辨率档位、透明底与 Multipart 文件上传参数。
