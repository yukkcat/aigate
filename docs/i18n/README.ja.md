<div align="center">

<picture>
  <source media="(prefers-color-scheme: light)" srcset="../../assets/logo-mark-light.svg" />
  <img src="../../assets/logo-mark-dark.svg" alt="AIGate Logo" width="72" height="72" />
</picture>

# AIGate

**単一バイナリ・ゼロデータベースの Rust 製 AI マルチプロトコルゲートウェイ、上流残高＆プールフェイルオーバーエンジン＆リアルタイム運用コンソール**

[English](../../README.md) | [简体中文](../../README.zh-CN.md) | [繁體中文](./README.zh-TW.md) | **日本語** | [한국어](./README.ko.md) | [Français](./README.fr.md) | [Deutsch](./README.de.md) | [Русский](./README.ru.md) | [Tiếng Việt](./README.vi.md)

[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)](https://www.rust-lang.org/)
[![Vue 3](https://img.shields.io/badge/Vue%203-ECharts-42b883?logo=vuedotjs)](https://vuejs.org/)
[![Zero-DB](https://img.shields.io/badge/Zero--DB-In--Memory-10b981)](#主な機能とアーキテクチャ)
[![Zero-Drop](https://img.shields.io/badge/Hot%20Swap-Zero--Drop-3b82f6)](#無停止アップデート-so_reuseport)
[![i18n](https://img.shields.io/badge/i18n-9%20Langs-6366f1)](#ui-プレビュー)
[![Version v0.1.13](https://img.shields.io/badge/version-v0.1.13-111827)](https://github.com/yukkcat/aigate/releases/tag/v0.1.13)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](../../LICENSE)

<p align="center">
  <a href="https://github.com/yukkcat/aigate/releases/tag/v0.1.13">v0.1.13 Release</a>
  &nbsp;|&nbsp; <a href="../../CHANGELOG.md">Changelog</a>
</p>

<br />

<img src="../screenshots/en/dashboard-dark.png" alt="AIGate Operations Console (Dark)" width="100%" />

</div>

---

## 主な特徴

**AIGate** は Vue 3 + ECharts コンソールを内蔵した**外部データベース不要の単一 Rust バイナリ**です。マルチプロトコル変換、多段フェイルオーバー、上流残高監視、宣言的 JSON アカウントプール描画、複数画像並列分割と枚数上限保護、ゼロリークメディア再ホスト、2段階コンテンツ安全フィルタ、リアルタイム監視を単一プロセスで提供します。

| 領域 | 特徴 |
| :--- | :--- |
| **デプロイ構成** | **単一 Rust バイナリ + 内蔵 SPA**（外部 DB 不要、低メモリ消費） |
| **プロトコル対応** | **OpenAI 全 `/v1/*` + Gemini ネイティブ + Veo + 非同期タスク + 宣言的 TOML アダプタ** |
| **統合ゲートウェイ画面** | **転送ルート・上流ノード＆アカウントプール・プロトコルルール**を一元管理し即座にホットリロード |
| **残高監視＆プール描画** | **New-API（キー枠＆個人ウォレット）と Sub2API の残高監視**・低残高アラート、**`aigate-pool-v2` / JSON パスによる宣言的アカウントプール描画**（リアルタイム同時実行スロット表示） |
| **多段フェイルオーバー** | **`#1 -> #2 -> #3` 順序付きフェイルオーバーチェーン**（空きスロット分散、モデル名マッピング、**2K/4K/8K 解像度縮小検知＆再描画**） |
| **複数枚生成＆課金保護** | **グローバル `n=1..20` 並列分割（既定 `10`）**、**Gemini `thought: true` 思考下書き画像の除外**、要求 `n` 枚への厳密な出力上限カット |
| **ゼロ OOM＆ゼロリーク保存** | ローカル `64KB` `206 Range` または **8MB S3/R2 Multipart**、JSON / Markdown / Gemini `text` 内の外部画像 URL を自動再ホストして上流ドメイン漏洩を防止 |
| **無停止更新＆可観測性** | **カーネル `SO_REUSEPORT` 無停止ホットスワップ**（`0ms` 断、`300s` ドレイン）、**New-API 読み取り専用ポーラー**、公開 `/status` ページ |

---

## UI プレビュー

<table>
  <tr>
    <td width="50%">
      <strong>ゲートウェイ：転送ルート＆多段フェイルオーバー</strong><br />
      <img src="../screenshots/en/gateway-routes-dark.png" alt="AIGate Forwarding Routes" width="100%" />
    </td>
    <td width="50%">
      <strong>ゲートウェイ：上流残高監視＆宣言的アカウントプール</strong><br />
      <img src="../screenshots/en/gateway-upstreams-dark.png" alt="AIGate Upstream Balances & Pools" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>運用コンソール（ライトモード）</strong><br />
      <img src="../screenshots/en/dashboard-light.png" alt="AIGate Operations Console Light" width="100%" />
    </td>
    <td width="50%">
      <strong>独立公開ステータスページ（<code>/status</code> ゲストモード）</strong><br />
      <img src="../screenshots/en/status-public.png" alt="AIGate Public Status Page" width="100%" />
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <strong>モバイル対応コンソール（リアルタイム概要 / 転送ルート / 上流残高＆アカウントプール）</strong><br />
      <img src="../screenshots/en/mobile-showcase.png" alt="AIGate Mobile Responsive Console" width="100%" />
    </td>
  </tr>
</table>

---

## システムアーキテクチャ

```mermaid
flowchart LR
    Client["クライアント / New-API / SDK"] --> Listener["ゲートウェイリスナー (SO_REUSEPORT)"]
    Listener --> Guard["2段階安全フィルタ (<1ms ローカル + 任意 AI)"]
    Guard --> Adapter["マルチプロトコル変換 & 宣言的 TOML エンジン"]
    Adapter --> Fanout["グローバル n 並列分割 (n=1..20 -> 並列 n=1 + n 上限)"]
    Fanout --> Router["ルート制御・縮小検知 & #1->#2->#3 フェイルオーバー"]
    Router --> Primary["プライマリ上流 (OpenAI / Gemini / 動画)"]
    Router --> Pools["監視付き上流ノード & 自前アカウントプール"]
    Primary --> Media["ゼロ OOM メディア再ホスト & 思考画像除外 (ローカル / S3 / R2)"]
    Pools --> Media
    Media --> Scrubber["ゼロリーク URL 書換・課金障害マスク・安全応答"]
    Scrubber --> Client

    Poller["New-API 読み取り専用ログ収集 + 残高/プール監視"] --> Ring["インメモリ 1440 分リングバッファ + DashMap"]
    Router -.-> Ring
    Ring --> Cache["Gzip + 5 秒事前シリアライズキャッシュ"]
    Cache --> Console["内蔵 Vue 3 + ECharts コンソール (/ops/dashboard & /status)"]
    Ring --> Alerts["Feishu 障害 & 低残高アラート"]
```

---

## 主な機能とアーキテクチャ

- **統合ゲートウェイワークスペース**：転送ルート、`#1 -> #2 -> #3` 多段フェイルオーバー、2K/4K/8K 縮小再描画、New-API / Sub2API 残高監視、宣言的 JSON アカウントプール、TOML プロトコルルールを単一画面で管理。
- **クイックスタート**：

```bash
git clone https://github.com/yukkcat/aigate.git
cd aigate
cp .env.example .env
mkdir -p data && cp config.example.toml data/config.toml
docker compose pull && docker compose up -d
```

## 無停止アップデート (`SO_REUSEPORT`)

```bash
docker compose pull
CONTAINER_NAME=aigate SERVICE_NAME=aigate AIGATE_IMAGE_TAG=v0.1.13 EXPECTED_VERSION=0.1.13 ./scripts/zero-drop-deploy.sh
```

詳細は [English README](../../README.md) および [Development Guide](../DEVELOPMENT.md) を参照してください。[Apache-2.0 License](../../LICENSE) の下で公開されています。

## コミュニティ・お問い合わせ

- **QQ グループ**：[AiGate 交流群（1103851046）](https://qm.qq.com/q/L0I8BEaqas)
- **コミュニティサポート**：[Linux.do](https://linux.do)
- **Issue / Discussion**：[GitHub Issues](https://github.com/yukkcat/aigate/issues) | [GitHub Discussions](https://github.com/yukkcat/aigate/discussions)
