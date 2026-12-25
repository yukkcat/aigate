<div align="center">

<picture>
  <source media="(prefers-color-scheme: light)" srcset="../../assets/logo-mark-light.svg" />
  <img src="../../assets/logo-mark-dark.svg" alt="AIGate Logo" width="72" height="72" />
</picture>

# AIGate

**단일 바이너리 무데이터베이스 Rust AI 멀티 프로토콜 게이트웨이, 업스트림 잔액 및 계정 풀 페일오버 엔진 & 실시간 운영 콘솔**

[English](../../README.md) | [简体中文](../../README.zh-CN.md) | [繁體中文](./README.zh-TW.md) | [日本語](./README.ja.md) | **한국어** | [Français](./README.fr.md) | [Deutsch](./README.de.md) | [Русский](./README.ru.md) | [Tiếng Việt](./README.vi.md)

[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)](https://www.rust-lang.org/)
[![Vue 3](https://img.shields.io/badge/Vue%203-ECharts-42b883?logo=vuedotjs)](https://vuejs.org/)
[![Zero-DB](https://img.shields.io/badge/Zero--DB-In--Memory-10b981)](#핵심-기능-및-아키텍처)
[![Zero-Drop](https://img.shields.io/badge/Hot%20Swap-Zero--Drop-3b82f6)](#무중단-업그레이드-so_reuseport)
[![i18n](https://img.shields.io/badge/i18n-9%20Langs-6366f1)](#ui-미리보기)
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

## 주요 특징

**AIGate**는 Vue 3 + ECharts 콘솔이 내장된 **외부 데이터베이스가 필요 없는 단일 Rust 바이너리**입니다. 멀티 프로토콜 정규화, 다단계 페일오버 체인, 업스트림 잔액 모니터링, 선언형 JSON 계정 풀 렌더링, 다중 이미지 병렬 팬아웃 및 과금 보호, 무누출 미디어 재호스팅, 2단계 콘텐츠 안전 가드 및 실시간 관측성을 하나로 통합합니다.

| 영역 | 주요 기능 |
| :--- | :--- |
| **배포 구조** | **단일 Rust 바이너리 + 내장 SPA** (외부 DB 불필요, 낮은 메모리 사용량) |
| **프로토콜 호환성** | **OpenAI 전체 `/v1/*` + Gemini 네이티브 + Veo + 비동기 작업 + 선언형 TOML 어댑터** |
| **통합 게이트웨이 워크스페이스** | **전달 라우트, 업스트림 노드 및 계정 풀, 프로토콜 규칙**을 한곳에서 핫리로드 관리 |
| **잔액 조회 및 풀 렌더링** | **New-API(키 한도 및 개인 지갑) + Sub2API 실시간 잔액 모니터링**, 잔액 부족 알림, **`aigate-pool-v2` 및 JSON 경로 기반 선언형 계정 풀 카드/테이블 렌더링** |
| **다단계 순서형 페일오버** | **`#1 -> #2 -> #3` 순차 페일오버 체인**(유휴 슬롯 부하 분산, 노드별 모델 매핑, **2K/4K/8K 해상도 축소 감지 및 재생성**) |
| **다중 이미지 및 과금 보호** | **글로벌 `n=1..20` 병렬 팬아웃(기본 `10`)**, **Gemini `thought: true` 초안 이미지 자동 제외**, 요청 `n` 기준 출력 개수 제한 |
| **무누출 미디어 파이프라인** | 로컬 `64KB` `206 Range` 또는 **8MB S3/R2 멀티파트 스트리밍**, JSON / Markdown / Gemini `text` 내 외부 이미지 URL 자동 재호스팅으로 업스트림 도메인 노출 차단 |
| **무중단 배포 및 관측성** | **커널 `SO_REUSEPORT` 무중단 핫스왑**(`0ms` 중단, `300s` 드레인), **읽기 전용 New-API 폴러**, 독립 공개 `/status` 페이지 |

---

## UI 미리보기

<table>
  <tr>
    <td width="50%">
      <strong>게이트웨이: 전달 라우트 및 다단계 페일오버</strong><br />
      <img src="../screenshots/en/gateway-routes-dark.png" alt="AIGate Forwarding Routes" width="100%" />
    </td>
    <td width="50%">
      <strong>게이트웨이: 업스트림 잔액 및 선언형 계정 풀</strong><br />
      <img src="../screenshots/en/gateway-upstreams-dark.png" alt="AIGate Upstream Balances & Pools" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>운영 콘솔 (라이트 모드)</strong><br />
      <img src="../screenshots/en/dashboard-light.png" alt="AIGate Operations Console Light" width="100%" />
    </td>
    <td width="50%">
      <strong>독립 공개 상태 페이지 (<code>/status</code> 게스트 모드)</strong><br />
      <img src="../screenshots/en/status-public.png" alt="AIGate Public Status Page" width="100%" />
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <strong>모바일 반응형 콘솔 (실시간 개요 / 전달 라우트 / 업스트림 잔액 및 계정 풀)</strong><br />
      <img src="../screenshots/en/mobile-showcase.png" alt="AIGate Mobile Responsive Console" width="100%" />
    </td>
  </tr>
</table>

---

## 핵심 기능 및 아키텍처

```bash
git clone https://github.com/yukkcat/aigate.git
cd aigate
cp .env.example .env
mkdir -p data && cp config.example.toml data/config.toml
docker compose pull && docker compose up -d
```

## 무중단 업그레이드 (`SO_REUSEPORT`)

```bash
docker compose pull
CONTAINER_NAME=aigate SERVICE_NAME=aigate AIGATE_IMAGE_TAG=v0.1.13 EXPECTED_VERSION=0.1.13 ./scripts/zero-drop-deploy.sh
```

자세한 아키텍처와 TOML 규칙 작성법은 [English README](../../README.md) 및 [Development Guide](../DEVELOPMENT.md)를 참고하세요. [Apache-2.0 License](../../LICENSE)로 배포됩니다.

## 문의 및 커뮤니티

- **QQ 그룹**: [AiGate 그룹 (1103851046)](https://qm.qq.com/q/L0I8BEaqas)
- **커뮤니티 지원**: [Linux.do](https://linux.do)
- **이슈 및 토론**: [GitHub Issues](https://github.com/yukkcat/aigate/issues) | [GitHub Discussions](https://github.com/yukkcat/aigate/discussions)
