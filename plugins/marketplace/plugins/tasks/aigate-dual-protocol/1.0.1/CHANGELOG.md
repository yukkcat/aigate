---
changelogVersion: 1
plugin: "aigate-dual-protocol"
version: "1.0.1"
locale: "en"
translations:
  zh-CN: "CHANGELOG.zh-CN.md"
---
# Changelog

## [1.0.1]

### Added

- Route Gemini (`:generateContent`, `:streamGenerateContent`) and OpenAI (`/v1/images/generations`, `/v1/images/edits`, `/v1/chat/completions`) requests through one New-API channel backed by AIGate.
- Preserve raw request bodies end-to-end with native Go relay passthrough (`pass_through_body_enabled: true`) so new parameters and models work without plugin changes.
