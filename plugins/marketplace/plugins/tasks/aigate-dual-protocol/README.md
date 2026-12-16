---
translations:
  zh-CN: README.zh-CN.md
---
# AIGate Dual Protocol

Routes both native Gemini endpoints (`:generateContent`, `:streamGenerateContent`) and OpenAI image/chat endpoints (`/v1/images/generations`, `/v1/images/edits`, `/v1/chat/completions`) through a single New-API channel backed by [AIGate](https://github.com/yukkcat/aigate).

All routes are declared in `meta.relay` with `pass_through_body_enabled: true`, so requests execute directly in New-API's native Go relay engine with zero JS runtime overhead.

## Setup

1. Deploy [AIGate](https://github.com/yukkcat/aigate) and configure a dual-protocol channel prefix (such as `/gemini`).
2. Install **AIGate Dual Protocol** from the marketplace.
3. Create a **Task Plugin** channel (type 61) bound to `aigate-dual-protocol`.
4. Set **Base URL** to your AIGate channel prefix (default `http://127.0.0.1:18787/gemini`) and enter your upstream API key.
5. Add the model names you want to expose on the channel.

## Supported endpoints

- `POST /v1beta/models/{model}:generateContent`
- `POST /v1beta/models/{model}:streamGenerateContent`
- `POST /v1/models/{model}:generateContent`
- `POST /v1/models/{model}:streamGenerateContent`
- `POST /v1/images/generations`
- `POST /v1/images/edits`
- `POST /v1/chat/completions`

## Limits

- Requires a reachable AIGate instance configured with the target channel prefix.
- Raw request bodies pass straight through so 8K tiers, transparent outputs, and multipart uploads stay intact.
