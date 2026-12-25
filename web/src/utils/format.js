import { t, locale } from "../i18n";

export const GROUP_PALETTE = [
  "#34d399", "#a78bfa", "#fbbf24", "#f472b6",
  "#38bdf8", "#fb923c", "#2dd4bf", "#c084fc",
];

export function groupCurveColor(idx) {
  return GROUP_PALETTE[idx % GROUP_PALETTE.length];
}

export function fmtNum(n) {
  const num = Number(n || 0);
  if (!Number.isFinite(num)) return "0";
  return Math.round(num).toLocaleString("en-US");
}

export function fmtCompactCn(n) {
  const num = Number(n || 0);
  if (!Number.isFinite(num) || num <= 0) return "0";
  if (locale.value === "zh-CN" || locale.value === "zh-TW") {
    if (num >= 10000) return (num / 10000).toFixed(1) + t("common.unitWan");
    return Math.round(num).toLocaleString("en-US");
  }
  if (num >= 1000000) return (num / 1000000).toFixed(1) + "M";
  if (num >= 10000) return (num / 1000).toFixed(1) + "k";
  return Math.round(num).toLocaleString("en-US");
}

const BUILTIN_RULE_KEY_MAP = {
  "openai-image": "openai_image",
  "gemini-dual": "gemini_dual",
  "video-standard": "video_standard",
  "gemini-video": "gemini_video",
  "openai-standard": "openai_standard",
  "gemini-standard": "gemini_standard",
};

export function formatRuleName(rl) {
  if (!rl) return "";
  if (rl.builtin && BUILTIN_RULE_KEY_MAP[rl.id]) {
    const k = `routes.builtinName_${BUILTIN_RULE_KEY_MAP[rl.id]}`;
    const v = t(k);
    if (v && v !== k) return v;
  }
  return rl.name || rl.id || "";
}

export function formatRuleDesc(rl, fallbackStr = "") {
  if (!rl) return fallbackStr;
  if (rl.builtin && BUILTIN_RULE_KEY_MAP[rl.id]) {
    const k = `routes.builtinDesc_${BUILTIN_RULE_KEY_MAP[rl.id]}`;
    const v = t(k);
    if (v && v !== k) return v;
  }
  return rl.description || fallbackStr;
}

export function fmtRpm(v) {
  const n = Number(v || 0);
  if (!Number.isFinite(n) || n <= 0) return "0";
  return n >= 10 ? String(Math.round(n)) : n.toFixed(1);
}

export function fmtMinShort(mIdx) {
  const dayMin = ((mIdx + 480) % 1440 + 1440) % 1440;
  const hh = String(Math.floor(dayMin / 60)).padStart(2, "0");
  const mm = String(dayMin % 60).padStart(2, "0");
  return hh + ":" + mm;
}

export function fmtMinFull(mIdx) {
  const ms = mIdx * 60000 + 8 * 3600000;
  const iso = new Date(ms).toISOString();
  return iso.slice(5, 10) + " " + iso.slice(11, 16);
}

export function fmtIsoToCstShort(isoStr, fallbackStr) {
  if (!isoStr || typeof isoStr !== "string") return fallbackStr || "—";
  const d = new Date(isoStr);
  if (Number.isNaN(d.getTime())) return fallbackStr || isoStr;
  const cst = new Date(d.getTime() + 8 * 3600000).toISOString();
  return cst.slice(5, 10) + " " + cst.slice(11, 19);
}

export function isRelayUpstreamProvider(provider) {
  return provider === "relay-only" || provider === "new-api" || provider === "sub2api";
}

export function fmtUsd(v) {
  const n = Number(v || 0);
  if (!Number.isFinite(n)) return "$0.00";
  if (Math.abs(n) >= 10000) return "$" + n.toLocaleString("en-US", { minimumFractionDigits: 0, maximumFractionDigits: 0 });
  return "$" + n.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 });
}

export function summarizeFilteredPools(pools) {
  let enabledPools = 0, onlinePools = 0;
  let relayUpstreams = 0, onlineRelayUpstreams = 0;
  let totalAccounts = 0, activeAccounts = 0, limitedAccounts = 0, abnormalAccounts = 0, disabledAccounts = 0;
  let remainingQuota = 0, unlimitedCount = 0, unknownCount = 0;
  let inflight = 0, slotLimit = 0, availableSlots = 0;
  let total24h = 0, success24h = 0, failed24h = 0;

  for (const p of pools || []) {
    if (isRelayUpstreamProvider(p.provider)) {
      if (p.enabled) {
        relayUpstreams += 1;
        if (p.connected) onlineRelayUpstreams += 1;
      }
      continue;
    }
    if (!p.enabled) continue;
    enabledPools += 1;
    if (p.connected) onlinePools += 1;
    const ac = p.accounts || {};
    const cc = p.concurrency || {};
    const tr = p.traffic24h || {};
    totalAccounts += ac.total || 0;
    activeAccounts += ac.active || 0;
    limitedAccounts += ac.limited || 0;
    abnormalAccounts += ac.abnormal || 0;
    disabledAccounts += ac.disabled || 0;
    remainingQuota += ac.remainingQuota || 0;
    unlimitedCount += ac.unlimitedCount || 0;
    unknownCount += ac.unknownCount || 0;
    inflight += cc.inflight || 0;
    slotLimit += cc.slotLimit || 0;
    availableSlots += cc.availableSlots || 0;
    total24h += tr.total || 0;
    success24h += tr.success || 0;
    failed24h += tr.failed || 0;
  }
  const valid24 = success24h + failed24h;
  const validSuccessPct24h = valid24 > 0 ? ((success24h / valid24) * 100) : 100;
  return {
    enabledPools, onlinePools,
    relayUpstreams, onlineRelayUpstreams,
    totalAccounts, activeAccounts, limitedAccounts, abnormalAccounts, disabledAccounts,
    remainingQuota, unlimitedCount, unknownCount,
    inflight, slotLimit, availableSlots,
    total24h, validSuccessPct24h,
  };
}

export function eventBadgeMeta(kind) {
  switch (kind) {
    case "fallback_rescued": return { cls: "ok", text: t("events.kindRescued") };
    case "fallback_safety": return { cls: "warn", text: t("events.kindFallbackSafety") };
    case "fallback_failed": return { cls: "danger", text: t("events.kindFailed") };
    case "fallback_cap":
    case "fallback_cap_skipped": return { cls: "warn", text: t("events.kindCap") };
    case "size_shrink": return { cls: "warn", text: t("events.kindShrink") };
    case "route_error": return { cls: "danger", text: t("events.kindRouteErr") };
    case "feishu_recovery": return { cls: "ok", text: t("events.kindRecovery") };
    case "ops_control": return { cls: "info", text: t("events.kindControl") };
    case "content_blocked": return { cls: "warn", text: t("events.kindContentBlocked") };
    case "circuit_open": return { cls: "warn", text: t("events.kindCircuitOpen") };
    case "circuit_recovered": return { cls: "ok", text: t("events.kindCircuitRecovered") };
    default: return { cls: "", text: kind || t("events.kindSystem") };
  }
}
