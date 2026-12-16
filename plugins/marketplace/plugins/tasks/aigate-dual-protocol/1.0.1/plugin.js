// AIGate Dual-Protocol Native Passthrough Relay Plugin for New-API (API v1)
//
// Features:
// 1. Zero-JS runtime overhead: declarative `meta.relay` table runs 100% inside New-API's Go relay engine.
// 2. 100% raw request body passthrough (`pass_through_body_enabled: true`):
//    forwards 8K/4K/2K/512 tiers, transparent RGBA, lossless upscale, multi-layer decomposition,
//    PDF/MP4/YouTube multimodal inputs, and multipart/form-data file uploads untouched to AIGate.
// 3. Zero model-list maintenance: add new models directly in the New-API channel settings without editing this plugin.
// 4. Protocol-adaptive output (with `/gemini` Base URL):
//    - Gemini protocol (`:generateContent` / `:streamGenerateContent`) -> native inlineData Base64 (or R2 URL when `["TEXT"]` is requested)
//    - OpenAI protocol (`/v1/images/generations`, `/v1/images/edits`, `/v1/chat/completions`, `/v1/responses`) -> R2/CDN URL by default (or `b64_json` when requested)

export const meta = {
  apiVersion: 1,
  key: "aigate-dual-protocol",
  name: {
    en: "AIGate Dual Protocol",
    zh: "AIGate 双协议直通",
  },
  icon: "Gemini.Color",
  description: {
    en: "Dual-protocol Go relay for Gemini and OpenAI image/chat endpoints via AIGate",
    zh: "通过 AIGate 单渠道同时透传 Gemini 原生与 OpenAI 画图/对话协议",
  },
  version: "1.0.1",
  website: "https://github.com/yukkcat/aigate",
  author: {name: "AIGate", url: "https://github.com/yukkcat/aigate"},
  baseUrl: "http://127.0.0.1:18787/gemini",
  keyHint: {
    en: "Upstream API key (set Base URL to your AIGate Gemini channel, e.g. http://127.0.0.1:18787/gemini)",
    zh: "填写对应上游密钥（Base URL 填 AIGate 的 Gemini 双协议渠道地址，如 http://127.0.0.1:18787/gemini）",
  },
  relay: [
    {
      incoming_path: "/v1beta/models/{model}:streamGenerateContent",
      upstream_path: "/v1beta/models/{model}:streamGenerateContent?alt=sse",
      pass_through_body_enabled: true,
    },
    {
      incoming_path: "/v1beta/models/{model}:generateContent",
      upstream_path: "/v1beta/models/{model}:generateContent",
      pass_through_body_enabled: true,
    },
    {
      incoming_path: "/v1/models/{model}:streamGenerateContent",
      upstream_path: "/v1beta/models/{model}:streamGenerateContent?alt=sse",
      pass_through_body_enabled: true,
    },
    {
      incoming_path: "/v1/models/{model}:generateContent",
      upstream_path: "/v1beta/models/{model}:generateContent",
      pass_through_body_enabled: true,
    },
    {
      incoming_path: "/v1/images/generations",
      upstream_path: "/v1/images/generations",
      pass_through_body_enabled: true,
    },
    {
      incoming_path: "/v1/images/edits",
      upstream_path: "/v1/images/edits",
      pass_through_body_enabled: true,
    },
    {
      incoming_path: "/v1/chat/completions",
      upstream_path: "/v1/chat/completions",
      pass_through_body_enabled: true,
    },
    {
      incoming_path: "/v1/responses",
      upstream_path: "/v1/responses",
      pass_through_body_enabled: true,
    },
  ],
};
