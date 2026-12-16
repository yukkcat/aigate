---
changelogVersion: 1
plugin: "aigate-dual-protocol"
version: "1.0.1"
locale: "zh-CN"
---
# 更新日志

## [1.0.1]

### 新增

- 支持通过单个 New-API 渠道同时转发 Gemini（`:generateContent`、`:streamGenerateContent`）与 OpenAI（`/v1/images/generations`、`/v1/images/edits`、`/v1/chat/completions`）请求至 AIGate 网关。
- 采用原生 Go 整包透传（`pass_through_body_enabled: true`），新增生图参数与模型无需修改插件。
