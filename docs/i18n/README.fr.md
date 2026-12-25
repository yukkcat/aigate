<div align="center">

<picture>
  <source media="(prefers-color-scheme: light)" srcset="../../assets/logo-mark-light.svg" />
  <img src="../../assets/logo-mark-dark.svg" alt="AIGate Logo" width="72" height="72" />
</picture>

# AIGate

**Passerelle IA multi-protocole en Rust (binaire unique, sans base de données), moteur de bascule multi-pools, suivi de solde amont et console temps réel**

[English](../../README.md) | [简体中文](../../README.zh-CN.md) | [繁體中文](./README.zh-TW.md) | [日本語](./README.ja.md) | [한국어](./README.ko.md) | **Français** | [Deutsch](./README.de.md) | [Русский](./README.ru.md) | [Tiếng Việt](./README.vi.md)

[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)](https://www.rust-lang.org/)
[![Vue 3](https://img.shields.io/badge/Vue%203-ECharts-42b883?logo=vuedotjs)](https://vuejs.org/)
[![Zero-DB](https://img.shields.io/badge/Zero--DB-In--Memory-10b981)](#architecture-et-démarrage-rapide)
[![Zero-Drop](https://img.shields.io/badge/Hot%20Swap-Zero--Drop-3b82f6)](#mise-à-niveau-sans-coupure-so_reuseport)
[![i18n](https://img.shields.io/badge/i18n-9%20Langs-6366f1)](#aperçu-de-linterface)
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

## Points forts

**AIGate** réunit dans un **unique binaire Rust sans base de données externe** (avec console Vue 3 + ECharts embarquée) la normalisation multi-protocole, le basculement ordonné `#1 -> #2 -> #3`, la surveillance des soldes New-API / Sub2API, le rendu déclaratif JSON des pools de comptes, la parallélisation `n > 1` avec plafonnement anti-surfacturation, le ré-hébergement média sans fuite de domaine et l'observabilité en temps réel.

| Domaine | Capacités |
| :--- | :--- |
| **Empreinte** | **Binaire Rust unique + SPA embarquée**, aucune base de données externe |
| **Compatibilité** | **OpenAI `/v1/*` complet + Gemini natif + Veo + tâches asynchrones + règles TOML déclaratives** |
| **Espace Passerelle unifié** | **Routes de transfert, nœuds amont & pools de comptes, et règles protocolaires** gérés à chaud au même endroit |
| **Soldes amont & Pools JSON** | **Suivi en direct des soldes New-API (clé & portefeuille personnel) et Sub2API**, alertes de solde bas, et **rendu déclaratif `aigate-pool-v2` / JSONPath** avec concurrence en temps réel |
| **Bascule multi-niveaux** | **Chaînes `#1 -> #2 -> #3`** avec équilibrage par slots libres, remappage de modèles et **détection/re-génération des réductions 2K/4K/8K** |
| **Protection multi-images** | **Fan-out global `n=1..20` (défaut `10`)**, filtrage des brouillons Gemini `thought: true` et plafonnement strict à `requested_n` |
| **Pipeline média zéro fuite** | Streaming `64KB` `206 Range` local ou **Multipart S3/R2 `8MB`**, ré-hébergement automatique des URL d'images dans JSON, Markdown et parties `text` Gemini |
| **Mises à jour sans coupure** | **Hot-swap noyau `SO_REUSEPORT`** (`0ms` d'interruption, drain `300s`), collecteur New-API en lecture seule et page publique `/status` |

---

## Aperçu de l'interface

<table>
  <tr>
    <td width="50%">
      <strong>Passerelle : Routes de transfert &amp; bascule multi-niveaux</strong><br />
      <img src="../screenshots/en/gateway-routes-dark.png" alt="AIGate Forwarding Routes" width="100%" />
    </td>
    <td width="50%">
      <strong>Passerelle : Soldes amont &amp; pools de comptes déclaratifs</strong><br />
      <img src="../screenshots/en/gateway-upstreams-dark.png" alt="AIGate Upstream Balances & Pools" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>Console d'exploitation (Mode clair)</strong><br />
      <img src="../screenshots/en/dashboard-light.png" alt="AIGate Operations Console Light" width="100%" />
    </td>
    <td width="50%">
      <strong>Page de statut publique isolée (<code>/status</code>)</strong><br />
      <img src="../screenshots/en/status-public.png" alt="AIGate Public Status Page" width="100%" />
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <strong>Console mobile responsive (Vue globale / Routes de transfert / Soldes amont &amp; pools)</strong><br />
      <img src="../screenshots/en/mobile-showcase.png" alt="AIGate Mobile Responsive Console" width="100%" />
    </td>
  </tr>
</table>

---

## Architecture et démarrage rapide

```bash
git clone https://github.com/yukkcat/aigate.git
cd aigate
cp .env.example .env
mkdir -p data && cp config.example.toml data/config.toml
docker compose pull && docker compose up -d
```

## Mise à niveau sans coupure (`SO_REUSEPORT`)

```bash
docker compose pull
CONTAINER_NAME=aigate SERVICE_NAME=aigate AIGATE_IMAGE_TAG=v0.1.13 EXPECTED_VERSION=0.1.13 ./scripts/zero-drop-deploy.sh
```

Consultez le [README anglais complet](../../README.md) et le [Guide de développement](../DEVELOPMENT.md) pour tous les détails. Publié sous [Licence Apache-2.0](../../LICENSE).

## Contact et communauté

- **Groupe QQ** : [AiGate Group (1103851046)](https://qm.qq.com/q/L0I8BEaqas)
- **Support communautaire** : [Linux.do](https://linux.do)
- **Support** : [GitHub Issues](https://github.com/yukkcat/aigate/issues) | [GitHub Discussions](https://github.com/yukkcat/aigate/discussions)
