<div align="center">

<picture>
  <source media="(prefers-color-scheme: light)" srcset="../../assets/logo-mark-light.svg" />
  <img src="../../assets/logo-mark-dark.svg" alt="AIGate Logo" width="72" height="72" />
</picture>

# AIGate

**Однофайловый Rust AI-мультипротокольный шлюз без внешней БД, движок отказоустойчивости пулов и балансов апстримов, и консоль мониторинга**

[English](../../README.md) | [简体中文](../../README.zh-CN.md) | [繁體中文](./README.zh-TW.md) | [日本語](./README.ja.md) | [한국어](./README.ko.md) | [Français](./README.fr.md) | [Deutsch](./README.de.md) | **Русский** | [Tiếng Việt](./README.vi.md)

[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)](https://www.rust-lang.org/)
[![Vue 3](https://img.shields.io/badge/Vue%203-ECharts-42b883?logo=vuedotjs)](https://vuejs.org/)
[![Zero-DB](https://img.shields.io/badge/Zero--DB-In--Memory-10b981)](#быстрый-старт)
[![Zero-Drop](https://img.shields.io/badge/Hot%20Swap-Zero--Drop-3b82f6)](#обновление-без-простоя-so_reuseport)
[![i18n](https://img.shields.io/badge/i18n-9%20Langs-6366f1)](#обзор-интерфейса)
[![Version v0.1.11](https://img.shields.io/badge/version-v0.1.11-111827)](https://github.com/yukkcat/aigate/releases/tag/v0.1.11)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](../../LICENSE)

<p align="center">
  <a href="https://github.com/yukkcat/aigate/releases/tag/v0.1.11">v0.1.11 Release</a>
  &nbsp;|&nbsp; <a href="../../CHANGELOG.md">Changelog</a>
</p>

<br />

<img src="../screenshots/en/dashboard-dark.png" alt="AIGate Operations Console (Dark)" width="100%" />

</div>

---

## Ключевые возможности

**AIGate** объединяет в **одном бинарном файле Rust без внешней базы данных** (со встроенной консолью Vue 3 + ECharts) конвертацию протоколов, многоуровневый фейловер `#1 -> #2 -> #3`, мониторинг балансов New-API и Sub2API, декларативный рендеринг JSON-пулов аккаунтов, параллельную генерацию `n > 1` с защитой от перерасхода, потоковое пересохранение медиа без утечки доменов и наблюдаемость в реальном времени.

| Направление | Возможности |
| :--- | :--- |
| **Архитектура** | **Единый бинарник Rust + встроенное SPA**, нулевая зависимость от внешних БД |
| **Протоколы** | **Полный OpenAI `/v1/*` + нативный Gemini + Veo + асинхронные задачи + декларативные TOML-правила** |
| **Единый раздел Шлюза** | **Маршруты, апстримы и пулы аккаунтов, протокольные правила** в одном рабочем пространстве с горячей перезагрузкой |
| **Балансы и JSON-пулы** | **Мониторинг баланса New-API (лимит ключа и личный кошелёк) и Sub2API**, алерты низкого баланса и **декларативные карточки пулов (`aigate-pool-v2` / JSONPath)** |
| **Каскадный фейловер** | **Цепочки `#1 -> #2 -> #3`** с балансировкой по свободным слотам, маппингом моделей и **защитой от сжатия 2K/4K/8K с перерисовкой** |
| **Защита биллинга при `n`** | **Параллельный fan-out `n=1..20` (по умолчанию `10`)**, фильтрация черновиков Gemini `thought: true` и жёсткое ограничение ответа до `requested_n` |
| **Медиа без утечек** | Локальный стриминг `64KB` `206 Range` или **8MB S3/R2 Multipart**, автоматический рехостинг внешних ссылок из JSON, Markdown и текстовых частей Gemini |
| **Обновление без простоя** | **Горячая замена через `SO_REUSEPORT`** (`0ms` простоя, `300s` дренаж), read-only сборщик логов New-API и публичная страница `/status` |

---

## Обзор интерфейса

<table>
  <tr>
    <td width="50%">
      <strong>Шлюз: Маршруты и многоуровневый фейловер</strong><br />
      <img src="../screenshots/en/gateway-routes-dark.png" alt="AIGate Forwarding Routes" width="100%" />
    </td>
    <td width="50%">
      <strong>Шлюз: Балансы апстримов и декларативные пулы аккаунтов</strong><br />
      <img src="../screenshots/en/gateway-upstreams-dark.png" alt="AIGate Upstream Balances & Pools" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>Консоль управления (Светлая тема)</strong><br />
      <img src="../screenshots/en/dashboard-light.png" alt="AIGate Operations Console Light" width="100%" />
    </td>
    <td width="50%">
      <strong>Изолированная публичная страница статуса (<code>/status</code>)</strong><br />
      <img src="../screenshots/en/status-public.png" alt="AIGate Public Status Page" width="100%" />
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <strong>Адаптивная мобильная консоль (Обзор / Маршруты / Балансы и пулы аккаунтов)</strong><br />
      <img src="../screenshots/en/mobile-showcase.png" alt="AIGate Mobile Responsive Console" width="100%" />
    </td>
  </tr>
</table>

---

## Быстрый старт

```bash
git clone https://github.com/yukkcat/aigate.git
cd aigate
cp .env.example .env
mkdir -p data && cp config.example.toml data/config.toml
docker compose pull && docker compose up -d
```

## Обновление без простоя (`SO_REUSEPORT`)

```bash
docker compose pull
CONTAINER_NAME=aigate SERVICE_NAME=aigate AIGATE_IMAGE_TAG=v0.1.11 EXPECTED_VERSION=0.1.11 ./scripts/zero-drop-deploy.sh
```

Подробная документация доступна в [English README](../../README.md) и [Development Guide](../DEVELOPMENT.md). Лицензия: [Apache-2.0](../../LICENSE).

## Контакты и сообщество

- **Группа QQ**: [AiGate Group (1103851046)](https://qm.qq.com/q/L0I8BEaqas)
- **Поддержка сообщества**: [Linux.do](https://linux.do)
- **Поддержка**: [GitHub Issues](https://github.com/yukkcat/aigate/issues) | [GitHub Discussions](https://github.com/yukkcat/aigate/discussions)
