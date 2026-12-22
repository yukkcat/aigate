<div align="center">

<picture>
  <source media="(prefers-color-scheme: light)" srcset="../../assets/logo-mark-light.svg" />
  <img src="../../assets/logo-mark-dark.svg" alt="AIGate Logo" width="72" height="72" />
</picture>

# AIGate

**Single-Binary, datenbankloses Rust-KI-Multiprotokoll-Gateway, Upstream-Saldo- & Pool-Failover-Engine und Echtzeit-Betriebskonsole**

[English](../../README.md) | [简体中文](../../README.zh-CN.md) | [繁體中文](./README.zh-TW.md) | [日本語](./README.ja.md) | [한국어](./README.ko.md) | [Français](./README.fr.md) | **Deutsch** | [Русский](./README.ru.md) | [Tiếng Việt](./README.vi.md)

[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)](https://www.rust-lang.org/)
[![Vue 3](https://img.shields.io/badge/Vue%203-ECharts-42b883?logo=vuedotjs)](https://vuejs.org/)
[![Zero-DB](https://img.shields.io/badge/Zero--DB-In--Memory-10b981)](#architektur-und-schnellstart)
[![Zero-Drop](https://img.shields.io/badge/Hot%20Swap-Zero--Drop-3b82f6)](#unterbrechungsfreies-upgrade-so_reuseport)
[![i18n](https://img.shields.io/badge/i18n-9%20Langs-6366f1)](#ui-vorschau)
[![Version v0.1.10](https://img.shields.io/badge/version-v0.1.10-111827)](https://github.com/yukkcat/aigate/releases/tag/v0.1.10)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](../../LICENSE)

<p align="center">
  <a href="https://github.com/yukkcat/aigate/releases/tag/v0.1.10">v0.1.10 Release</a>
  &nbsp;|&nbsp; <a href="../../CHANGELOG.md">Changelog</a>
</p>

<br />

<img src="../screenshots/en/dashboard-dark.png" alt="AIGate Operations Console (Dark)" width="100%" />

</div>

---

## Highlights

**AIGate** vereint in einer **einzigen Rust-Binärdatei ohne externe Datenbank** (mit eingebetteter Vue-3- + ECharts-Konsole) Multiprotokoll-Normalisierung, geordnete `#1 -> #2 -> #3`-Failover-Ketten, Live-Saldoprüfung für New-API & Sub2API, deklaratives JSON-Account-Pool-Rendering, `n > 1`-Parallelisierung mit strikter Ausgabebegrenzung, leckfreies Medien-Rehosting und Echtzeit-Telemetrie.

| Bereich | Highlights |
| :--- | :--- |
| **Deployment** | **Einzelne Rust-Binärdatei + eingebettete SPA**, keine externe Datenbank |
| **Protokolle** | **OpenAI `/v1/*` komplett + Gemini nativ + Veo + asynchrone Tasks + deklarative TOML-Adapter** |
| **Gateway-Arbeitsbereich** | **Weiterleitungsrouten, Upstream-Knoten & Account-Pools sowie Protokollregeln** an einem Ort mit Live-Hot-Reload |
| **Salden & JSON-Pools** | **New-API- (Key-Limit & persönliches Wallet) und Sub2API-Saldoüberwachung**, Niedrigsaldo-Warnungen und **deklaratives `aigate-pool-v2`- / JSONPath-Pool-Rendering** |
| **Mehrstufiges Failover** | **`#1 -> #2 -> #3`-Kaskade** mit Slot-Lastverteilung, Modell-Remapping und **2K/4K/8K-Auflösungsschutz mit Neuzeichnung** |
| **Mehrbild- & Abrechnungsschutz** | **Globaler `n=1..20`-Fan-Out (Standard `10`)**, Filterung von Gemini-`thought: true`-Entwürfen und Begrenzung auf `requested_n` |
| **Leckfreie Medien-Pipeline** | Lokales `64KB`-`206 Range`-Streaming oder **8MB S3/R2 Multipart**, automatisches Rehosting externer Bild-URLs in JSON, Markdown und Gemini-`text` |
| **Zero-Drop-Upgrades** | **Kernel-`SO_REUSEPORT`-Hot-Swap** (`0ms` Ausfall, `300s` Drain), schreibgeschützter New-API-Poller und öffentliche `/status`-Seite |

---

## UI-Vorschau

<table>
  <tr>
    <td width="50%">
      <strong>Gateway: Weiterleitungsrouten &amp; Mehrstufiges Failover</strong><br />
      <img src="../screenshots/en/gateway-routes-dark.png" alt="AIGate Forwarding Routes" width="100%" />
    </td>
    <td width="50%">
      <strong>Gateway: Upstream-Salden &amp; Deklarative Account-Pools</strong><br />
      <img src="../screenshots/en/gateway-upstreams-dark.png" alt="AIGate Upstream Balances & Pools" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>Betriebskonsole (Heller Modus)</strong><br />
      <img src="../screenshots/en/dashboard-light.png" alt="AIGate Operations Console Light" width="100%" />
    </td>
    <td width="50%">
      <strong>Isolierte öffentliche Statusseite (<code>/status</code>)</strong><br />
      <img src="../screenshots/en/status-public.png" alt="AIGate Public Status Page" width="100%" />
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <strong>Responsive Mobile-Konsole (Echtzeit-Übersicht / Weiterleitungsrouten / Upstream-Salden &amp; Pools)</strong><br />
      <img src="../screenshots/en/mobile-showcase.png" alt="AIGate Mobile Responsive Console" width="100%" />
    </td>
  </tr>
</table>

---

## Architektur und Schnellstart

```bash
git clone https://github.com/yukkcat/aigate.git
cd aigate
cp .env.example .env
mkdir -p data && cp config.example.toml data/config.toml
docker compose pull && docker compose up -d
```

## Unterbrechungsfreies Upgrade (`SO_REUSEPORT`)

```bash
docker compose pull
CONTAINER_NAME=aigate SERVICE_NAME=aigate AIGATE_IMAGE_TAG=v0.1.10 EXPECTED_VERSION=0.1.10 ./scripts/zero-drop-deploy.sh
```

Weitere Details finden Sie in der [englischen README](../../README.md) und im [Development Guide](../DEVELOPMENT.md). Veröffentlicht unter der [Apache-2.0-Lizenz](../../LICENSE).

## Kontakt & Community

- **QQ-Gruppe**: [AiGate Group (1103851046)](https://qm.qq.com/q/L0I8BEaqas)
- **Community-Support**: [Linux.do](https://linux.do)
- **Support**: [GitHub Issues](https://github.com/yukkcat/aigate/issues) | [GitHub Discussions](https://github.com/yukkcat/aigate/discussions)
