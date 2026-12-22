<div align="center">

<picture>
  <source media="(prefers-color-scheme: light)" srcset="./assets/logo-mark-light.svg" />
  <img src="./assets/logo-mark-dark.svg" alt="AIGate Logo" width="72" height="72" />
</picture>

# AIGate

**纯 Rust 单二进制、零数据库 AI 多协议兼容网关、上游与号池智能兜底引擎及实时监控控制台**

[English](./README.md) | **简体中文** | [繁體中文](./docs/i18n/README.zh-TW.md) | [日本語](./docs/i18n/README.ja.md) | [한국어](./docs/i18n/README.ko.md) | [Français](./docs/i18n/README.fr.md) | [Deutsch](./docs/i18n/README.de.md) | [Русский](./docs/i18n/README.ru.md) | [Tiếng Việt](./docs/i18n/README.vi.md)

[![Version v0.1.10](https://img.shields.io/badge/version-v0.1.10-111827)](https://github.com/yukkcat/aigate/releases/tag/v0.1.10)
[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)](https://www.rust-lang.org/)
[![Vue 3](https://img.shields.io/badge/Vue%203-ECharts-42b883?logo=vuedotjs)](https://vuejs.org/)
[![Zero-DB](https://img.shields.io/badge/架构-零数据库-10b981)](#核心能力与架构原理)
[![Zero-Drop](https://img.shields.io/badge/热更新-零掉单-3b82f6)](#零掉单热更新so_reuseport)
[![i18n](https://img.shields.io/badge/多语言-9%20国-6366f1)](#界面预览)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)

<p align="center">
  <a href="https://github.com/yukkcat/aigate/releases/tag/v0.1.10">v0.1.10 Release</a>
  &nbsp;|&nbsp; <a href="./CHANGELOG.md">更新日志</a>
  &nbsp;|&nbsp; <a href="./docs/DEVELOPMENT.zh-CN.md">开发文档</a>
</p>

<br />

<img src="./docs/screenshots/zh/dashboard-dark.png" alt="AIGate 实时监控控制台（深色模式）" width="100%" />

</div>

---

## 核心特性

**AIGate** 是一个**零外部数据库依赖的单二进制 Rust 网关**（内嵌 Vue 3 + ECharts 单文件控制台），在一个进程内统一解决多协议无损转换、多级主备故障转移、商业上游余额监控、自建号池声明式自定义渲染、多图并发拆分与防多扣截断、流式媒体防泄漏转存、两段式内容安全拦截与实时可观测问题。

| 核心维度 | 能力与工程优化 |
| :--- | :--- |
| **部署形态** | **单二进制 Rust + 内嵌单文件前端**，零外部数据库依赖，高并发下内存占用平坦极低 |
| **全协议兼容与转换** | **OpenAI 全量 `/v1/*` + Gemini 原生 + Veo + 原生异步任务 + TOML 声明式规则映射** |
| **统一路由网关工作台** | **转发路由、上游渠道与自建号池、协议规则**三合一集中管理，支持渠道凭证与模型映射自动继承、路由级独立超时（`30s-1800s`），全部配置在线即时热生效 |
| **上游查余额与号池渲染** | 原生支持 **New-API（业务推理 Key + 可选系统令牌查个人余额）与 Sub2API 实时查余额**、严格 ASCII 密钥校验、一键拉取上游 `/v1/models` 及低额预警；自建号池支持 **`aigate-pool-v2` 声明式协议与任意 JSON 点路径映射**（实时并发槽位、账号明细与进度条） |
| **多级有序故障转移链** | 支持 **`#1 -> #2 -> #3` 逐级降级故障转移**（同级按空闲槽位负载均衡、单节点模型映射、模型白名单）与路由级 **2K/4K/8K 像素缩水检测与拦截重绘** |
| **多图扇出与防多扣保护** | **全局 `n=1..20` 并发拆单（默认 `10`）**，自动过滤 **Gemini `thought: true` 思考草图**并严格按请求 `n` 截断输出，彻底杜绝草图误触发缩水或下游按张多倍扣费 |
| **零 OOM 与零漏链媒体管线** | 本地磁盘 `64KB` `206 Range` 分片或 **8MB S3/R2 分片流式上传**；自动清洗并转存 JSON、Markdown 与 Gemini `text` 尾部附带的上游镜像外链，绝不泄漏上游域名 |
| **零掉单升级与可观测** | **内核级 `SO_REUSEPORT` 双活重叠切换**（`0ms` 中断、`300s` 优雅排空），**零侵入只读采集原版 New-API 与 Sub2API 全站日志**（断档自愈、实时分组并发）与独立脱敏公开状态页 `/status` |

---

## 界面预览

<table>
  <tr>
    <td width="50%">
      <strong>路由网关：转发路由、多级兜底链与缩水重绘</strong><br />
      <img src="./docs/screenshots/zh/gateway-routes-dark.png" alt="AIGate 转发路由与多级兜底" width="100%" />
    </td>
    <td width="50%">
      <strong>路由网关：商业上游余额监控与自建号池声明式卡片</strong><br />
      <img src="./docs/screenshots/zh/gateway-upstreams-dark.png" alt="AIGate 上游余额与自建号池" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>实时监控控制台（浅色模式 / 卡片视图）</strong><br />
      <img src="./docs/screenshots/zh/dashboard-light.png" alt="AIGate 浅色监控台" width="100%" />
    </td>
    <td width="50%">
      <strong>独立对外公开状态页（<code>/status</code> 访客模式）</strong><br />
      <img src="./docs/screenshots/zh/status-public.png" alt="AIGate 独立公开状态页" width="100%" />
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <strong>移动端自适应工作台（实时监控总览 / 转发路由兜底 / 商业站余额与自建号池）</strong><br />
      <img src="./docs/screenshots/zh/mobile-showcase.png" alt="AIGate 移动端自适应预览" width="100%" />
    </td>
  </tr>
</table>

- **9 国语言原生多语**：内置简中、繁中、英、日、韩、法、德、俄、越 9 种语言，自动按浏览器语言匹配。
- **全端自适应与卡片/列表双视图**：监控总览、转发路由与上游渠道全面支持**卡片视图 / 列表视图**一键切换、全页自然滚动、千分位等宽数字排版与 5 胶囊状态码分布；移动端（`<= 820px`）采用 iOS 经典磨砂底部 Tab Bar 与垂直节点拓扑卡。
- **系统 / 浅色 / 深色主题**：首屏渲染前同步注入主题样式，切换顺滑零白屏闪烁。
- **内置版本中心与 UI 一键无感更新**：点击顶部导航栏版本号即可查看分类整理好的 GitHub Release 更新日志；按需开启 `SELF_UPDATE_ENABLED=true` 后可直接在浏览器触发 `SO_REUSEPORT` 零掉单升级。

---

## 系统架构图

```mermaid
flowchart LR
    Client["业务客户端 / New-API / Sub2API / SDK"] --> Listener["网关监听层 (SO_REUSEPORT)"]
    Listener --> Guard["两段式内容安全拦截 (<1ms 本地 + 可选 AI)"]
    Guard --> Adapter["多协议适配与声明式 TOML 规则引擎"]
    Adapter --> Fanout["全局多图并发拆分 (n=1..20 -> 并发 n=1 + n 上限截断)"]
    Adapter --> Router["路由调度、缩水检测与 #1->#2->#3 多级兜底链"]
    Fanout --> Router
    Router --> Primary["主线路上游 (OpenAI / Gemini / 视频)"]
    Router --> Pools["商业上游渠道与自建号池集群"]
    Primary --> Media["零 OOM 媒体转存与思考草图过滤 (本地 / S3 / R2)"]
    Pools --> Media
    Media --> Scrubber["零漏链外链清洗、账务异常 503 脱敏与统一安全响应"]
    Scrubber --> Client

    Poller["New-API & Sub2API 只读日志采集 + 上游余额/号池轮询"] --> Ring["内存 1440 分钟环形缓冲 + DashMap"]
    Router -.-> Ring
    Ring --> Cache["Gzip + 5 秒预序列化快照缓存"]
    Cache --> Console["内嵌 Vue 3 + ECharts 控制台 (/ops/dashboard & /status)"]
    Ring --> Alerts["飞书故障与低余额去重预警"]
```

---

## 核心能力与架构原理

### 1. 统一路由网关工作台（`转发路由 | 上游渠道 | 协议规则`）

- **转发路由（Forwarding Routes）**：为任意前缀（如 `/openai`、`/gemini`）直接绑定已注册的「上游渠道」（自动继承密钥、模型映射与商业协议语义）或手填临时上游 URL，卡片上一键热切报错兜底与 **2K/4K/8K 缩水拦截重绘**，支持路由级独立超时 `timeout_sec`（`30s-1800s`）及 `#1 -> #2 -> #3` 多级故障转移链（同级按实时空闲槽位负载均衡，跨级严格按序降级，每级独立支持模型白名单、自定义重试/中止状态码与报错关键词及单跳覆写）。
- **上游渠道查余额与实时健康度**：
  - **`new-api`**：显式保存业务推理 `sk-` 密钥并启用严格 ASCII 校验与可视化 2 列 `modelMap`（支持一键拉取上游 `/v1/models` 联想），可选折叠区填写 **系统访问令牌 + 用户 ID（`New-Api-User`）** 通过 `/api/user/self` 实时监控账户个人总余额与低余额告警阈值。
  - **`sub2api`**：原生兼容 Sub2API 配额模式与钱包余额模式（`/v1/usage`），实时展示剩余额度、今日消耗与累计消耗。
  - **`relay-only`**：通用 OpenAI / Gemini 上游免查余额探活，实时统计窗口请求量、有效成功率、平均/峰值耗时与状态码分布。
- **自建号池声明式 JSON 渲染**：
  - **`standard-json`（`aigate-pool-v2`）**：号池接口返回标准 `display` 声明块即可零配置渲染卡片进度条、实时并发槽位（`在途 / 总槽位`）与自定义指标行，卡片视图与列表视图数据 100% 对齐。
  - **`custom-json`**：无需改动现有号池后端，直接通过 JSON 点路径映射在线账号数、总账号数、实时并发、并发上限与任意自定义文案指标。

### 2. 协议覆盖与计费防漏保护

| 协议与模块 | 支持能力与说明 |
| :--- | :--- |
| **OpenAI 全量 `/v1/*`** | 完整覆盖 `/v1/images/*`（JSON 与零拷贝 Multipart）、`/v1/chat/completions`、`/v1/responses`（含 SSE）、`/v1/videos`（含 `/content` `206` 断点分片流）、`/v1/audio/*`、`/v1/embeddings`、`/v1/moderations`。规则显式开关 `bridge_chat_to_images = true` 时将 Chat / Responses 直接无损桥接为生图；`false` 时原样透传原生多模态对话与 Codex 流量 |
| **Gemini 原生与 Interactions / 视频** | 覆盖 `:generateContent`、`:streamGenerateContent`（多图、PDF、MP4、YouTube 链接、原生 1K-8K `imageConfig`、透明背景分层 PNG/SVG）、`/v1beta/interactions`（多号池会话粘性续接）、`/upload/v1beta/files` 以及 `:predictLongRunning` + `/v1beta/operations/{id}` 视频长任务（与 OpenAI `/v1/videos` 双向无损互转）。`gemini-dual` 规则让单一路由前缀同时通吃 Gemini 原生、OpenAI 全套生图/对话/视频接口与 `/v1/images/tasks` 异步任务 |
| **思考草图过滤与 `n` 截断** | 自动跳过 Gemini 思考模型的 `"thought": true` 中间过程草图（既不上传存储也不参与像素缩水判定），并对所有生图响应按请求 `n` 严格保留末尾成品图（显式 `svg_layering` / `background=transparent` 多图层分解除外），彻底解决 `n=1` 出多图导致下游多倍扣费 |
| **零漏链媒体转存清洗** | 自动将上游返回的 `b64_json`、`inlineData`、`fileData`、Markdown 图片链接以及 Gemini `text` 字段附带的上游镜像外链统一去重转存为自有 R2/S3 或本地 `/f/{key}` 链接，绝不向下游暴露上游存储域名 |
| **异步任务与 New-API 插件** | 内置无数据库磁盘持久化异步任务队列（`POST /v1/images/tasks`、`GET /v1/images/tasks/{id}`），配套提供 3 款 New-API 原生插件与一键插件市场源（[插件接入指南](./plugins/new-api/README.md)） |
| **声明式 TOML 规则引擎** | `./rules/*.toml` 内置 6 套纯官方标准规则（`openai-image`、`gemini-dual`、`video-standard`、`gemini-video`、`openai-standard`、`gemini-standard`），`./examples/rules/*.toml` 附带第三方非标 JSON、异步生图 `[image_async]` 与异步视频 `[video_async]` 映射示例，支持在控制台直接克隆与在线热编辑 |

<details>
<summary><strong>展开底层工程实现细节（面向开发者）</strong></summary>

- **零数据库内存时序引擎**：采用 `DashMap` + 原子计数器 + 1440 分钟列式环形缓冲，异步落盘轻量快照；`/ops/stats` 在 `spawn_blocking` 中预序列化为共享 `Bytes` 缓存 5 秒，配合 `tower-http` Gzip 压缩缩减约 10 倍体积；前端将 1440 分钟大数组脱离 Vue 响应式代理，图表切换丝滑零卡顿。
- **原版 New-API 与 Sub2API 双生态零侵入采集**：原生支持只读轮询 New-API（`/api/log/`、`/api/log/export`、`/api/group/`、`/api/task` 含断档自愈）与 Sub2API（`/api/v1/admin/usage`、`/api/v1/admin/ops/errors`、`/api/v1/admin/groups/all`、`/api/v1/admin/ops/concurrency`，兼容 `admin-...` 全局密钥与 `adm_sc_...` 受限管理员密钥），自动剔除下游客户自身余额/限流拒绝，绝不误报上游故障。
- **两段式内容安全拦截与故障脱敏**：第一段 `<1ms` 本地关键词与正则拦截，第二段可选外部 AI 审查（`Chat SAFE/BLOCK` 或 `/v1/moderations`，带 5 分钟 SHA-256 缓存、`Fail-Open` 与在线试跑）。安全拒绝支持自定义 HTTP 状态码（`400-499`，默认 `451`）与提示语，内部通过 `x-aigate-safety: blocked` 隔离，绝不污染有效成功率；上游欠费/密钥失效自动脱敏为 `HTTP 503` 并推送 15 分钟去重飞书告警。

</details>

---

## 配置分层边界

| 配置层级 | 负责内容 | 修改位置 |
| :--- | :--- | :--- |
| **冷启动核心**（`.env`） | 监听端口（`PORT`、`MONITOR_PORT`）、数据目录（`DATA_DIR`）、管理密码（`OPS_PASSWORD`）、桥接密钥（`BRIDGE_SECRET`）与可选在线自更新开关 | 启动前复制 [.env.example](./.env.example) 为 `.env`，一次配置无需再改 |
| **日常运行策略**（Web 控制台） | 转发路由、`#1 -> #2 -> #3` 故障转移链、商业上游余额节点与自建号池、TOML 协议规则、全局 `n=1..20` 多图拆单、全局上游请求超时（默认 `10m / 600s`）、本地/S3/R2 存储、两段式安全拦截、New-API 监控站点与飞书告警 | 在 **Web 控制台**（`/ops/dashboard`）在线修改即时热生效；也支持通过 [config.example.zh-CN.toml](./config.example.zh-CN.toml) 声明式管理 |

---

## 快速启动

### 方式一：使用预构建多架构镜像（推荐，`linux/amd64` & `linux/arm64`）

```bash
git clone https://github.com/yukkcat/aigate.git
cd aigate
cp .env.example .env
mkdir -p data && cp config.example.zh-CN.toml data/config.toml
docker compose pull && docker compose up -d
```

### 方式二：本地源码编译启动

```bash
docker compose up -d --build
```

> 提示：可在 `.env` 中按需调整 `PORT`（默认 `18787`）与 `MONITOR_PORT`（默认 `18788`）。宿主机裸跑默认读取 `./config.toml` 或 `./data/config.toml`；Docker Compose 默认挂载 `./data:/app/data`。

- **网关转发入口**：`http://127.0.0.1:18787`
- **管理监控控制台**：`http://127.0.0.1:18788/ops/dashboard`
- **对外公开状态页（可选访客模式）**：`http://127.0.0.1:18788/status`

---

## 零掉单热更新（`SO_REUSEPORT`）

- **Web UI 一键无感更新（按需开启）**：在 `.env` 中设置高强度 `OPS_PASSWORD`（非默认值且不少于 8 位）与 `SELF_UPDATE_ENABLED=true`，并取消 [docker-compose.yml](./docker-compose.yml) 中 `/var/run/docker.sock` 的注释，即可点击控制台左上角版本徽章完成零中断升级。
  > 安全提示：挂载 `/var/run/docker.sock` 等同授予容器宿主机 Docker 控制权，请仅在配置强密码且管理端口处于受控网络时开启；若追求严格最小权限隔离，请保持 `docker.sock` 注释并使用下方命令行脚本升级。
- **CLI 脚本零掉单升级**：

```bash
docker compose pull
CONTAINER_NAME=aigate SERVICE_NAME=aigate AIGATE_IMAGE_TAG=v0.1.10 EXPECTED_VERSION=0.1.10 ./scripts/zero-drop-deploy.sh
```

脚本会自动校验新旧容器双活重叠（`old_running=true, new_running=true`）、`reuseport=true` 与目标版本 `/healthz`，异常自动回滚，确认接管后优雅排空旧容器在途请求（最长 `300s`）。

---

## AI Agent 技能包

支持让你的 AI 编程助手（Claude Code、Codex、Cursor、Antigravity 等）自动完成 AIGate 部署、编写自定义 TOML 协议规则、配置上游余额与号池映射、接入 New-API 插件及执行 `SO_REUSEPORT` 零掉单升级：

```bash
npx skills add yukkcat/aigate
```

技能定义文件：[skills/aigate/SKILL.md](./skills/aigate/SKILL.md)。

---

## 本地开发与测试

```bash
# 构建内嵌 Vue 3 + ECharts 单文件控制台
cd web && npm install && npm run build

# 运行完整 Rust 单元测试与端到端回归测试套件（90 项测试）
cd .. && cargo test --locked
```

目录结构、声明式 TOML 规则编写、New-API 配套插件打包规范与多架构发版流程详见 [开发与贡献指南](./docs/DEVELOPMENT.zh-CN.md)。

## 联系我们

- **QQ 交流群**：[AiGate 交流群（1103851046）](https://qm.qq.com/q/L0I8BEaqas)
- **社区支持**：[Linux.do](https://linux.do)
- **问题反馈与功能建议**：欢迎提交 [GitHub Issues](https://github.com/yukkcat/aigate/issues)
- **规则模板与接入交流**：欢迎参与 [GitHub Discussions](https://github.com/yukkcat/aigate/discussions)
- **New-API 插件市场一键源**：在 New-API 后台 **任务插件 -> 插件市场 -> 管理插件源** 添加 `https://raw.githubusercontent.com/yukkcat/aigate/main/plugins/marketplace/index.json` 即可一键安装与更新配套插件

## 本项目贡献者

<a href="https://github.com/yukkcat/aigate/graphs/contributors">
  <img alt="AIGate Contributors" src="https://contrib.rocks/image?repo=yukkcat/aigate" />
</a>

## 开源协议

基于 [Apache-2.0 License](./LICENSE) 开源，免费支持个人、开源与商业使用。
