# Changelog

All notable changes to **AIGate** are documented in this file.

## [v0.1.6] - 2026-12-20

### 结构化故障分类、访客状态页加固、可热配缩水排除与核心模块瘦身

- **抽离统一的结构化故障分类器（`ops/fault_classifier.rs`）**：统一接管 New-API 普通日志、流式导出、异步任务插件与 Sub2API 错误流四条链路；优先依据 `request_policy` 上游实际发包记录、`error_owner` / `phase`、`task_plugin` 标记与本地预扣费特征精准隔离下游客户欠费/拒单，杜绝误报上游告警并将本地 429/5xx 折算归入 400 口径，保障站点有效成功率准确。
- **新增声明式可热配「缩水检测排除模型」（`shrink_exclude_models`）并校准 2K 面积阈值**：在规则引擎 `[failover]` 与控制台「规则编辑器」（9 国语言同步）新增支持通配符的 `shrink_exclude_models` 配置项，彻底移除私有模型硬编码；将 OpenAI 桥接、OpenAI 直通与 Gemini 原生三条画质缩水检测收敛为统一共享函数，2K 面积下限校准至 `1.6M px`（放行 5:1 超宽横幅图同时拦截全部 1K 降档）并准确标记 Gemini 原生路径 `自建号池` / `主线路`。
- **加固公开访客状态页并实现事件审计按站点严格隔离**：访客页 `/ops/stats?guest=1` 收口至 `近 1 小时` / `近 24 小时` 窗口并过滤零有效调用幽灵模型，前端曲线收口为 `近 6H` / `24H 全天` 15 分钟量化平滑曲线；为 `OpsEvent` 补充站点归属标识并扩容至 200 条，单站视图不再混显其他站点事件。
- **支持自定义多站点动态绑定号池并拆分监控核心模块**：修复号池新增/编辑接口的站点白名单限制，支持动态绑定任意已配置监控站点 ID；将告警巡检与飞书推送抽离至 `ops/alerts.rs`，将 Sub2API 站点轮询抽离至 `ops/sub2api.rs`，同步补齐单元测试与回归验证。

## [v0.1.5] - 2026-12-19

### 公开状态页防反推隐私加固、防搜索引擎收录与代码模块化重构

- **安全新增公开访客状态页防反推量化引擎与按站点可见性控制**：公开 `/status` 全面剥离请求次数、RPM、并发数、版本号与源码仓库指纹，引入小样本保护（单窗口 `< 20` 有效样本强制归 `100%`）、整数/99.9% 阶梯量化、整秒延迟与字母序模型排序，彻底阻断连分数分母反推流量攻击；控制台「设置 -> 策略设置」新增每个监控站点的访客公开独立开关（`guestHiddenSites`，9 国语言同步覆盖）。
- **安全新增全站防搜索引擎收录与 HTTPS Cookie 加固**：内置 `/robots.txt`（`Disallow: /`）、全站 `X-Robots-Tag: noindex, nofollow, noarchive, nosnippet, noimageindex` 响应头及页面 `<meta name="robots">` 标记，并在 HTTPS / `X-Forwarded-Proto: https` 反代环境下自动为后台会话 Cookie 追加 `Secure` 属性。
- **重构网关与监控核心模块并消除运行期阻塞与崩溃风险**：将监控与画图大文件拆分为独立子模块（`ops/errors.rs`、`ops/guest.rs`、`ops/http.rs`、`relay/banana_models.rs`），将缩水记录落盘改为 `spawn_blocking` 异步原子替换，并统一替换全库非测试响应构造中的 `.unwrap()` 调用。

## [v0.1.4] - 2026-12-19

### 一键无感更新可靠性优化

- **修复内置 `SO_REUSEPORT` 一键无感更新在健康校验阶段偶发长连接粘滞回滚的问题**：校验新容器 `/healthz` 时改用独立无连接池短连接客户端（`http1_only` + `pool_max_idle_per_host(0)`）并在每次探测强制附带 `Connection: close`，确保每次探测均建立全新 TCP 连接交由内核 `SO_REUSEPORT` 均匀分发至新旧双槽，避免旧连接池粘滞在旧实例上触发 20 秒校验超时回滚；同时在校验异常日志中补充细分诊断计数，并增加独立 TCP 短连接防回归单元测试。

## [v0.1.3] - 2026-12-18

### 高并发稳定性、容灾超时控制与报错可读性优化

- **新增可热配「故障转移单跳切备超时」与多跳整链总耗时封顶**：整条多级容灾请求链（主上游 + 所有备用跳合计）严格受全局「上游请求超时时间」总预算封顶，彻底避免多跳超时逐级叠加导致长挂单；控制台「设置 -> 策略设置」同步新增可选的「故障转移单跳切备超时」（`hopTimeoutSec`，默认 `0` 跟随全局总超时，支持 `15s-1800s` 自定义单跳切备阈值，9 国语言同步覆盖）。
- **新增高并发文件描述符自动提权（`RLIMIT_NOFILE`）**：进程启动时自动探测并提升宿主机/容器软文件句柄上限（最高至硬限制或 `524,288`），并在 `docker-compose.yml` 与内置无感自更新器中补齐 `nofile` 容器配额，消除千级并发长连接下的 `EMFILE`（`os error 24`）句柄耗尽风险。
- **精细化脱敏网络报错分类与 Gemini 空候选拒答原因透出**：在严格隐藏上游真实域名、IP 与端口的前提下，将底层传输异常细分为 `504 Upstream TCP connect timed out`、`504 Upstream generation timed out`、`502 Upstream service connection refused`、`502 Upstream DNS resolution failed`、`502 Upstream TLS handshake failed`、`502 Upstream connection closed unexpectedly` 与 `503 Gateway busy`；当 Gemini 上游返回 HTTP `200` 但无生成图片时，自动提取脱敏后的 `finishReason` 或模型拒答文本说明返回给客户端。
- **增强多级转移链与标准商业中转站协议联动**：故障转移链按 `origin` 地址匹配节点时，自动关联已注册号池的密钥、`modelMap` 模型映射及显式模型白名单（`allowedModels`）；当请求切向标准商业中转站（`new-api` / `sub2api` / `relay-only`）时，自动过滤自建号池专属扩展参数（`outputMimeType` / `background` / `task`），避免标准上游因未知字段返回 `400` 错误。

## [v0.1.2] - 2026-12-18

### 双生态全站日志遥测增强

- **新增 Sub2API 外接站点全量日志、分组、错误明细与实时并发监控**：监控站点（`站点与通知`）现已同时支持 **New-API** 与 **Sub2API** 双生态零侵入只读采集；接入 Sub2API 时原生兼容全局管理员密钥（`admin-...`）、最小权限受限管理员密钥（`adm_sc_...`，授予 `usage.read`、`groups.read`、`ops.read`、`ops.errors.read`）及管理员 JWT，自动同步分组目录（`/api/v1/admin/groups/all`）、毫秒级用量日志（`/api/v1/admin/usage`）、全量状态码错误明细（`/api/v1/admin/ops/errors?view=all`）与分组级实时在途并发（`/api/v1/admin/ops/concurrency`）。
- **新增 Sub2API 下游用户侧拒绝智能剔除与上游故障精准告警**：自动识别 Sub2API 错误日志中的客户端侧拒绝（`error_owner = "client"` 及 `phase = "auth" / "request"`，如下游用户余额不足、密钥失效或单用户并发限流），避免拉低监控有效成功率或误触发飞书上游渠道告警；真正的上游供应商配额耗尽（`error_owner = "provider"`）仍正常聚合预警。
- **升级控制台站点配置弹窗与 9 国多语言界面**：「添加 / 编辑站点」弹窗新增 `New-API` / `Sub2API` 平台切换与受限密钥最小权限指引，站点列表卡片与公开访客状态页同步支持平台标识展示。

## [v0.1.1] - 2026-12-17

### 多协议引擎扩展与声明式规则增强

- **新增 Google Gemini 官方异步视频协议（`:predictLongRunning`）与 OpenAI `/v1/videos` 双向无损互转**：新增内置标准规则 `gemini-video`（共 6 套官方标准规则）；视频路由对外同时兼容 OpenAI `/v1/videos`（提交、轮询、`/v1/videos/{id}/content` HTTP Range 分片流）与 Google Gemini `:predictLongRunning` + `/v1beta/operations/{id}`（含 `/v1beta/models/{model}/operations/{id}`），上游可自由选用标准 OpenAI `/v1/videos`、Gemini `:predictLongRunning` 或自定义 `[video_async]` 非标异步接口，跨协议请求由网关自动完成画幅、分辨率、时长、参考图与鉴权头互转。
- **新增 Google 官方 `/v1beta/interactions`（及 `/v1/interactions`）多号池粘性会话支持**：在多号池负载均衡与容灾场景下自动绑定 `interaction` 资源 ID 与 `previous_interaction_id` 前序会话上下文，确保后台交互轮询、取消及多轮状态续接精准命中原所属节点，并原生识别 `agent` 字段模型归因与 Gemini 标准错误结构。
- **新增声明式 `[image_async]` 异步轮询生图转全协议引擎与 `size_mode = "aspect_ratio"`**：支持仅通过 TOML 配置文件将任意“提交任务 ID + 轮询结果”的第三方异步生图接口零代码转换为统一的 OpenAI `/v1/images/*`、`/v1/chat/completions`、`/v1/responses`、`/v1/images/tasks` 与 Google Gemini `:generateContent` 接口，自动并发转存单图及宫格合集图；新增 `size_mode = "aspect_ratio"` 自动将标准像素尺寸（如 `1792x1024`）折算为 `W:H` 画幅比例（如 `16:9`）。
- **统一「状态码 + 报错关键词」自定义重试与中止规则引擎**：在协议规则 `[failover]` 与路由故障转移链的每一级步骤中均新增 `abort_status`、`retry_keywords`、`abort_keywords` 配置（优先级：`中止关键词 > 重试关键词 > 中止状态码 > 重试状态码`），支持在线热编辑，彻底避免 `451` 等安全/参数拒绝误触发备用池重试。
- **异步视频多号池任务粘性绑池与免落盘流式反代脱敏**：为异步视频任务与 Gemini `operations` 引入跨进程持久化、零明文密钥落盘的任务路由绑定，彻底消除多池轮询 `404`；`video_delivery_mode` 支持 `r2_url` / `force_r2`（24h R2 或本地固化）与 `passthrough`（免落盘流式反代上游视频流并自动脱敏源站地址），同时修复标准 `/v1/videos` 响应携带 `"error": null` 被误判为上游异常的问题。
- **修复飞书告警误报下游用户余额不足**：在 New-API 日志巡检中精准区分上游渠道欠费与本地下游用户/令牌额度不足拦截（`insufficient_user_quota` HTTP 401/403），杜绝因下游客户自身余额耗尽误触发上游渠道欠费告警。

## [v0.1.0] - 2026-12-16

### 核心架构与零掉单运维

- **零外部数据库单二进制架构**：基于 Rust + Tokio + Axum 构建高并发异步多协议媒体网关，零 PostgreSQL / Redis 外部依赖；Vue 3 + ECharts 管理控制台编译为单文件静态资源内嵌至二进制，单容器开箱即用。
- **`SO_REUSEPORT` 双活零掉单热升级**：支持新旧容器共享宿主机监听端口无缝交接，新实例通过 `/healthz` 自检接管新流量后，旧实例优雅排空在途长耗时画图与视频请求（最长 300 秒），实现 `0ms` 业务中断升级，同时提供控制台一键无感更新与 `scripts/zero-drop-deploy.sh` 运维脚本。
- **高并发连接池抗抖动与可热配全局超时**：独立 HTTP/1.1 高并发连接池搭配零池化快速重连客户端（`pool_max_idle_per_host(0)`），在上游主动回收空闲连接时透明建立全新 TCP 连接重试，杜绝空闲死连接引发瞬发 `502`；控制台支持 `30s-1800s` 实时热改全局上游请求超时（默认 `600s` / 10 分钟）。
- **三端口职责隔离与配置热重载**：支持对外鉴权转发端口（`:18787`）、内网受信任网关直连端口（`:18780`）与独立监控管理端口（`:18788`）分离部署，支持 `SIGHUP` 信号与控制台一键重载磁盘配置。

### 五大标准协议与全模态转换

- **OpenAI 画图全协议 + 原生异步任务**：单路由同时兼容 `/v1/images/generations`、Multipart `/v1/images/edits`、`/v1/chat/completions`（含流式 SSE）、`/v1/responses` 以及原生 `/v1/images/tasks` 异步提交与轮询接口，完整保留并累加 `text_tokens`、`image_input_tokens`、`cached_image_tokens`、`cached_text_tokens`、`output_tokens` 原生 Token 用量明细。
- **Gemini + OpenAI 双协议跨栈互转**：对外同时支持 Google Gemini `/v1beta/models/*:generateContent`（及 `:streamGenerateContent`）与 OpenAI 画图全协议 + 异步任务；对上游统一发送标准 Gemini 原生请求（标准 `generationConfig.imageConfig`），自动抓取内联外部参考图 URL 并过滤模型思考草稿图（`thought: true`）。
- **OpenAI 标准 `/v1/videos` 异步视频协议**：支持文生视频、Multipart 图生视频创建、任务进度轮询与 `/v1/videos/{id}/content` HTTP Range 分片流式传输，内置跨进程持久化的异步任务路由绑定。
- **OpenAI / Gemini 原生标准直通基准**：内置不改写对话模态的 `openai-standard` 与 `gemini-standard` 纯直通规则，为常规文本及多模态对话接口统一赋予多号池调度、故障转移与实时遥测能力。

### 声明式 TOML 协议规则引擎

- **零代码适配非标第三方接口**：内置 5 套标准化协议基准（`rules/*.toml`），支持在 `./data/rules/*.toml` 或控制台可视化规则编辑器中按需扩展自定义映射规则，彻底解耦路由拓扑与上游字段差异。
- **请求与响应全链路声明式重塑**：支持 Multipart 上传自动托管为临时公网外链并以 JSON 发送（支持单图/多图独立字段或对象数组）、模型别名映射、画幅与分辨率字典替换、提示词构图比例模板注入、点路径字段重命名与嵌套移动、默认参数固定注入、自定义请求头及通配点路径（如 `output.results.*.url`）响应媒体提取。
- **通用非标异步视频状态机映射**：支持通过 TOML 声明提交端点、轮询端点以及任务 ID、状态、进度、视频 URL、错误信息的提取路径，将任意第三方异步视频接口无代码转换为标准 OpenAI `/v1/videos` 协议。

### 多号池调度、多级容灾与画质防缩水

- **空闲槽位优先的多号池智能调度**：定时采集自建号池实时空闲并发槽位（`available_slots`）、可用账号数与配额余量，按优先级与实时负载自动均衡分发。
- **有序多级故障转移链（Failover Chain）**：支持为每条路由编排多级备用号池或商业备用上游，命中 `429` 限流、`5xx` 异常或超时自动无感切备救单；命中 `400` 客户端参数错误或 `451` 安全违规自动终止不穿透备用池，并配备全局备用并发保护上限。
- **像素总面积防缩水检测与无感重绘**：零完整解码开销实时嗅探成品图真实像素宽高，按像素总面积（`宽 x 高`）精准校验 `2K` / `4K` / `8K` 分辨率档位（全面兼容 `16:9`、`21:9` 宽画幅及多图层分离场景）；开启拦截后若主上游偷降分辨率，自动切入高质量备用池重绘并记录审计日志。
- **全局 `n > 1` 多图并发拆单与防多扣费截断**：针对单次仅产出一张图的上游，自动将 `n > 1` 请求拆分为 `n` 个并发 `n=1` 请求并合并图片数组与原生 Token 用量，同时严格按客户端请求的 `n` 截断上游多余附图，杜绝下游按图片张数重复计费。

### 媒体转存脱敏与前置内容风控

- **S3 / Cloudflare R2 与本地自动转存脱敏**：自动将上游返回的 Base64、临时链接及响应文本中夹带的源站外链转存至自有 S3 / R2 存储桶或本地带 TTL 自动清理的 `/f/{key}` 静态目录，彻底隐藏上游源站域名并防止临时签名链接过期；视频支持 24h 流式固化与官方可信 CDN 免转存白名单。
- **上游敏感信息动态清洗与故障收敛**：自动擦除上游错误消息中的域名、IP 与内部渠道信息，并对上游余额不足、无可用渠道等运维故障自动脱敏收敛为对外安全的 `503` 提示并触发后台告警。
- **双阶段前置内容风控（Content Guard）**：支持按图片、视频、文本模态独立启用审核，第一阶段提供零延迟关键词与正则黑名单拦截，第二阶段支持对接外部 AI 审核模型（Chat / Moderation 双模式，支持故障放行与自定义拦截 HTTP 状态码 `400-499`）。

### 实时遥测大盘、账务巡检与生态插件

- **多站点实时遥测控制台**：提供 `5m / 1h / 6h / 24h` 多时间窗吞吐量（RPM）、剔除 `400/451` 后的真实有效成功率、延迟趋势曲线、分组与模型级实时在途并发、缩水记录明细以及可一键开启的公开脱敏访客状态页（`/status`），内置 9 国语言切换。
- **商业站余额巡检与自定义 JSON 面板**：原生支持 New-API（密钥额度或个人总余额）与 Sub2API 上游站点的账户余额、今日消耗与配额进度巡检，并支持通过点路径声明式渲染任意自建号池的自定义监控卡片。
- **飞书分级防抖摘要告警**：内置上游账务/渠道异常、分组成功率告警、号池离线与余量告急、商业站低余额预警及恢复通知卡片，具备跨恢复周期持久化的免打扰冷却窗口与精细化阈值配置。
- **New-API 异步任务插件开箱即用**：内置 `plugins/new-api/aigate-async-image.js` 等配套插件与插件市场一键源，原生对接 `/v1/images/tasks` 异步生图、多协议路由切换及按张/按分辨率档位/按原生 Token 明细的动态计费表达式。
