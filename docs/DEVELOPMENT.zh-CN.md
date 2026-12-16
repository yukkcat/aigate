# 开发与贡献指南

[English](./DEVELOPMENT.md) | **简体中文**

欢迎参与 **AIGate** 开发与二次扩展！本文档介绍本地构建、代码结构、声明式 TOML 协议规则、上游余额与号池协议规范、New-API 配套插件打包及发版流程。

---

## 1. 环境准备

- **Rust**：Stable 工具链（Edition 2021）
- **Node.js**：20+（仅在修改 `web/` 前端控制台时需要）
- **Docker**：24+ 与 Compose V2（`docker compose`），用于多架构镜像构建与 `SO_REUSEPORT` 双活切换验证

---

## 2. 代码目录结构

```text
aigate/
├── src/
│   ├── main.rs               # 启动入口与 SO_REUSEPORT 监听 (:18787 / :18780 / :18788)
│   ├── config.rs             # 运行时策略、转发路由、多级故障转移链、号池、脱敏与账务异常识别
│   ├── rules.rs              # 声明式 TOML 规则引擎 ([compat] / [video_async] / [failover])
│   ├── media.rs              # 零拷贝 Multipart 解析与图片尺寸/MIME 探测
│   ├── moderation.rs         # 两段式内容安全拦截 (<1ms 本地关键词/正则 + 可选 AI 审查)
│   ├── r2.rs                 # 本地磁盘 / S3 / Cloudflare R2 流式存储与 8MB 分片上传
│   ├── tasks.rs              # 磁盘持久化原生异步画图任务队列
│   ├── relay/
│   │   ├── banana.rs         # Gemini 双协议转发、思考草图过滤、n 截断与零漏链外链清洗转存
│   │   ├── oai.rs            # OpenAI 全量 /v1/* 转发、端点桥接、n 并发拆单与输出截断
│   │   ├── cdn.rs            # 异步画图提交/轮询与媒体链接交付
│   │   └── video_adapter.rs  # 声明式 [video_async] -> OpenAI /v1/videos 适配器
│   └── ops/
│       ├── mod.rs            # 监控接口、1440 分钟环形缓冲、Gzip 预序列化缓存与上游节点遥测
│       ├── newapi.rs         # 原版 New-API /api/log、/api/log/export、/api/group 与 /api/task 只读采集
│       ├── poller.rs         # 上游查余额 (New-API / Sub2API) 与声明式 JSON 自建号池轮询引擎
│       ├── feishu.rs         # 飞书故障与低余额 15 分钟去重告警卡片
│       └── updater.rs        # Docker Unix Socket SO_REUSEPORT 零掉单自更新引擎
├── web/                      # 内嵌 Vue 3 + Vite + ECharts 单文件前端源码（9 国语言）
├── rules/                    # 5 套纯官方标准声明式 TOML 协议规则
├── examples/                 # 第三方非标规则参考模板 (examples/rules/*.toml) 与号池映射预设
├── plugins/
│   ├── new-api/              # New-API 配套插件源码
│   └── marketplace/          # 符合官方规范的 New-API 第三方插件市场源 (index.json)
├── skills/aigate/SKILL.md    # AI Agent 技能包 (`npx skills add yukkcat/aigate`)
├── scripts/zero-drop-deploy.sh
└── tests/e2e_gateway.rs      # 端到端集成测试套件
```

---

## 3. 本地构建与测试

### 前端控制台（单文件内嵌构建）

```bash
cd web
npm install
npm run build
```

构建产物会自动写入 `assets/dashboard.html`，由 Rust 在编译期通过 `include_str!` 直接内嵌进单二进制。

### Rust 后端与全量测试

```bash
# 运行完整单元测试与 E2E 回归套件（共 63 项测试）
cargo test --locked

# 构建 Release 二进制
cargo build --release --locked
```

### 本地调试启动

```bash
cp .env.example .env
cp config.example.zh-CN.toml config.toml
cargo run
```

---

## 4. 声明式 TOML 规则与上游/号池接入规范

### 协议适配规则（`./rules/*.toml`）
无需修改 Rust 代码，在 `rules/` 下新增 `.toml` 文件，或直接在控制台 **路由网关 -> 协议规则** 中克隆与在线热编辑：
- 生图非标协议参考 [examples/rules/rule.example.zh-CN.toml](../examples/rules/rule.example.zh-CN.toml)（支持 `model_map`、`gemini_extended_config`、`size_map`、`rename_fields`、`inject_fields`、`response_image_paths`、`bridge_chat_to_images`）。
- 异步视频非标协议参考 [examples/rules/video-async-adapter.toml](../examples/rules/video-async-adapter.toml)（统一映射为标准 OpenAI `/v1/videos`）。

### 上游节点与自建号池类型（`[[pools]]`）
可在控制台 **路由网关 -> 上游节点** 在线配置或在 `config.toml` 中声明：
- `new-api`：支持直填 `sk-` 令牌查额度，或填写系统访问令牌 + `api_user_id` 查询 `/api/user/self` 账户个人总余额。
- `sub2api`：自动适配 `/v1/usage` 配额限额与钱包余额两种计费返回结构。
- `standard-json`（`aigate-pool-v2`）：自建号池直接返回声明式 `display`（`badge`、`progress`、`metrics`、`rows`）与并发槽位信息，即可在卡片与表格中一致渲染（可在节点编辑弹窗中点击「协议规范文档」直接复制完整 JSON 示例）。
- `custom-json`：通过 JSON 点路径表达式映射现有号池状态接口，无需改动号池后端代码。

---

## 5. 更新 New-API 配套插件与插件源

修改 `plugins/new-api/` 下插件时，请同步遵循 `QuantumNous/new-api-plugins` 规范：
1. `meta.description` 控制在 80 列以内，确保商店单行展示不截断。
2. 新版本需在 `plugins/marketplace/plugins/tasks/<key>/<version>/` 下创建不可变版本目录，附带英文与中文 `CHANGELOG.md` / `CHANGELOG.zh-CN.md`。
3. 使用官方 `tools/pluginindex` 跑通 `go run . generate` 与 `go run . check` 校验 `plugins/marketplace/index.json`。

---

## 6. 发版与 CI 流水线

- 推送 `main` 或打 `vX.Y.Z` 标签会自动触发 `.github/workflows/docker-publish.yml`：
  1. `test`：运行 `cargo test --locked`。
  2. `build`：`ubuntu-latest`（`linux/amd64`）与 `ubuntu-24.04-arm`（`linux/arm64`）原生双架构并行编译。
  3. `merge`：通过 `docker buildx imagetools create` 合并多架构 manifest，并在打 tag 时自动为 GitHub Release 追加镜像拉取与无感升级说明（不覆盖已有分类更新日志）。
- `BUILD_ID` 已自动绑定 `env!("CARGO_PKG_VERSION")`，升级只需修改 `Cargo.toml` 版本号即可。

---

## 7. 提交 PR 自查清单

- [ ] 修改前端时已运行 `cd web && npm run build` 且 0 报错。
- [ ] `cargo test --locked` 全部通过且 0 编译警告。
- [ ] 修改界面文案时已同步全部 9 份语言包（`web/src/i18n/*.js` 键数 100% 对齐）。
- [ ] Diff 中不含任何私有域名、服务器 IP、Token 或测试凭据。
