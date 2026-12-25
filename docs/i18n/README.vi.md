<div align="center">

<picture>
  <source media="(prefers-color-scheme: light)" srcset="../../assets/logo-mark-light.svg" />
  <img src="../../assets/logo-mark-dark.svg" alt="AIGate Logo" width="72" height="72" />
</picture>

# AIGate

**Cổng AI đa giao thức viết bằng Rust (một file thực thi duy nhất, không cần CSDL), bộ chuyển dự phòng đa tầng, giám sát số dư upstream & bảng điều khiển thời gian thực**

[English](../../README.md) | [简体中文](../../README.zh-CN.md) | [繁體中文](./README.zh-TW.md) | [日本語](./README.ja.md) | [한국어](./README.ko.md) | [Français](./README.fr.md) | [Deutsch](./README.de.md) | [Русский](./README.ru.md) | **Tiếng Việt**

[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)](https://www.rust-lang.org/)
[![Vue 3](https://img.shields.io/badge/Vue%203-ECharts-42b883?logo=vuedotjs)](https://vuejs.org/)
[![Zero-DB](https://img.shields.io/badge/Zero--DB-In--Memory-10b981)](#khởi-chạy-nhanh)
[![Zero-Drop](https://img.shields.io/badge/Hot%20Swap-Zero--Drop-3b82f6)](#nâng-cấp-không-gián-đoạn-so_reuseport)
[![i18n](https://img.shields.io/badge/i18n-9%20Langs-6366f1)](#giao-diện-trực-quan)
[![Version v0.1.12](https://img.shields.io/badge/version-v0.1.12-111827)](https://github.com/yukkcat/aigate/releases/tag/v0.1.12)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](../../LICENSE)

<p align="center">
  <a href="https://github.com/yukkcat/aigate/releases/tag/v0.1.12">v0.1.12 Release</a>
  &nbsp;|&nbsp; <a href="../../CHANGELOG.md">Changelog</a>
</p>

<br />

<img src="../screenshots/en/dashboard-dark.png" alt="AIGate Operations Console (Dark)" width="100%" />

</div>

---

## Điểm nổi bật

**AIGate** tích hợp trong **một file nhị phân Rust duy nhất không phụ thuộc cơ sở dữ liệu ngoài** (kèm giao diện Vue 3 + ECharts nhúng sẵn): chuyển đổi đa giao thức, chuỗi dự phòng theo thứ tự `#1 -> #2 -> #3`, theo dõi số dư New-API & Sub2API, hiển thị pool tài khoản bằng JSON khai báo, tách luồng tạo nhiều ảnh `n > 1` kèm giới hạn chống tính phí thừa, lưu trữ media chống rò rỉ tên miền gốc và giám sát trực tiếp.

| Hạng mục | Tính năng nổi bật |
| :--- | :--- |
| **Kiến trúc** | **Một file nhị phân Rust + SPA nhúng**, không cần CSDL ngoài |
| **Tương thích giao thức** | **Trọn bộ OpenAI `/v1/*` + Gemini gốc + Veo + tác vụ bất đồng bộ + quy tắc TOML khai báo** |
| **Không gian Cổng hợp nhất** | **Tuyến chuyển tiếp, nút upstream & pool tài khoản, quy tắc giao thức** quản lý tập trung và nạp nóng tức thì |
| **Số dư & Pool JSON** | **Theo dõi số dư New-API (hạn mức khóa & ví cá nhân) và Sub2API**, cảnh báo số dư thấp, **hiển thị pool khai báo `aigate-pool-v2` / JSONPath** kèm số luồng đồng thời |
| **Dự phòng đa tầng** | **Chuỗi `#1 -> #2 -> #3`** cân bằng tải theo slot trống, ánh xạ tên model và **phát hiện/vẽ lại khi ảnh 2K/4K/8K bị giảm độ phân giải** |
| **Bảo vệ tính phí đa ảnh** | **Tách song song `n=1..20` (mặc định `10`)**, tự động lọc ảnh nháp suy nghĩ Gemini `thought: true` và giới hạn đúng `requested_n` ảnh |
| **Media chống rò rỉ** | Streaming `64KB` `206 Range` cục bộ hoặc **8MB S3/R2 Multipart**, tự động chuyển lưu liên kết ảnh từ JSON, Markdown và phần `text` của Gemini |
| **Nâng cấp không rớt đơn** | **Hot-swap nhân `SO_REUSEPORT`** (`0ms` gián đoạn, xả `300s`), bộ thu thập chỉ đọc cho New-API và trang trạng thái công khai `/status` |

---

## Giao diện trực quan

<table>
  <tr>
    <td width="50%">
      <strong>Cổng: Tuyến chuyển tiếp &amp; dự phòng đa tầng</strong><br />
      <img src="../screenshots/en/gateway-routes-dark.png" alt="AIGate Forwarding Routes" width="100%" />
    </td>
    <td width="50%">
      <strong>Cổng: Số dư upstream &amp; pool tài khoản khai báo</strong><br />
      <img src="../screenshots/en/gateway-upstreams-dark.png" alt="AIGate Upstream Balances & Pools" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>Bảng điều khiển (Chế độ sáng)</strong><br />
      <img src="../screenshots/en/dashboard-light.png" alt="AIGate Operations Console Light" width="100%" />
    </td>
    <td width="50%">
      <strong>Trang trạng thái công khai độc lập (<code>/status</code>)</strong><br />
      <img src="../screenshots/en/status-public.png" alt="AIGate Public Status Page" width="100%" />
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <strong>Giao diện di động thích ứng (Tổng quan / Tuyến chuyển tiếp / Số dư upstream &amp; pool)</strong><br />
      <img src="../screenshots/en/mobile-showcase.png" alt="AIGate Mobile Responsive Console" width="100%" />
    </td>
  </tr>
</table>

---

## Khởi chạy nhanh

```bash
git clone https://github.com/yukkcat/aigate.git
cd aigate
cp .env.example .env
mkdir -p data && cp config.example.toml data/config.toml
docker compose pull && docker compose up -d
```

## Nâng cấp không gián đoạn (`SO_REUSEPORT`)

```bash
docker compose pull
CONTAINER_NAME=aigate SERVICE_NAME=aigate AIGATE_IMAGE_TAG=v0.1.12 EXPECTED_VERSION=0.1.12 ./scripts/zero-drop-deploy.sh
```

Xem chi tiết đầy đủ tại [English README](../../README.md) và [Development Guide](../DEVELOPMENT.md). Phát hành theo [Giấy phép Apache-2.0](../../LICENSE).

## Liên hệ & Cộng đồng

- **Nhóm QQ**: [AiGate Group (1103851046)](https://qm.qq.com/q/L0I8BEaqas)
- **Hỗ trợ cộng đồng**: [Linux.do](https://linux.do)
- **Hỗ trợ**: [GitHub Issues](https://github.com/yukkcat/aigate/issues) | [GitHub Discussions](https://github.com/yukkcat/aigate/discussions)
