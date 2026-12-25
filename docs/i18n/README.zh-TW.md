<div align="center">

<picture>
  <source media="(prefers-color-scheme: light)" srcset="../../assets/logo-mark-light.svg" />
  <img src="../../assets/logo-mark-dark.svg" alt="AIGate Logo" width="72" height="72" />
</picture>

# AIGate

**純 Rust 單一二進位、零資料庫 AI 多協定相容閘道、上游與號池智慧備援引擎及即時監控主控台**

[English](../../README.md) | [简体中文](../../README.zh-CN.md) | **繁體中文** | [日本語](./README.ja.md) | [한국어](./README.ko.md) | [Français](./README.fr.md) | [Deutsch](./README.de.md) | [Русский](./README.ru.md) | [Tiếng Việt](./README.vi.md)

[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)](https://www.rust-lang.org/)
[![Vue 3](https://img.shields.io/badge/Vue%203-ECharts-42b883?logo=vuedotjs)](https://vuejs.org/)
[![Zero-DB](https://img.shields.io/badge/架構-零資料庫-10b981)](#核心能力與架構設計)
[![Zero-Drop](https://img.shields.io/badge/熱更新-零掉單-3b82f6)](#零掉單熱更新-so_reuseport)
[![i18n](https://img.shields.io/badge/多語言-9%20國-6366f1)](#介面預覽)
[![Version v0.1.15](https://img.shields.io/badge/version-v0.1.15-111827)](https://github.com/yukkcat/aigate/releases/tag/v0.1.15)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](../../LICENSE)

<p align="center">
  <a href="https://github.com/yukkcat/aigate/releases/tag/v0.1.15">v0.1.15 Release</a>
  &nbsp;|&nbsp; <a href="../../CHANGELOG.md">更新日誌</a>
</p>

<br />

<img src="../screenshots/zh/dashboard-dark.png" alt="AIGate 即時監控主控台（深色模式）" width="100%" />

</div>

---

## 核心特性

**AIGate** 是**零外部資料庫依賴的單一 Rust 執行檔**（內嵌 Vue 3 + ECharts 主控台），一次打通多協定轉換、多級主備故障轉移、商業上游餘額監控、自建號池聲明式渲染、多圖並行拆分與防多扣截斷、零漏鏈串流媒體轉存、兩段式內容安全攔截與即時可觀測能力。

| 核心維度 | 能力與工程最佳化 |
| :--- | :--- |
| **部署架構** | **單一 Rust 執行檔 + 內嵌前端**，零外部資料庫依賴，高並行下記憶體佔用極低 |
| **協定相容與橋接** | **OpenAI 全量 `/v1/*` + Gemini 原生 + Veo + 原生非同步任務 + TOML 聲明式規則映射** |
| **統一路由閘道工作台** | **轉發路由、上游節點與自建號池、協定規則**三合一集中管理，全部設定線上即時熱生效 |
| **上游查餘額與號池渲染** | 原生支援 **New-API（金鑰額度 / 系統權杖查個人錢包）與 Sub2API 即時查餘額**及低餘額預警；自建號池支援 **`aigate-pool-v2` 聲明式協定與任意 JSON 點路徑映射**（即時槽位並行、帳號明細與進度條） |
| **多級有序故障轉移鏈** | 支援 **`#1 -> #2 -> #3` 逐級降級備援**（同級依空閒槽位負載平衡、單節點模型映射、模型白名單）與路由級 **2K/4K/8K 像素縮水偵測與攔截重繪** |
| **多圖扇出與計費防呆** | **全域 `n=1..20` 並行拆單（預設 `10`）**，自動過濾 **Gemini `thought: true` 思考草圖**並嚴格依請求 `n` 截斷輸出，避免草圖誤判縮水或下游多倍扣費 |
| **零 OOM 與零漏鏈媒體管線** | 本地 `64KB` `206 Range` 或 **8MB S3/R2 Multipart 串流上傳**；自動清洗並轉存 JSON、Markdown 與 Gemini `text` 附帶的上游鏡像外鏈，絕不洩漏上游網域 |
| **零掉單升級與可觀測** | **核心級 `SO_REUSEPORT` 雙活重疊切換**（`0ms` 中斷、`300s` 優雅排空）、**零侵入唯讀採集原版 New-API** 與獨立脫敏公開狀態頁 `/status` |

---

## 介面預覽

<table>
  <tr>
    <td width="50%">
      <strong>路由閘道：轉發路由、多級備援鏈與縮水重繪</strong><br />
      <img src="../screenshots/zh/gateway-routes-dark.png" alt="AIGate 轉發路由與多級備援" width="100%" />
    </td>
    <td width="50%">
      <strong>路由閘道：商業上游餘額監控與自建號池聲明式卡片</strong><br />
      <img src="../screenshots/zh/gateway-upstreams-dark.png" alt="AIGate 上游餘額與自建號池" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>即時監控主控台（淺色模式）</strong><br />
      <img src="../screenshots/zh/dashboard-light.png" alt="AIGate 淺色主控台" width="100%" />
    </td>
    <td width="50%">
      <strong>獨立對外公開狀態頁（<code>/status</code> 訪客模式）</strong><br />
      <img src="../screenshots/zh/status-public.png" alt="AIGate 獨立公開狀態頁" width="100%" />
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <strong>行動端自適應工作台（即時總覽 / 轉發路由備援 / 商業站餘額與自建號池）</strong><br />
      <img src="../screenshots/zh/mobile-showcase.png" alt="AIGate 行動端自適應預覽" width="100%" />
    </td>
  </tr>
</table>

---

## 系統架構圖

```mermaid
flowchart LR
    Client["業務用戶端 / New-API / SDK"] --> Listener["閘道監聽層 (SO_REUSEPORT)"]
    Listener --> Guard["兩段式內容安全攔截 (<1ms 本地 + 可選 AI)"]
    Guard --> Adapter["多協定適配與聲明式 TOML 規則引擎"]
    Adapter --> Fanout["全域多圖並行拆分 (n=1..20 -> 並行 n=1 + n 截斷)"]
    Fanout --> Router["路由排程、縮水偵測與 #1->#2->#3 多級備援鏈"]
    Router --> Primary["主線路上游 (OpenAI / Gemini / 影片)"]
    Router --> Pools["商業上游節點與自建號池叢集"]
    Primary --> Media["零 OOM 媒體轉存與思考草圖過濾 (本地 / S3 / R2)"]
    Pools --> Media
    Media --> Scrubber["零漏鏈外鏈清洗、帳務故障 503 脫敏與安全回應"]
    Scrubber --> Client

    Poller["原版 New-API 唯讀日誌採集 + 上游餘額/號池輪詢"] --> Ring["記憶體 1440 分鐘環形緩衝 + DashMap"]
    Router -.-> Ring
    Ring --> Cache["Gzip + 5 秒預序列化快照快取"]
    Cache --> Console["內嵌 Vue 3 + ECharts 主控台 (/ops/dashboard & /status)"]
    Ring --> Alerts["飛書故障與低餘額去重預警"]
```

---

## 核心能力與架構設計

- **統一路由閘道工作台（轉發路由 / 上游節點 / 協定規則）**：集中配置路由前綴、`#1 -> #2 -> #3` 多級故障轉移鏈、2K/4K/8K 縮水攔截重繪、New-API / Sub2API 餘額監控與自建號池 JSON 映射。
- **全協定相容與計費防漏**：單一入口相容 OpenAI `/v1/*`、Gemini 原生與 Veo、非同步 `/v1/images/tasks` 及 3 款 New-API 配套外掛；自動排除 Gemini `thought: true` 草圖、依 `n` 截斷多餘圖片並轉存所有外鏈至自有 R2/S3 或本地 `/f/{key}`。

---

## 快速啟動

```bash
git clone https://github.com/yukkcat/aigate.git
cd aigate
cp .env.example .env
mkdir -p data && cp config.example.zh-CN.toml data/config.toml
docker compose pull && docker compose up -d
```

- **閘道轉發入口**：`http://127.0.0.1:18787`
- **管理監控主控台**：`http://127.0.0.1:18788/ops/dashboard`
- **公開狀態頁（可選）**：`http://127.0.0.1:18788/status`

---

## 零掉單熱更新 (`SO_REUSEPORT`)

```bash
docker compose pull
CONTAINER_NAME=aigate SERVICE_NAME=aigate AIGATE_IMAGE_TAG=v0.1.15 EXPECTED_VERSION=0.1.15 ./scripts/zero-drop-deploy.sh
```

完整技術細節、TOML 規則開發與外掛接入請參閱 [简体中文文档](../../README.zh-CN.md) 或 [English Documentation](../../README.md)。基於 [Apache-2.0 License](../../LICENSE) 開源。

## 聯絡我們

- **QQ 交流群**：[AiGate 交流群（1103851046）](https://qm.qq.com/q/L0I8BEaqas)
- **社群支援**：[Linux.do](https://linux.do)
- **問題回報與建議**：[GitHub Issues](https://github.com/yukkcat/aigate/issues) | [GitHub Discussions](https://github.com/yukkcat/aigate/discussions)
