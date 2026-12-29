<script setup>
import { ref, computed, watch, onMounted } from "vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import CustomSelect from "./CustomSelect.vue";
import {
  store,
  toast,
  loadSettingsCenter,
  toggleRouteSwitch,
  resetCircuitBreaker,
  postRuleAction,
  openRuleEditorModal,
  postGatewayKeyAction,
  openKeyEditorModal,
  revealGatewayKeySecret,
  resolveSiteLabel,
} from "../state/store";
import { fmtNum, fmtUsd, fmtIsoToCstShort, summarizeFilteredPools, isRelayUpstreamProvider, formatRuleName, formatRuleDesc } from "../utils/format";
import { t } from "../i18n";

const subTab = computed({
  get: () => {
    const cur = store.routesSubTab;
    return cur === "nodes" || cur === "keys" || cur === "rules" ? cur : "channels";
  },
  set: (v) => {
    store.routesSubTab = v === "nodes" || v === "keys" || v === "rules" ? v : "channels";
  },
});

const winKey = ref("h1");
const routeFilter = ref("all");
const nodeFilter = ref("all");
const keyFilter = ref("all");
const ruleFilter = ref("all");
const expandedCards = ref({});

onMounted(() => {
  if (!store.isGuest && !store.settings.loaded) {
    loadSettingsCenter(false);
  }
});

watch(subTab, () => {
  if (!store.isGuest && !store.settings.loaded) {
    loadSettingsCenter(false);
  }
});

function loadSavedViewMode() {
  try {
    const saved = window.localStorage.getItem("aigate_gateway_view")
      || window.localStorage.getItem("aigate_routes_view")
      || window.localStorage.getItem("aigate_upstreams_view");
    if (saved === "cards" || saved === "table") return saved;
  } catch (_) {}
  return "cards";
}
const viewMode = ref(loadSavedViewMode());
function setViewMode(mode) {
  viewMode.value = mode === "table" ? "table" : "cards";
  try {
    window.localStorage.setItem("aigate_gateway_view", viewMode.value);
  } catch (_) {}
}
function toggleCardDetail(key) {
  expandedCards.value = { ...expandedCards.value, [key]: !expandedCards.value[key] };
}

function safePct(val, fallback = 100) {
  const n = Number(val);
  return Number.isFinite(n) ? n : fallback;
}

const telemetryWin = computed(() => store.data?.upstreamTelemetry?.windows?.[winKey.value] || null);
const upSum = computed(() => telemetryWin.value?.summary || {});
const upNodes = computed(() => (Array.isArray(telemetryWin.value?.nodes) ? telemetryWin.value.nodes : []));
const upChannels = computed(() => (Array.isArray(telemetryWin.value?.channels) ? telemetryWin.value.channels : []));
const availableRulesList = computed(() => (Array.isArray(store.settings.data?.availableRules) ? store.settings.data.availableRules : []));
const gatewayKeysList = computed(() => (Array.isArray(store.settings.data?.gatewayKeys) ? store.settings.data.gatewayKeys : []));
const gatewayAuthCfg = computed(() => store.settings.data?.gatewayAuth || { requireGatewayKey: true, allowTrustedPeersCompat: true, brandSlug: "aigate" });

const winOptions = computed(() => [
  { value: "m5", label: t("zoom.m5") },
  { value: "h1", label: t("zoom.h1Full") },
  { value: "h24", label: t("zoom.h24Full") },
]);

const subTabOptions = computed(() => [
  { value: "channels", label: t("pools.tabChannels"), count: mergedRoutes.value.length || upChannels.value.length || "" },
  { value: "nodes", label: t("pools.tabNodes"), count: upNodes.value.length || "" },
  { value: "keys", label: t("gwKeys.tabKeys"), count: gatewayKeysList.value.length || "" },
  { value: "rules", label: t("settings.tabRules"), count: availableRulesList.value.length || "" },
]);

/* ============================================================================
 * Tab 1: Forwarding Routes
 * ========================================================================== */
function normalizeRouteKindValue(k) {
  return k === "gemini_dual" ? "gemini_dual" : "openai";
}

function resolveRuleCategory(rl) {
  if (!rl) return "openai_image";
  const p = String(rl.protocol || "").trim().toLowerCase();
  if (
    p === "openai_video"
    || p === "gemini_video"
    || p === "video"
    || rl.video_async?.enabled
    || rl.id === "video-standard"
    || rl.id === "gemini-video"
  ) {
    return "openai_video";
  }
  if (p === "openai_standard" || rl.id === "openai-standard") return "openai_standard";
  if (p === "gemini_standard" || rl.id === "gemini-standard") return "gemini_standard";
  if (p.includes("gemini")) return "gemini_dual";
  return "openai_image";
}

function resolveRouteCategory(rc) {
  const rid = String(rc?.rule || "").trim();
  if (rid) {
    const found = availableRulesList.value.find((r) => r.id === rid);
    if (found) return resolveRuleCategory(found);
    if (rid.includes("video")) return "openai_video";
    if (rid === "openai-standard") return "openai_standard";
    if (rid === "gemini-standard") return "gemini_standard";
    if (rid.includes("gemini")) return "gemini_dual";
  }
  return normalizeRouteKindValue(rc?.kind) === "gemini_dual" ? "gemini_dual" : "openai_image";
}

function categoryBadgeInfo(cat) {
  switch (cat) {
    case "gemini_dual":
      return { short: t("routes.catGemDualShort"), full: t("routes.catGemDualFull"), cls: "purple" };
    case "openai_video":
      return { short: t("routes.catVideoShort"), full: t("routes.catVideoFull"), cls: "purple" };
    case "openai_standard":
      return { short: t("routes.catOaiStdShort"), full: t("routes.catOaiStdFull"), cls: "info" };
    case "gemini_standard":
      return { short: t("routes.catGemStdShort"), full: t("routes.catGemStdFull"), cls: "purple" };
    default:
      return { short: t("routes.catOaiImgShort"), full: t("routes.catOaiImgFull"), cls: "info" };
  }
}

function routeHasConfiguredChain(item) {
  if (item?.ch && typeof item.ch.hasChain === "boolean") return item.ch.hasChain;
  const rc = item?.rc;
  if (!rc || !Array.isArray(rc.upstreams)) return false;
  const enabledUps = rc.upstreams.filter((u) => u && u.enabled !== false && ((u.pool_id && u.pool_id.trim()) || (u.origin && u.origin.trim())));
  return enabledUps.length >= 2;
}

function routeEnableFallback(item) {
  if (typeof item?.rc?.enable_fallback === "boolean") return item.rc.enable_fallback;
  if (typeof item?.ch?.enableFallback === "boolean") return item.ch.enableFallback;
  return Boolean(item?.ch?.hasFailover);
}

function routeShrinkEnabled(item) {
  if (typeof item?.rc?.size_intercept_enabled === "boolean") return item.rc.size_intercept_enabled;
  if (typeof item?.ch?.sizeInterceptEnabled === "boolean") return item.ch.sizeInterceptEnabled;
  return false;
}

function routeCanShrinkRedraw(item) {
  return resolveRouteCategory(item?.rc) === "gemini_dual" && routeHasConfiguredChain(item);
}

function onToggleRouteFallback(item) {
  const prefix = item?.rc?.prefix || item?.ch?.prefix;
  if (!prefix) return;
  const next = !routeEnableFallback(item);
  const lbl = item?.rc?.label || item?.ch?.label || prefix;
  toggleRouteSwitch(
    prefix,
    { enable_fallback: next },
    next ? t("routes.toastFallbackOn", { name: lbl }) : t("routes.toastFallbackOff", { name: lbl })
  );
}

function onToggleRouteShrink(item) {
  const prefix = item?.rc?.prefix || item?.ch?.prefix;
  if (!prefix) return;
  const next = !routeShrinkEnabled(item);
  const lbl = item?.rc?.label || item?.ch?.label || prefix;
  toggleRouteSwitch(
    prefix,
    { size_intercept_enabled: next },
    next ? t("routes.toastShrinkOn", { name: lbl }) : t("routes.toastShrinkOff", { name: lbl })
  );
}

function routePrimaryDisplay(item) {
  if (item?.ch?.primaryOriginDisplay) return item.ch.primaryOriginDisplay;
  const all = Array.isArray(store.settings.data?.pools) ? store.settings.data.pools : [];
  const resolvePoolName = (pid) => {
    const found = all.find((p) => p.id === pid || p.name === pid);
    return found ? found.name : pid;
  };
  if (Array.isArray(item?.rc?.upstreams) && item.rc.upstreams.length > 0) {
    const enabled = item.rc.upstreams.filter((u) => u && u.enabled !== false && ((u.pool_id && u.pool_id.trim()) || (u.origin && u.origin.trim())));
    if (enabled.length > 0) {
      const minPri = Math.min(...enabled.map((u) => Number(u.priority || 1)));
      const top = enabled.filter((u) => Number(u.priority || 1) === minPri);
      return top
        .map((u) => {
          const base = (u.label && u.label.trim()) || (u.pool_id ? resolvePoolName(u.pool_id) : u.origin);
          return top.length >= 2 && Number(u.weight || 1) > 1 ? `${base} ×${u.weight}` : base;
        })
        .join(" + ");
    }
  }
  return "";
}

function routeCustomTimeoutSec(item) {
  const v = Number(item?.rc?.timeout_sec || item?.ch?.timeoutSec || 0);
  return Number.isFinite(v) && v >= 30 ? Math.floor(v) : 0;
}

function channelChainSummary(rc) {
  const all = Array.isArray(store.settings.data?.pools) ? store.settings.data.pools : [];
  const resolvePoolName = (id) => {
    const found = all.find((p) => p.id === id);
    return found ? found.name : id;
  };
  if (Array.isArray(rc?.upstreams) && rc.upstreams.length > 0) {
    const enabled = rc.upstreams.filter((u) => u && u.enabled !== false && ((u.pool_id && u.pool_id.trim()) || (u.origin && u.origin.trim())));
    if (enabled.length > 0) {
      const minPri = Math.min(...enabled.map((u) => Number(u.priority || 1)));
      const byPri = new Map();
      for (const u of enabled) {
        const p = Number(u.priority || 1);
        if (p <= minPri) continue;
        if (!byPri.has(p)) byPri.set(p, []);
        byPri.get(p).push(u);
      }
      const pris = Array.from(byPri.keys()).sort((a, b) => a - b);
      return pris
        .map((p) => {
          const grp = byPri.get(p);
          const names = grp.map((u) => (u.label && u.label.trim()) || (u.pool_id ? resolvePoolName(u.pool_id) : u.origin));
          return `#${p} ${names.join(" + ")}`;
        })
        .join(" -> ");
    }
  }
  return "";
}

const channelTelemetryByPrefix = computed(() => {
  const m = new Map();
  for (const ch of upChannels.value) {
    if (ch && ch.prefix) m.set(ch.prefix, ch);
  }
  return m;
});

const mergedRoutes = computed(() => {
  const drafts = Array.isArray(store.settings.draftRoutes) ? store.settings.draftRoutes : [];
  if (drafts.length) {
    return drafts.map((rc, idx) => ({
      idx,
      rc,
      ch: channelTelemetryByPrefix.value.get(rc.prefix) || null,
    }));
  }
  return upChannels.value.map((ch, idx) => ({
    idx: typeof ch.index === "number" ? ch.index : idx,
    rc: {
      id: ch.id || ch.prefix,
      label: ch.label,
      prefix: ch.prefix,
      kind: ch.kind,
      rule: ch.rule,
      upstreams: Array.isArray(ch.upstreamsHealth) ? ch.upstreamsHealth : [],
      enable_fallback: Boolean(ch.enableFallback ?? ch.hasFailover),
      size_intercept_enabled: Boolean(ch.sizeInterceptEnabled),
    },
    ch,
  }));
});

const failoverRoutesCount = computed(() =>
  mergedRoutes.value.filter((it) => routeHasConfiguredChain(it)).length
);
const primaryOnlyRoutesCount = computed(() =>
  mergedRoutes.value.length - failoverRoutesCount.value
);
const routeFilterOptions = computed(() => [
  { value: "all", label: t("pools.filterAllRoutes"), badges: mergedRoutes.value.length ? [{ text: String(mergedRoutes.value.length), tone: "muted" }] : [] },
  { value: "failover", label: t("pools.filterFailoverRoutes"), badges: [{ text: String(failoverRoutesCount.value), tone: failoverRoutesCount.value > 0 ? "ok" : "muted" }] },
  { value: "primary", label: t("pools.filterPrimaryRoutes"), badges: [{ text: String(primaryOnlyRoutesCount.value), tone: "muted" }] },
]);
const filteredRoutes = computed(() => {
  if (routeFilter.value === "failover") return mergedRoutes.value.filter((it) => routeHasConfiguredChain(it));
  if (routeFilter.value === "primary") return mergedRoutes.value.filter((it) => !routeHasConfiguredChain(it));
  return mergedRoutes.value;
});

function routeEffectivePct(ch) {
  if (!ch) return 100;
  if ((ch.deliveredValidTotal || 0) > 0) return safePct(ch.deliveredValidPct, 100);
  if ((ch.primaryValidTotal || 0) > 0) return safePct(ch.primaryValidPct, 100);
  return 100;
}

function routeHasValidSamples(ch) {
  return Boolean(ch && ((ch.deliveredValidTotal || 0) > 0 || (ch.primaryValidTotal || 0) > 0));
}

function routeIsAlert(item) {
  const ch = item?.ch;
  if (!ch || !routeHasValidSamples(ch)) return false;
  const totalValid = (ch.deliveredValidTotal || 0) || (ch.primaryValidTotal || 0);
  return totalValid >= 5 && routeEffectivePct(ch) < 90;
}

function routeStatusBadge(item) {
  const ch = item.ch;
  if ((ch?.inflight || 0) > 0) return { text: t("pools.inflightTag", { n: fmtNum(ch.inflight) }), cls: "ok mono", dot: true };
  if (routeHasValidSamples(ch)) {
    const pct = routeEffectivePct(ch);
    return { text: `${pct.toFixed(1)}%`, cls: pct >= 98 ? "ok mono" : (pct >= 90 ? "warn mono" : "danger mono"), dot: true };
  }
  if (routeHasConfiguredChain(item)) {
    if (routeEnableFallback(item)) return { text: t("settings.fbEnabledBadge"), cls: "ok", dot: true };
    return { text: t("routes.failoverPausedBadge"), cls: "" };
  }
  return { text: t("pools.idleState"), cls: "" };
}

let channelModalSyncSeq = 0;

function openAddChannelDirect() {
  const launch = () => {
    store.settings.editingChannelIdx = -1;
    store.settings.editingChannel = null;
    store.modals.channelEditor = true;
  };
  if (store.settings.loaded) {
    launch();
    loadSettingsCenter(true);
  } else {
    loadSettingsCenter(true).then(launch);
  }
}

function openEditChannelDirect(rc, idx) {
  const resolveTarget = () => {
    const list = Array.isArray(store.settings.draftRoutes) ? store.settings.draftRoutes : [];
    const targetIdx = idx >= 0 && idx < list.length && list[idx]?.prefix === rc?.prefix
      ? idx
      : list.findIndex((r) => r && ((rc?.prefix && r.prefix === rc.prefix) || (rc?.id && r.id === rc.id)));
    return targetIdx >= 0 ? { idx: targetIdx, route: list[targetIdx] } : null;
  };
  const launch = () => {
    const found = resolveTarget();
    if (!found) return null;
    const snap = JSON.stringify(found.route);
    store.settings.editingChannelIdx = found.idx;
    store.settings.editingChannel = JSON.parse(snap);
    store.modals.channelEditor = true;
    return snap;
  };
  if (store.settings.loaded) {
    const openSnap = launch();
    if (openSnap !== null) {
      const seq = ++channelModalSyncSeq;
      const targetPrefix = rc?.prefix || "";
      const targetId = rc?.id || "";
      loadSettingsCenter(true).then(() => {
        if (seq !== channelModalSyncSeq || !store.modals.channelEditor) return;
        const list = Array.isArray(store.settings.draftRoutes) ? store.settings.draftRoutes : [];
        const freshIdx = list.findIndex((r) => r && ((targetPrefix && r.prefix === targetPrefix) || (targetId && r.id === targetId)));
        if (freshIdx < 0) return;
        const freshSnap = JSON.stringify(list[freshIdx]);
        if (freshSnap === openSnap) return;
        if (!store.modalDirty.channelEditor) {
          store.settings.editingChannelIdx = freshIdx;
          store.settings.editingChannel = JSON.parse(freshSnap);
        } else {
          toast(t("channelModal.bgRefreshConflictWarn"), "warn");
        }
      });
      return;
    }
  }
  loadSettingsCenter(true).then(launch);
}

function copyPrefixUrl(prefix) {
  const full = `${window.location.origin}${prefix || "/openai"}`;
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(full).then(() => toast(`${t("updater.copied")}: ${full}`));
  } else {
    toast(full);
  }
}

/* ============================================================================
 * Tab 2: Upstream Nodes & Account Pools
 * ========================================================================== */
function isAccountPoolNode(n) {
  if (!n) return false;
  return (
    Boolean(n.isSelfPool)
    || n.provider === "pool"
    || n.provider === "gpt2api-go"
    || n.provider === "gpt2api"
    || n.provider === "standard-json"
    || n.provider === "custom-json"
    || Boolean(n.accounts && n.accounts.total > 0)
  );
}

function isNodeActive(n) {
  if (!n) return false;
  if ((n.total || 0) > 0 || (n.inflight || 0) > 0) return true;
  const ps = poolSnapForNode(n);
  return Boolean(ps && ((ps.concurrency?.inflight || 0) > 0 || (ps.traffic24h?.total || 0) > 0));
}

const activeNodesCount = computed(() =>
  upNodes.value.filter((n) => isNodeActive(n)).length
);
const apiUpstreamsCount = computed(() =>
  upNodes.value.filter((n) => !isAccountPoolNode(n)).length
);
const poolNodesCount = computed(() =>
  upNodes.value.filter((n) => isAccountPoolNode(n)).length
);
const nodeFilterOptions = computed(() => [
  { value: "all", label: t("pools.filterAllNodes"), badges: upNodes.value.length ? [{ text: String(upNodes.value.length), tone: "muted" }] : [] },
  { value: "active", label: t("pools.filterActive"), badges: [{ text: String(activeNodesCount.value), tone: activeNodesCount.value > 0 ? "ok" : "muted" }] },
  { value: "api", label: t("pools.filterApiUpstreams"), badges: [{ text: String(apiUpstreamsCount.value), tone: "muted" }] },
  { value: "pools", label: t("pools.filterPools"), badges: [{ text: String(poolNodesCount.value), tone: "muted" }] },
]);
const filteredUpNodes = computed(() => {
  if (nodeFilter.value === "active") {
    return upNodes.value.filter((n) => isNodeActive(n));
  }
  if (nodeFilter.value === "api") {
    return upNodes.value.filter((n) => !isAccountPoolNode(n));
  }
  if (nodeFilter.value === "pools") {
    return upNodes.value.filter((n) => isAccountPoolNode(n));
  }
  return upNodes.value;
});
const totalTodayUsedUsd = computed(() => {
  let acc = 0;
  for (const n of upNodes.value) {
    if (n.balance?.supported && Number(n.balance.todayUsedUsd || 0) > 0) {
      acc += Number(n.balance.todayUsedUsd || 0);
    }
  }
  return acc;
});

const allPools = computed(() => (Array.isArray(store.data?.accountPools?.pools) ? store.data.accountPools.pools : []));
const poolMapById = computed(() => {
  const m = new Map();
  for (const p of allPools.value) {
    if (p && p.id) m.set(p.id, p);
  }
  return m;
});
const monitoredPools = computed(() => allPools.value.filter((p) => !isRelayUpstreamProvider(p.provider)));
const accountMonitoredPools = computed(() => monitoredPools.value.filter((p) => p.accounts && p.accounts.total > 0));
const poolSummary = computed(() => summarizeFilteredPools(accountMonitoredPools.value));

function poolSnapForNode(n) {
  return n?.poolId ? (poolMapById.value.get(n.poolId) || null) : null;
}

function toneColorVar(tone) {
  switch (tone) {
    case "ok": return "var(--st-ok)";
    case "warn": return "var(--st-warn)";
    case "danger": return "var(--st-danger)";
    case "info": return "var(--st-info, #60a5fa)";
    case "purple": return "var(--st-purple)";
    default: return "var(--st-text)";
  }
}

function nodeSingleTag(n) {
  const prov = n.provider;
  const roles = Array.isArray(n.roles) ? n.roles : [];
  if (prov === "new-api") return { text: "New-API", cls: "info mono" };
  if (prov === "sub2api") return { text: "Sub2API", cls: "purple mono" };
  if (prov === "custom-json") return { text: t("settings.provCustomBadge"), cls: "purple" };
  if (prov === "relay-only") {
    return { text: t("pools.roleBackup"), cls: "ok mono" };
  }
  if (prov === "pool" || prov === "standard-json" || prov === "gpt2api-go" || prov === "gpt2api" || (n.accounts && n.accounts.total > 0)) {
    return { text: t("pools.poolBadge"), cls: "info" };
  }
  if (prov === "route-origin" && n.isSelfPool) return { text: t("pools.poolBadge"), cls: "info" };
  if (prov === "route-origin" && roles.includes("backup")) return { text: t("pools.roleBackup"), cls: "ok" };
  if (prov === "route-origin") return { text: t("pools.apiUpstreamTag"), cls: "" };
  return null;
}

function nodeSubParts(n) {
  const roles = Array.isArray(n.roles) ? n.roles : [];
  const routes = Array.isArray(n.linkedRoutes) ? n.linkedRoutes : [];
  const hasPri = roles.includes("primary");
  const hasBak = roles.includes("backup");
  const roleTxt = hasPri && hasBak ? t("pools.roleBoth") : (hasBak ? t("pools.roleBackup") : (hasPri ? t("pools.rolePrimary") : ""));
  const origin = String(n.originDisplay || "").trim();
  const sameAsName = origin && origin.toLowerCase() === String(n.name || "").trim().toLowerCase();
  const parts = [];
  if (origin && !sameAsName) {
    parts.push(origin);
  } else if (roleTxt) {
    parts.push(roleTxt);
  }
  if (routes.length) {
    const head = routes.slice(0, 2).join(", ");
    parts.push(routes.length > 2 ? `${head} +${routes.length - 2}` : head);
  } else if (origin && !sameAsName && roleTxt) {
    parts.push(roleTxt);
  }
  const fullParts = [];
  if (roleTxt) fullParts.push(roleTxt);
  if (origin) fullParts.push(origin);
  if (routes.length) fullParts.push(routes.join(", "));
  if (!n.connected && n.lastError) fullParts.push(n.lastError);
  return {
    text: parts.join(" | "),
    title: fullParts.join(" | "),
  };
}

function balancePct(bal) {
  if (!bal || !bal.supported || bal.unlimited) return 0;
  const tot = Number(bal.totalUsd || 0);
  if (!(tot > 0)) return 0;
  return Math.max(4, Math.min(100, Math.round((Number(bal.remainingUsd || 0) / tot) * 100)));
}

function balanceBarCls(bal) {
  if (!bal) return "";
  if (bal.lowAlert) return "danger";
  const pct = balancePct(bal);
  if (pct < 15) return "danger";
  if (pct < 30) return "warn";
  return "";
}

function accountSegs(ac) {
  const tot = Math.max(0, ac?.total || 0);
  const act = Math.max(0, ac?.active || 0);
  const lim = Math.max(0, ac?.limited || 0);
  const abn = Math.max(0, (ac?.abnormal || 0) + (ac?.disabled || 0));
  const denom = Math.max(1, tot, act + lim + abn);
  return {
    actPct: (act / denom) * 100,
    limPct: (lim / denom) * 100,
    abnPct: (abn / denom) * 100,
    actInt: Math.round((act / denom) * 100),
  };
}

function poolView(p) {
  const ac = p.accounts || {};
  const cc = p.concurrency || {};
  const tr = p.traffic24h || {};
  const tot = Math.max(0, ac.total || 0);
  const act = Math.max(0, ac.active || 0);
  const lim = Math.max(0, ac.limited || 0);
  const abn = Math.max(0, (ac.abnormal || 0) + (ac.disabled || 0));
  const denom = Math.max(1, tot, act + lim + abn);
  const actPct = (act / denom) * 100;
  const limPct = (lim / denom) * 100;
  const abnPct = (abn / denom) * 100;
  const display = p.display && typeof p.display === "object" ? p.display : null;
  const displayProgress = display?.progress && Array.isArray(display.progress.segments) && display.progress.segments.length
    ? (() => {
        const segs = display.progress.segments;
        const sumV = segs.reduce((accV, s) => accV + Math.max(0, Number(s.value || 0)), 0);
        const totalV = Math.max(1, Number(display.progress.total || 0), sumV);
        return {
          label: display.progress.label || "",
          total: Number(display.progress.total || sumV),
          summary: display.progress.summary || segs.map((s) => `${s.label} ${fmtNum(s.value)}`).join(" / "),
          segments: segs.map((s) => ({
            label: s.label,
            value: Number(s.value || 0),
            pct: Math.max(0, Math.min(100, (Math.max(0, Number(s.value || 0)) / totalV) * 100)),
            color: toneColorVar(s.tone || "ok"),
          })),
        };
      })()
    : null;
  return {
    tot, act, lim, abn, actPct, limPct, abnPct,
    display, displayProgress,
    siteTagTxt: resolveSiteLabel(p.site),
    checkedStr: fmtIsoToCstShort(ac.lastCheckedAt, p.lastSyncCst),
    ac, cc, tr,
  };
}

function hasCardDetails(p, pv) {
  if (!p || !pv) return false;
  if (pv.display) {
    return (Array.isArray(pv.display.rows) && pv.display.rows.length > 0)
      || (Array.isArray(pv.display.metrics) && (pv.display.metrics.length > 3 || pv.display.metrics.some((m) => m && m.sub)));
  }
  return false;
}

function nodeIsAlert(n) {
  if (!n || !n.enabled) return false;
  if (!n.connected || n.balance?.lowAlert) return true;
  return (n.validTotal || 0) >= 5 && safePct(n.validSuccessPct, 100) < 90;
}

function cardStatusBadge(n, pv) {
  if (!n.enabled) return { text: t("pools.disabled"), cls: "" };
  if (!n.connected) return { text: t("pools.offline"), cls: "danger", dot: true };
  if ((n.inflight || 0) > 0) return { text: t("pools.inflightTag", { n: fmtNum(n.inflight) }), cls: "ok mono", dot: true };
  if ((n.validTotal || 0) > 0 && safePct(n.validSuccessPct, 100) < 95) {
    const pct = safePct(n.validSuccessPct, 0);
    return { text: `${pct.toFixed(1)}%`, cls: pct < 90 ? "danger mono" : "warn mono", dot: true };
  }
  if (n.balance?.supported && n.balance.lowAlert) return { text: t("pools.lowBalShort"), cls: "danger", dot: true };
  if (pv?.display?.badge) return { text: pv.display.badge, cls: pv.display.badgeTone || "ok", dot: true };
  if (pv && pv.tot > 0 && pv.limPct >= 50) return { text: t("pools.highLimited", { pct: pv.limPct.toFixed(1) }), cls: "warn mono", dot: true };
  if (pv && pv.tot > 0) return { text: t("pools.healthyBadge", { val: `${pv.actPct.toFixed(1)}%` }), cls: "ok mono", dot: true };
  if ((n.total || 0) > 0 || n.balance?.supported) return { text: t("pools.onlineText"), cls: "ok", dot: true };
  return { text: t("pools.idleState"), cls: "" };
}

function openDirectAddPool() {
  if (!store.settings.loaded) loadSettingsCenter(true);
  store.settings.editingPool = null;
  store.modals.poolEditor = true;
}

function openEditNodeById(poolId) {
  const launch = () => {
    const cfgPools = Array.isArray(store.settings.data?.pools) ? store.settings.data.pools : [];
    const extra = cfgPools.find((cp) => cp.id === poolId) || {};
    const snap = allPools.value.find((sp) => sp.id === poolId) || {};
    store.settings.editingPool = Object.assign({}, snap, extra);
    store.modals.poolEditor = true;
  };
  if (!store.settings.loaded) {
    loadSettingsCenter(true).then(launch);
  } else {
    launch();
  }
}

function openTrackBalanceForOrigin(row) {
  const launch = () => {
    const isPool = Boolean(row?.isSelfPool);
    store.settings.editingPool = {
      name: row.name || row.originDisplay || "",
      origin: row.originUrl || "",
      originDisplay: row.originDisplay || "",
      provider: isPool ? "pool" : "new-api",
      site: "shared",
      maxInflight: 0,
      lowBalanceUsd: isPool ? 0 : 10,
    };
    store.modals.poolEditor = true;
  };
  if (!store.settings.loaded) {
    loadSettingsCenter(true).then(launch);
  } else {
    launch();
  }
}

/* ============================================================================
 * Tab 3: Protocol Rules
 * ========================================================================== */
const routesUsingRuleMap = computed(() => {
  const m = new Map();
  for (const item of mergedRoutes.value) {
    const rid = String(item.rc?.rule || "").trim();
    if (!rid) continue;
    if (!m.has(rid)) m.set(rid, []);
    m.get(rid).push(item.rc.label || item.rc.prefix || rid);
  }
  return m;
});

const imageRulesCount = computed(() =>
  availableRulesList.value.filter((r) => {
    const c = resolveRuleCategory(r);
    return c === "openai_image" || c === "gemini_dual";
  }).length
);
const videoRulesCount = computed(() =>
  availableRulesList.value.filter((r) => resolveRuleCategory(r) === "openai_video").length
);
const standardRulesCount = computed(() =>
  availableRulesList.value.filter((r) => {
    const c = resolveRuleCategory(r);
    return c === "openai_standard" || c === "gemini_standard";
  }).length
);
const customRulesCount = computed(() => availableRulesList.value.filter((r) => !r.builtin).length);

const ruleFilterOptions = computed(() => [
  { value: "all", label: t("routes.filterAllRules"), badges: availableRulesList.value.length ? [{ text: String(availableRulesList.value.length), tone: "muted" }] : [] },
  { value: "image", label: t("routes.filterImageRules"), badges: [{ text: String(imageRulesCount.value), tone: "info" }] },
  { value: "video", label: t("routes.filterVideoRules"), badges: [{ text: String(videoRulesCount.value), tone: "purple" }] },
  { value: "standard", label: t("routes.filterStdRules"), badges: [{ text: String(standardRulesCount.value), tone: "muted" }] },
  { value: "custom", label: t("settings.customBadge"), badges: [{ text: String(customRulesCount.value), tone: customRulesCount.value > 0 ? "ok" : "muted" }] },
]);

const filteredRules = computed(() => {
  if (ruleFilter.value === "image") {
    return availableRulesList.value.filter((r) => {
      const c = resolveRuleCategory(r);
      return c === "openai_image" || c === "gemini_dual";
    });
  }
  if (ruleFilter.value === "video") return availableRulesList.value.filter((r) => resolveRuleCategory(r) === "openai_video");
  if (ruleFilter.value === "standard") {
    return availableRulesList.value.filter((r) => {
      const c = resolveRuleCategory(r);
      return c === "openai_standard" || c === "gemini_standard";
    });
  }
  if (ruleFilter.value === "custom") return availableRulesList.value.filter((r) => !r.builtin);
  return availableRulesList.value;
});

function clickDeleteCustomRule(rid) {
  if (store.settings.pendingDeleteRuleId !== rid) {
    store.settings.pendingDeleteRuleId = rid;
    setTimeout(() => {
      if (store.settings.pendingDeleteRuleId === rid) store.settings.pendingDeleteRuleId = "";
    }, 3200);
    return;
  }
  store.settings.pendingDeleteRuleId = "";
  postRuleAction({ action: "delete", id: rid }, t("routes.ruleDeletedToast"));
}

function jumpToRuleInWorkspace(ruleId) {
  if (!ruleId) return;
  const found = availableRulesList.value.find((r) => r.id === ruleId);
  if (found) {
    openRuleEditorModal(found, Boolean(found.builtin));
  } else {
    subTab.value = "rules";
  }
}

function rateColor(pct, validTotal) {
  if (!validTotal) return "var(--st-text-3)";
  const v = safePct(pct, 100);
  if (v >= 98) return "var(--st-ok)";
  if (v >= 90) return "var(--st-warn)";
  return "var(--st-danger)";
}

function rateFillCls(pct) {
  const v = safePct(pct, 100);
  if (v >= 98) return "";
  if (v >= 90) return "warn";
  return "danger";
}

function fmtCbRemaining(sec) {
  const s = Math.max(0, Math.floor(Number(sec) || 0));
  if (s >= 3600) {
    const totalMin = Math.ceil(s / 60);
    const h = Math.floor(totalMin / 60);
    const m = totalMin % 60;
    return m > 0 ? `${h}h ${m}m` : `${h}h`;
  }
  if (s >= 60) return `${Math.ceil(s / 60)}m`;
  return `${s}s`;
}

function hasAnyErr(row) {
  return ((row?.s429 || 0) + (row?.s5xx || 0)) > 0;
}

/* ============================================================================
 * Tab 3: Virtual Gateway Keys (sk-aigate-...)
 * ========================================================================== */
const enabledKeysCount = computed(() => gatewayKeysList.value.filter((k) => k.enabled !== false).length);
const disabledKeysCount = computed(() => gatewayKeysList.value.length - enabledKeysCount.value);

const keyFilterOptions = computed(() => [
  { value: "all", label: t("gwKeys.filterAll"), badges: gatewayKeysList.value.length ? [{ text: String(gatewayKeysList.value.length), tone: "muted" }] : [] },
  { value: "enabled", label: t("gwKeys.filterEnabled"), badges: [{ text: String(enabledKeysCount.value), tone: enabledKeysCount.value > 0 ? "ok" : "muted" }] },
  { value: "disabled", label: t("gwKeys.filterDisabled"), badges: [{ text: String(disabledKeysCount.value), tone: "muted" }] },
]);

const filteredGatewayKeys = computed(() => {
  if (keyFilter.value === "enabled") return gatewayKeysList.value.filter((k) => k.enabled !== false);
  if (keyFilter.value === "disabled") return gatewayKeysList.value.filter((k) => k.enabled === false);
  return gatewayKeysList.value;
});

const gatewayBaseOrigin = computed(() => window.location.origin);

function copyPlainText(val) {
  if (!val) return;
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(val).then(() => toast(`${t("updater.copied")}: ${val}`));
  } else {
    toast(val);
  }
}

function copyIssuedSecret(val) {
  if (!val) return;
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(val).then(() => toast(t("gwKeys.copiedFullKeyToast")));
  } else {
    toast(val);
  }
}

function dismissIssuedKeyModal() {
  store.settings.lastIssuedKey = null;
}

function isKeyRevealed(id) {
  return Boolean(id && store.settings.visibleKeyIds?.[id] && store.settings.revealedKeys?.[id]);
}

function displayedGatewayKey(gk) {
  if (!gk) return "";
  if (isKeyRevealed(gk.id)) return store.settings.revealedKeys[gk.id];
  return gk.maskedKey || gk.id || "";
}

async function copyGatewayKeySecret(gk) {
  if (!gk || !gk.id) return;
  const secret = await revealGatewayKeySecret(gk.id);
  if (secret) copyIssuedSecret(secret);
}

async function toggleRevealGatewayKey(gk) {
  if (!gk || !gk.id) return;
  if (store.settings.visibleKeyIds[gk.id]) {
    delete store.settings.visibleKeyIds[gk.id];
    return;
  }
  const secret = await revealGatewayKeySecret(gk.id);
  if (secret) {
    store.settings.visibleKeyIds[gk.id] = true;
  }
}

function toggleRequireGatewayKey() {
  const next = !gatewayAuthCfg.value.requireGatewayKey;
  postGatewayKeyAction(
    { action: "policy", requireGatewayKey: next },
    next ? t("gwKeys.toastAuthEnforced") : t("gwKeys.toastAuthDisabled")
  );
}

function toggleTrustedPeersCompat() {
  const next = !gatewayAuthCfg.value.allowTrustedPeersCompat;
  postGatewayKeyAction(
    { action: "policy", allowTrustedPeersCompat: next },
    next ? t("gwKeys.toastCompatOn") : t("gwKeys.toastCompatOff")
  );
}

function toggleSingleGatewayKey(gk) {
  if (!gk || !gk.id) return;
  const next = gk.enabled === false;
  postGatewayKeyAction(
    { action: "toggle", id: gk.id, enabled: next },
    next ? t("gwKeys.toastKeyEnabled", { name: gk.name }) : t("gwKeys.toastKeyDisabled", { name: gk.name })
  );
}

function clickRotateGatewayKey(gk) {
  if (!gk || !gk.id) return;
  if (store.settings.pendingRotateKeyId !== gk.id) {
    store.settings.pendingRotateKeyId = gk.id;
    setTimeout(() => {
      if (store.settings.pendingRotateKeyId === gk.id) store.settings.pendingRotateKeyId = "";
    }, 3200);
    return;
  }
  store.settings.pendingRotateKeyId = "";
  postGatewayKeyAction({ action: "rotate", id: gk.id }, t("gwKeys.rotatedToast", { name: gk.name }));
}

function clickDeleteGatewayKey(gk) {
  if (!gk || !gk.id) return;
  if (store.settings.pendingDeleteKeyId !== gk.id) {
    store.settings.pendingDeleteKeyId = gk.id;
    setTimeout(() => {
      if (store.settings.pendingDeleteKeyId === gk.id) store.settings.pendingDeleteKeyId = "";
    }, 3200);
    return;
  }
  store.settings.pendingDeleteKeyId = "";
  postGatewayKeyAction({ action: "delete", id: gk.id }, t("gwKeys.deletedToast", { name: gk.name }));
}

function formatKeyRoutesSummary(gk) {
  const ar = Array.isArray(gk?.allowedRoutes) ? gk.allowedRoutes : ["*"];
  if (!ar.length || ar.includes("*")) return t("gwKeys.allRoutesShort");
  return ar.join(", ");
}

function formatKeyModelsSummary(gk) {
  const am = Array.isArray(gk?.allowedModels) ? gk.allowedModels : [];
  if (!am.length) return t("gwKeys.allModelsShort");
  return am.length > 2 ? `${am.slice(0, 2).join(", ")} +${am.length - 2}` : am.join(", ");
}

function formatKeyLastUsed(ms) {
  const n = Number(ms || 0);
  if (!n) return "—";
  const d = new Date(n + 8 * 3600000);
  const iso = d.toISOString();
  return `${iso.slice(5, 10)} ${iso.slice(11, 19)}`;
}
</script>

<template>
  <section class="section-page">
    <!-- Unified Rock-Steady Top Toolbar (Zero Vertical Jump Across All 3 Sub-Tabs) -->
    <div class="dt-toolbar gw-toolbar" :class="{ 'is-rules-tab': subTab === 'rules' || subTab === 'keys' }">
      <div class="up-toolbar-left">
        <SegmentedTabs v-model="subTab" class="gw-subtabs" :options="subTabOptions" size="sm" />
        <div v-if="subTab === 'channels' && mergedRoutes.length" class="up-filter-select">
          <CustomSelect v-model="routeFilter" :options="routeFilterOptions" :minWidth="164" />
        </div>
        <div v-else-if="subTab === 'nodes' && upNodes.length" class="up-filter-select">
          <CustomSelect v-model="nodeFilter" :options="nodeFilterOptions" :minWidth="168" />
        </div>
        <div v-else-if="subTab === 'keys' && gatewayKeysList.length" class="up-filter-select">
          <CustomSelect v-model="keyFilter" :options="keyFilterOptions" :minWidth="156" />
        </div>
        <div v-else-if="subTab === 'rules' && availableRulesList.length" class="up-filter-select">
          <CustomSelect v-model="ruleFilter" :options="ruleFilterOptions" :minWidth="160" />
        </div>
      </div>

      <div class="dt-toolbar-right">
        <div class="up-view-switch" role="group">
          <span class="up-view-glider" :class="{ 'is-table': viewMode === 'table' }" aria-hidden="true"></span>
          <button
            type="button"
            class="up-view-btn"
            :class="{ active: viewMode === 'cards' }"
            :title="t('pools.viewCards')"
            :aria-label="t('pools.viewCards')"
            @click="setViewMode('cards')"
          >
            <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="3" width="7" height="7" rx="1.5"/><rect x="3" y="14" width="7" height="7" rx="1.5"/><rect x="14" y="14" width="7" height="7" rx="1.5"/></svg>
          </button>
          <button
            type="button"
            class="up-view-btn"
            :class="{ active: viewMode === 'table' }"
            :title="t('pools.viewTable')"
            :aria-label="t('pools.viewTable')"
            @click="setViewMode('table')"
          >
            <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M8 6h13"/><path d="M8 12h13"/><path d="M8 18h13"/><path d="M3 6h.01"/><path d="M3 12h.01"/><path d="M3 18h.01"/></svg>
          </button>
        </div>

        <SegmentedTabs v-if="subTab !== 'rules' && subTab !== 'keys'" v-model="winKey" class="gw-win-tabs" :options="winOptions" size="xs" />

        <button
          v-if="subTab === 'channels'"
          type="button"
          class="ka-btn sm primary gw-add-btn"
          :title="t('settings.addChannel')"
          :aria-label="t('settings.addChannel')"
          @click="openAddChannelDirect"
        >
          <svg class="gw-add-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.35" stroke-linecap="round"><path d="M12 5v14"/><path d="M5 12h14"/></svg>
          <span class="gw-add-label">{{ t("settings.addChannel") }}</span>
        </button>
        <button
          v-else-if="subTab === 'nodes'"
          type="button"
          class="ka-btn sm primary gw-add-btn"
          :title="t('settings.addUpstreamBtn')"
          :aria-label="t('settings.addUpstreamBtn')"
          @click="openDirectAddPool"
        >
          <svg class="gw-add-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.35" stroke-linecap="round"><path d="M12 5v14"/><path d="M5 12h14"/></svg>
          <span class="gw-add-label">{{ t("settings.addUpstreamBtn") }}</span>
        </button>
        <button
          v-else-if="subTab === 'keys'"
          type="button"
          class="ka-btn sm primary gw-add-btn"
          :title="t('gwKeys.newKeyBtn')"
          :aria-label="t('gwKeys.newKeyBtn')"
          @click="openKeyEditorModal(null)"
        >
          <svg class="gw-add-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.35" stroke-linecap="round"><path d="M12 5v14"/><path d="M5 12h14"/></svg>
          <span class="gw-add-label">{{ t("gwKeys.newKeyBtn") }}</span>
        </button>
        <button
          v-else
          type="button"
          class="ka-btn sm primary gw-add-btn"
          :title="t('settings.newRuleBtn')"
          :aria-label="t('settings.newRuleBtn')"
          @click="openRuleEditorModal(null, false)"
        >
          <svg class="gw-add-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.35" stroke-linecap="round"><path d="M12 5v14"/><path d="M5 12h14"/></svg>
          <span class="gw-add-label">{{ t("settings.newRuleBtn") }}</span>
        </button>
      </div>
    </div>

    <!-- =====================================================================
         SUB-TAB 1: FORWARDING ROUTES (Pure Route-Level Failover + Shrink Redraw)
         ===================================================================== -->
    <template v-if="subTab === 'channels'">
      <!-- 1A: Unified 3-Column Route Cards -->
      <template v-if="viewMode === 'cards'">
        <div v-if="!mergedRoutes.length" class="st-panel up-empty-state">
          <span>{{ t("settings.routesEmpty") }}</span>
        </div>
        <div v-else-if="!filteredRoutes.length" class="st-panel up-empty-state">
          <span>{{ t("pools.filterEmptyHint") }}</span>
          <button type="button" class="ka-btn xs" @click="routeFilter = 'all'">{{ t("pools.showAllBtn") }}</button>
        </div>
        <div v-else class="up-cards-grid is-uniform">
          <article
            v-for="item in filteredRoutes"
            :key="item.rc.id || item.rc.prefix || item.idx"
            class="up-card gw-card"
            :class="{ 'is-alert': routeIsAlert(item) }"
          >
            <!-- Zone 1: Header -->
            <div class="up-card-head">
              <div class="up-card-title-col">
                <div class="up-name-row">
                  <span
                    class="ka-status-dot"
                    :class="routeIsAlert(item) ? 'danger' : ((item.ch?.total || 0) > 0 || (routeHasConfiguredChain(item) && routeEnableFallback(item)) ? '' : 'muted')"
                  ></span>
                  <strong class="up-card-name" :title="item.rc.label || item.rc.prefix">{{ item.rc.label || `#${item.idx + 1}` }}</strong>
                </div>
                <div class="up-route-sub-line mono">
                  <button
                    type="button"
                    class="ch-copy-pill mono"
                    :title="`${t('settings.copyLink')}: ${item.rc.prefix || '/openai'}`"
                    @click="copyPrefixUrl(item.rc.prefix)"
                  >
                    <span>{{ item.rc.prefix || "/openai" }}</span>
                    <svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>
                  </button>
                  <button
                    v-if="item.rc.rule"
                    type="button"
                    class="up-rule-link mono"
                    :title="t('routes.openRuleTip')"
                    @click="jumpToRuleInWorkspace(item.rc.rule)"
                  >{{ item.rc.rule }}</button>
                  <span v-if="routeCustomTimeoutSec(item) > 0" class="ka-badge mono" style="height:18px;padding:0 6px;font-size:10px">{{ routeCustomTimeoutSec(item) }}s</span>
                  <span
                    v-if="item.ch?.circuitBreakerEnabled || item.rc?.circuit_breaker_enabled"
                    class="ka-badge up-tag"
                    :class="(item.ch?.openBreakers?.length || 0) > 0 ? 'warn' : 'info'"
                    :title="t('routes.cbArmedTip')"
                  >
                    {{ t("routes.cbShortTag") }}
                  </span>
                  <span
                    v-if="(item.ch?.primaryMaxInflight || 0) > 0"
                    class="ka-badge up-tag mono"
                    :title="t('routes.primaryOverflowTip', { cur: item.ch.primaryInflight || 0, max: item.ch.primaryMaxInflight, ov: fmtNum(item.ch.primaryOverflowCount || 0) })"
                  >
                    {{ t("routes.primaryInflightBadge", { cur: item.ch.primaryInflight || 0, max: item.ch.primaryMaxInflight }) }}
                  </span>
                </div>
              </div>
              <span class="ka-badge up-tag" :class="routeStatusBadge(item).cls">
                <span v-if="routeStatusBadge(item).dot" class="tag-dot"></span>
                {{ routeStatusBadge(item).text }}
              </span>
            </div>

            <!-- Zone 2: Core Topology Body (Vertical Hop Pipeline) -->
            <div class="gw-card-body">
              <div
                class="up-route-topo mono"
                :class="{ 'has-hops': Boolean((item.ch && Array.isArray(item.ch.chainHealth) && item.ch.chainHealth.length) || channelChainSummary(item.rc)) }"
                :title="channelChainSummary(item.rc) || routePrimaryDisplay(item)"
              >
                <span class="up-hop-item is-primary">
                  <span class="up-hop-rail" aria-hidden="true"><span class="up-hop-dot"></span></span>
                  <span class="up-hop-tier" aria-hidden="true">{{ t("pools.modeShortPrimary") }}</span>
                  <span class="up-hop-label">{{ routePrimaryDisplay(item) || t("common.unconfigured") }}</span>
                </span>
                <template v-if="item.ch && Array.isArray(item.ch.chainHealth) && item.ch.chainHealth.length">
                  <span
                    v-for="st in item.ch.chainHealth"
                    :key="st.tier"
                    class="up-hop-item is-backup"
                    :class="!routeEnableFallback(item) ? 'is-paused' : (!st.connected ? 'is-danger' : (st.lowAlert ? 'is-warn' : 'is-ok'))"
                  >
                    <span class="up-hop-rail" aria-hidden="true"><span class="up-hop-dot"></span></span>
                    <span class="up-hop-tier" aria-hidden="true">#{{ st.tier }}</span>
                    <span class="up-hop-label">{{ st.label }}</span>
                  </span>
                </template>
                <template v-else-if="channelChainSummary(item.rc)">
                  <span class="up-hop-item is-backup is-ok">
                    <span class="up-hop-rail" aria-hidden="true"><span class="up-hop-dot"></span></span>
                    <span class="up-hop-tier" aria-hidden="true">#1</span>
                    <span class="up-hop-label">{{ channelChainSummary(item.rc) }}</span>
                  </span>
                </template>
              </div>
            </div>

            <!-- Zone 3: Unified Single-Line Metrics Bar (Desktop) / Symmetrical iOS KPI Grid (Mobile) -->
            <div class="rt-metrics-bar mono" :class="{ 'has-kpi-grid': Boolean(item.ch && (item.ch.total || 0) > 0) }">
              <template v-if="item.ch && (item.ch.total || 0) > 0">
                <span class="rt-metric-item">
                  <strong class="rt-metric-val" :style="{ color: rateColor(routeEffectivePct(item.ch), (item.ch.deliveredValidTotal || 0) || (item.ch.primaryValidTotal || 0)) }">
                    {{ routeHasValidSamples(item.ch) ? `${routeEffectivePct(item.ch).toFixed(1)}%` : "—" }}
                  </strong>
                  <span class="up-muted rt-metric-lbl">{{ t("pools.deliveredShortLbl") }}</span>
                </span>
                <span class="rt-metric-sep">/</span>
                <span class="rt-metric-item">
                  <strong class="rt-metric-val">{{ fmtNum(item.ch.total) }}</strong>
                  <span class="up-muted rt-metric-lbl">{{ t("pools.callsShortLbl") }}</span>
                </span>
                <template v-if="(item.ch.fbTriggered || 0) > 0 || (item.ch.fbRescued || 0) > 0">
                  <span class="rt-metric-sep">/</span>
                  <span class="rt-metric-item">
                    <span class="rt-metric-val">
                      <strong style="color:var(--st-ok)">{{ fmtNum(item.ch.fbRescued || 0) }}</strong><span class="up-muted">/{{ fmtNum(item.ch.fbTriggered || 0) }}</span>
                    </span>
                    <span class="up-muted rt-metric-lbl">{{ t("pools.failoverShortLbl") }}</span>
                  </span>
                </template>
                <template v-else-if="hasAnyErr(item.ch)">
                  <span class="rt-metric-sep">/</span>
                  <span class="rt-metric-item is-err-col">
                    <span class="up-err-bits">
                      <span v-if="(item.ch.s429 || 0) > 0" class="up-err-chip is-warn"><em>429</em><b>{{ fmtNum(item.ch.s429) }}</b></span>
                      <span v-if="(item.ch.s5xx || 0) > 0" class="up-err-chip is-danger"><em>5xx</em><b>{{ fmtNum(item.ch.s5xx) }}</b></span>
                    </span>
                  </span>
                </template>
                <template v-if="(item.ch.avgSec || 0) > 0">
                  <span class="rt-metric-sep">/</span>
                  <span class="rt-metric-item">
                    <strong class="rt-metric-val rt-lat-val">{{ item.ch.avgSec }}s</strong>
                    <span class="up-muted rt-metric-lbl rt-mobile-only-lbl">{{ t("pools.avgLatShortLbl") }}</span>
                  </span>
                </template>
              </template>
              <template v-else>
                <span class="up-muted">
                  {{ categoryBadgeInfo(resolveRouteCategory(item.rc)).short }} |
                  {{ routeHasConfiguredChain(item) ? (routeEnableFallback(item) ? t("settings.fbEnabledBadge") : t("routes.failoverPausedBadge")) : t("settings.primaryOnlyBadge") }}
                </span>
              </template>
            </div>

            <!-- Active Circuit Breaker Strip (Hidden when zero open breakers) -->
            <div v-if="item.ch?.openBreakers?.length" class="cb-live-strip mono">
              <div v-for="ob in item.ch.openBreakers" :key="(ob.entryId || '') + ':' + ob.model" class="cb-live-row">
                <span class="cb-live-text" :title="ob.lastReason || ''">
                  <span class="ka-status-dot warn" style="width:6px;height:6px;flex-shrink:0"></span>
                  {{ ob.mode === "half_open"
                    ? t("routes.cbHalfOpenBadge", { model: ob.entryLabel ? `${ob.model} (${ob.entryLabel})` : ob.model })
                    : t("routes.cbOpenBadge", { model: ob.entryLabel ? `${ob.model} (${ob.entryLabel})` : ob.model, rem: fmtCbRemaining(ob.remainingSec) }) }}
                </span>
                <button type="button" class="cb-reset-btn" @click="resetCircuitBreaker(item.rc.prefix, ob.model)">
                  {{ t("routes.cbResetBtn") }}
                </button>
              </div>
            </div>

            <!-- Zone 4: Unified Pinned Footer -->
            <div class="up-card-foot">
              <div class="up-card-foot-left">
                <template v-if="routeHasConfiguredChain(item)">
                  <button
                    type="button"
                    class="choice-chip is-compact"
                    :class="{ 'is-on': routeEnableFallback(item) }"
                    :title="t('settings.modePrimaryDesc')"
                    @click="onToggleRouteFallback(item)"
                  >
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ t("settings.modePrimary") }}</span>
                  </button>
                  <button
                    v-if="routeCanShrinkRedraw(item)"
                    type="button"
                    class="choice-chip is-compact"
                    :class="{ 'is-on': routeShrinkEnabled(item) }"
                    :title="t('settings.shrinkRedraw')"
                    @click="onToggleRouteShrink(item)"
                  >
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ t("settings.shrinkRedraw") }}</span>
                  </button>
                </template>
                <template v-else>
                  <span class="ka-badge up-tag" :class="categoryBadgeInfo(resolveRouteCategory(item.rc)).cls">
                    {{ categoryBadgeInfo(resolveRouteCategory(item.rc)).short }}
                  </span>
                  <span class="up-foot-meta">{{ t("settings.primaryOnlyBadge") }}</span>
                </template>
              </div>
              <div class="up-card-foot-right">
                <button type="button" class="ka-btn xs" @click="openEditChannelDirect(item.rc, item.idx)">
                  {{ t("common.edit") }}
                </button>
              </div>
            </div>
          </article>
        </div>
      </template>

      <!-- 1B: Full-Parity Compact Table View for Routes -->
      <div v-else class="dt-container">
        <div class="dt-scroll">
          <div v-if="!mergedRoutes.length" class="up-empty-state">
            <span>{{ t("settings.routesEmpty") }}</span>
          </div>
          <div v-else-if="!filteredRoutes.length" class="up-empty-state">
            <span>{{ t("pools.filterEmptyHint") }}</span>
            <button type="button" class="ka-btn xs" @click="routeFilter = 'all'">{{ t("pools.showAllBtn") }}</button>
          </div>
          <table v-else class="dt-table up-table up-channels-table">
            <colgroup>
              <col style="width:20%" />
              <col style="width:21%" />
              <col style="width:15%" />
              <col style="width:17%" />
              <col style="width:10%" />
              <col style="width:17%" />
            </colgroup>
            <thead>
              <tr>
                <th>{{ t("pools.colChannel") }}</th>
                <th>{{ t("pools.colTopology") }}</th>
                <th>{{ t("pools.colCallsConc") }}</th>
                <th>{{ t("pools.colDeliveredRate") }}</th>
                <th>{{ t("pools.colRescueBlock") }}</th>
                <th style="text-align:right">{{ t("routes.colPolicyAct") }}</th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="item in filteredRoutes"
                :key="item.rc.prefix || item.idx"
                class="up-row"
                :class="{ 'is-idle': !(item.ch?.total || 0) && !(item.ch?.inflight || 0) }"
              >
                <td>
                  <div class="up-cell-stack">
                    <div class="up-name-row">
                      <span
                        class="ka-status-dot"
                        :class="routeIsAlert(item) ? 'danger' : ((item.ch?.total || 0) > 0 || (routeHasConfiguredChain(item) && routeEnableFallback(item)) ? '' : 'muted')"
                      ></span>
                      <strong class="up-node-name" :title="item.rc.label || item.rc.prefix">{{ item.rc.label || item.rc.prefix }}</strong>
                    </div>
                    <div class="up-route-sub-line mono">
                      <button type="button" class="ch-copy-pill mono" @click="copyPrefixUrl(item.rc.prefix)">
                        <span>{{ item.rc.prefix }}</span>
                      </button>
                      <button v-if="item.rc.rule" type="button" class="up-rule-link mono" @click="jumpToRuleInWorkspace(item.rc.rule)">{{ item.rc.rule }}</button>
                      <span v-else class="up-cell-sub up-cell-clip">{{ categoryBadgeInfo(resolveRouteCategory(item.rc)).short }}</span>
                      <span
                        v-if="item.ch?.circuitBreakerEnabled || item.rc?.circuit_breaker_enabled"
                        class="ka-badge up-tag"
                        :class="(item.ch?.openBreakers?.length || 0) > 0 ? 'warn' : 'info'"
                        :title="t('routes.cbArmedTip')"
                      >
                        {{ t("routes.cbShortTag") }}
                      </span>
                    </div>
                  </div>
                </td>
                <td class="up-wrap-cell">
                  <div class="up-chain-chips mono">
                    <span class="ka-badge up-tag">{{ routePrimaryDisplay(item) || "—" }}</span>
                    <template v-for="st in (item.ch?.chainHealth || [])" :key="st.tier">
                      <span class="up-muted" style="font-size:10.5px">-></span>
                      <span
                        class="ka-badge up-tag"
                        :class="!routeEnableFallback(item) ? '' : (!st.connected ? 'danger' : (st.lowAlert ? 'warn' : 'ok'))"
                        :style="!routeEnableFallback(item) ? { borderStyle: 'dashed', opacity: 0.65 } : null"
                      >
                        <span v-if="routeEnableFallback(item)" class="tag-dot"></span>#{{ st.tier }} {{ st.label }}
                      </span>
                    </template>
                  </div>
                  <div v-if="item.ch?.openBreakers?.length" class="cb-live-strip is-inline mono">
                    <div v-for="ob in item.ch.openBreakers" :key="ob.model" class="cb-live-row">
                      <span class="cb-live-text" :title="ob.lastReason || ''">
                        {{ ob.mode === "half_open"
                          ? t("routes.cbHalfOpenBadge", { model: ob.model })
                          : t("routes.cbOpenBadge", { model: ob.model, rem: fmtCbRemaining(ob.remainingSec) }) }}
                      </span>
                      <button type="button" class="cb-reset-btn" @click="resetCircuitBreaker(item.rc.prefix, ob.model)">
                        {{ t("routes.cbResetBtn") }}
                      </button>
                    </div>
                  </div>
                </td>
                <td class="mono">
                  <div class="up-cell-stack">
                    <div class="up-calls-row">
                      <strong :class="{ 'up-muted': !(item.ch?.total || 0) }">{{ fmtNum(item.ch?.total || 0) }}</strong>
                      <span v-if="(item.ch?.inflight || 0) > 0" class="ka-badge ok up-tag">
                        <span class="tag-dot"></span>{{ t("pools.inflightTag", { n: fmtNum(item.ch.inflight) }) }}
                      </span>
                    </div>
                    <div v-if="(item.ch?.avgSec || 0) > 0 || (item.ch?.primaryMaxInflight || 0) > 0" class="up-calls-row">
                      <span v-if="(item.ch?.avgSec || 0) > 0" class="up-cell-sub">{{ item.ch.avgSec }}s</span>
                      <span
                        v-if="(item.ch?.primaryMaxInflight || 0) > 0"
                        class="ka-badge up-tag"
                        :title="t('routes.primaryOverflowTip', { cur: item.ch.primaryInflight || 0, max: item.ch.primaryMaxInflight, ov: fmtNum(item.ch.primaryOverflowCount || 0) })"
                      >
                        {{ t("routes.primaryInflightBadge", { cur: item.ch.primaryInflight || 0, max: item.ch.primaryMaxInflight }) }}
                      </span>
                    </div>
                  </div>
                </td>
                <td class="mono">
                  <div v-if="routeHasValidSamples(item.ch)" class="up-meter">
                    <div class="up-meter-top">
                      <span class="up-rate-nums">
                        <template v-if="(item.ch?.fbTriggered || 0) > 0 && (item.ch?.primaryValidTotal || 0) > 0">
                          <span :style="{ color: rateColor(item.ch.primaryValidPct, item.ch.primaryValidTotal) }">
                            {{ safePct(item.ch.primaryValidPct, 100).toFixed(1) }}%
                          </span>
                          <span class="up-muted">-></span>
                        </template>
                        <strong :style="{ color: rateColor(routeEffectivePct(item.ch), (item.ch.deliveredValidTotal || 0) || (item.ch.primaryValidTotal || 0)) }">
                          {{ routeEffectivePct(item.ch).toFixed(1) }}%
                        </strong>
                      </span>
                      <span v-if="!hasAnyErr(item.ch)" class="up-err-clean">{{ t("pools.zeroErrors") }}</span>
                    </div>
                    <div class="mini-meter-track">
                      <div
                        class="mini-meter-fill"
                        :class="rateFillCls(routeEffectivePct(item.ch))"
                        :style="{ width: Math.max(4, routeEffectivePct(item.ch)) + '%' }"
                      ></div>
                    </div>
                    <div v-if="hasAnyErr(item.ch)" class="up-meter-errs">
                      <span v-if="(item.ch.s429 || 0) > 0" class="up-err-chip is-warn"><em>429</em><b>{{ fmtNum(item.ch.s429) }}</b></span>
                      <span v-if="(item.ch.s5xx || 0) > 0" class="up-err-chip is-danger"><em>5xx</em><b>{{ fmtNum(item.ch.s5xx) }}</b></span>
                    </div>
                  </div>
                  <div v-else class="up-cell-stack">
                    <span class="up-muted">—</span>
                    <span class="up-cell-sub">{{ t("pools.idleState") }}</span>
                  </div>
                </td>
                <td class="mono">
                  <div class="up-cell-stack">
                    <span v-if="(item.ch?.fbTriggered || 0) > 0 || (item.ch?.fbRescued || 0) > 0">
                      <strong style="color:var(--st-ok)">{{ fmtNum(item.ch.fbRescued || 0) }}</strong>
                      <span class="up-muted"> / {{ fmtNum(item.ch.fbTriggered || 0) }}</span>
                    </span>
                    <span v-else class="up-muted">—</span>
                    <span v-if="(item.ch?.s451 || 0) > 0" class="up-cell-sub" style="color:var(--st-warn)">
                      451 {{ fmtNum(item.ch.s451) }}
                    </span>
                    <span v-else-if="(item.ch?.total || 0) > 0" class="up-cell-sub">{{ t("pools.zeroErrors") }}</span>
                  </div>
                </td>
                <td style="text-align:right">
                  <div class="up-act-cell">
                    <template v-if="routeHasConfiguredChain(item)">
                      <button
                        type="button"
                        class="choice-chip is-compact"
                        :class="{ 'is-on': routeEnableFallback(item) }"
                        :title="t('settings.modePrimaryDesc')"
                        @click="onToggleRouteFallback(item)"
                      >
                        <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                        <span>{{ t("pools.modeShortFailover") }}</span>
                      </button>
                      <button
                        v-if="routeCanShrinkRedraw(item)"
                        type="button"
                        class="choice-chip is-compact"
                        :class="{ 'is-on': routeShrinkEnabled(item) }"
                        :title="t('settings.shrinkRedraw')"
                        @click="onToggleRouteShrink(item)"
                      >
                        <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                        <span>{{ t("pools.shrinkShortLbl") }}</span>
                      </button>
                    </template>
                    <button type="button" class="ka-btn xs" @click="openEditChannelDirect(item.rc, item.idx)">
                      {{ t("common.edit") }}
                    </button>
                  </div>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>
    </template>

    <!-- =====================================================================
         SUB-TAB 2: UPSTREAM NODES & ACCOUNT POOLS (Compact Status Strip + Unified Cards/Table)
         ===================================================================== -->
    <template v-else-if="subTab === 'nodes'">
      <!-- Sleek 1-Line Compact Status Summary Strip (Replaces Giant 4-Card KPI Wall) -->
      <div class="gw-status-strip mono">
        <div class="gw-stat-item">
          <span class="ka-status-dot" :class="(upSum.alertNodes || 0) > 0 ? 'danger' : ''"></span>
          <span class="gw-stat-lbl">{{ t("pools.kpiOnlineNodes") }}</span>
          <strong class="gw-stat-val">{{ fmtNum(upSum.onlineNodes || 0) }}/{{ fmtNum(upSum.totalNodes || 0) }}</strong>
          <span v-if="(upSum.alertNodes || 0) > 0" class="ka-badge danger up-tag">{{ t("pools.kpiAlertCount", { n: upSum.alertNodes }) }}</span>
        </div>

        <span class="gw-stat-div" aria-hidden="true"></span>

        <div class="gw-stat-item">
          <span class="gw-stat-lbl">{{ t("pools.kpiDirectRate") }}</span>
          <strong
            class="gw-stat-val"
            :style="{ color: (upSum.validTotal || 0) > 0 ? rateColor(upSum.directValidPct, upSum.validTotal) : 'var(--st-text-3)' }"
          >
            {{ (upSum.validTotal || 0) > 0 ? `${safePct(upSum.directValidPct, 100).toFixed(2)}%` : "—" }}
          </strong>
          <span v-if="(upSum.totalCalls || 0) > 0" class="gw-stat-sub">
            {{ fmtNum(upSum.totalCalls) }} {{ t("pools.callsShortLbl") }}
            <template v-if="(upSum.s429 || 0) > 0"> | <span style="color:var(--st-warn)">429 {{ fmtNum(upSum.s429) }}</span></template>
            <template v-if="(upSum.s5xx || 0) > 0"> | <span style="color:var(--st-danger)">5xx {{ fmtNum(upSum.s5xx) }}</span></template>
          </span>
        </div>

        <template v-if="accountMonitoredPools.length">
          <span class="gw-stat-div" aria-hidden="true"></span>
          <div class="gw-stat-item">
            <span class="gw-stat-lbl">{{ t("pools.activeAccounts") }}</span>
            <strong class="gw-stat-val">{{ fmtNum(poolSummary.activeAccounts) }}</strong>
            <span class="gw-stat-sub">
              / {{ fmtNum(poolSummary.totalAccounts) }}
              <template v-if="poolSummary.slotLimit > 0">
                | {{ t("pools.inflightShortSub", { inflight: fmtNum(poolSummary.inflight), limit: fmtNum(poolSummary.slotLimit), limited: fmtNum(poolSummary.limitedAccounts) }) }}
              </template>
              <template v-else>
                | {{ t("pools.freeSlotsBadge", { n: fmtNum(poolSummary.availableSlots) }) }}
              </template>
            </span>
          </div>
        </template>

        <template v-if="(upSum.balanceNodes || 0) > 0">
          <span class="gw-stat-div" aria-hidden="true"></span>
          <div class="gw-stat-item">
            <span class="gw-stat-lbl">{{ t("pools.kpiBalanceTitle") }}</span>
            <strong class="gw-stat-val" :style="{ color: (upSum.lowBalanceNodes || 0) > 0 ? 'var(--st-warn)' : 'var(--st-ok)' }">
              {{ fmtUsd(upSum.totalBalanceUsd || 0) }}
            </strong>
            <span v-if="totalTodayUsedUsd > 0" class="gw-stat-sub">{{ t("pools.todayUsedSummary", { today: fmtUsd(totalTodayUsedUsd) }) }}</span>
          </div>
        </template>
      </div>

      <!-- 2A: Unified 3-Column Node Cards (Exact Same 4-Zone Rhythm as Routes) -->
      <template v-if="viewMode === 'cards'">
        <div v-if="!upNodes.length" class="st-panel up-empty-state">
          <span>{{ t("pools.noNodesHint") }}</span>
        </div>
        <div v-else-if="!filteredUpNodes.length" class="st-panel up-empty-state">
          <span>{{ t("pools.filterEmptyHint") }}</span>
          <button type="button" class="ka-btn xs" @click="nodeFilter = 'all'">{{ t("pools.showAllBtn") }}</button>
        </div>
        <div v-else class="up-cards-grid is-uniform">
          <article
            v-for="n in filteredUpNodes"
            :key="n.key"
            class="up-card gw-card"
            :class="{
              'is-disabled': !n.enabled,
              'is-alert': nodeIsAlert(n),
            }"
          >
            <template v-for="ps in [poolSnapForNode(n)]" :key="n.key + '_ps'">
              <template v-for="pv in [ps ? poolView(ps) : null]" :key="n.key + '_pv'">
                <!-- Zone 1: Header -->
                <div class="up-card-head">
                  <div class="up-card-title-col">
                    <div class="up-name-row">
                      <span class="ka-status-dot" :class="!n.enabled ? 'muted' : (nodeIsAlert(n) ? 'danger' : '')"></span>
                      <strong class="up-card-name" :title="n.name">{{ n.name }}</strong>
                      <span v-if="nodeSingleTag(n)" class="ka-badge up-tag" :class="nodeSingleTag(n).cls">
                        {{ nodeSingleTag(n).text }}
                      </span>
                      <span
                        v-if="(n.maxInflight || 0) > 0"
                        class="ka-badge up-tag mono"
                        :class="(n.poolInflight || 0) >= n.maxInflight ? 'warn' : ''"
                      >
                        {{ t("routes.poolGlobalCapBadge", { cur: n.poolInflight || 0, max: n.maxInflight }) }}
                      </span>
                    </div>
                    <div class="up-cell-sub up-sub-clip mono" :title="nodeSubParts(n).title">
                      <span>{{ nodeSubParts(n).text }}</span>
                      <span v-if="!n.connected && n.lastError" style="color:var(--st-danger)"> | {{ n.lastError }}</span>
                    </div>
                  </div>
                  <span class="ka-badge up-tag" :class="cardStatusBadge(n, pv).cls">
                    <span v-if="cardStatusBadge(n, pv).dot" class="tag-dot"></span>
                    {{ cardStatusBadge(n, pv).text }}
                  </span>
                </div>

                <!-- Zone 2: Unified Core Body (100% Declarative Display / Balance / Direct) -->
                <div class="gw-card-body">
                  <!-- 2A: Declarative JSON Pool Widget (All Account Pools, standard-json & custom-json) -->
                  <template v-if="pv && pv.display">
                    <div class="up-hero-block">
                      <template v-if="pv.displayProgress">
                        <div class="up-hero-row mono">
                          <span class="up-hero-label">
                            {{ pv.displayProgress.label }}
                            <strong v-if="pv.displayProgress.total > 0" style="color:var(--st-text)">{{ fmtNum(pv.displayProgress.total) }}</strong>
                          </span>
                          <span class="up-hero-meta">{{ pv.displayProgress.summary }}</span>
                        </div>
                        <div class="up-stack-mini">
                          <div
                            v-for="(seg, si) in pv.displayProgress.segments"
                            :key="si"
                            class="up-stack-seg"
                            :style="{ width: seg.pct.toFixed(1) + '%', background: seg.color }"
                            :title="`${seg.label}: ${fmtNum(seg.value)}`"
                          ></div>
                        </div>
                      </template>
                      <template v-else-if="pv.display.metrics && pv.display.metrics.length">
                        <div class="up-hero-row mono">
                          <div class="up-hero-val gw-hero-compact" :style="{ color: toneColorVar(pv.display.metrics[0].tone) }">
                            {{ pv.display.metrics[0].value }}<small>{{ pv.display.metrics[0].label }}</small>
                          </div>
                          <span v-if="pv.display.metrics[0].sub" class="up-hero-meta">{{ pv.display.metrics[0].sub }}</span>
                        </div>
                      </template>
                      <div class="gw-hero-sub mono">
                        <template v-if="pv.display.rows && pv.display.rows.length">
                          <span>{{ pv.display.rows[0].title }}: </span>
                          <span :style="{ color: pv.display.rows[0].tone ? toneColorVar(pv.display.rows[0].tone) : 'var(--st-text-2)' }">{{ pv.display.rows[0].right }}</span>
                        </template>
                        <template v-else-if="pv.display.footerLeft">
                          <span>{{ pv.display.footerLeft }}</span>
                        </template>
                        <template v-else-if="pv.display.metrics && pv.display.metrics.length && pv.display.metrics[0].sub">
                          <span>{{ pv.display.metrics[0].sub }}</span>
                        </template>
                      </div>
                    </div>
                  </template>

                  <!-- 2B: Commercial API Upstream (Balance) -->
                  <template v-else-if="n.balance && n.balance.supported">
                    <div class="up-hero-block">
                      <div class="up-hero-row mono">
                        <div class="up-hero-val gw-hero-compact" :style="{ color: n.balance.lowAlert ? 'var(--st-danger)' : 'var(--st-ok)' }">
                          {{ n.balance.unlimited ? t("pools.unlimitedQuota") : fmtUsd(n.balance.remainingUsd) }}
                        </div>
                        <span v-if="!n.balance.unlimited && n.balance.totalUsd > 0" class="up-hero-meta">
                          {{ balancePct(n.balance) }}%
                        </span>
                        <span v-else-if="n.balance.tokenName" class="up-hero-meta">{{ n.balance.tokenName }}</span>
                      </div>
                      <div class="ov-bar-track">
                        <div
                          class="ov-bar-fill"
                          :class="n.balance.unlimited ? '' : balanceBarCls(n.balance)"
                          :style="{ width: (n.balance.unlimited || !(n.balance.totalUsd > 0) ? 100 : balancePct(n.balance)) + '%' }"
                        ></div>
                      </div>
                      <div class="gw-hero-sub mono">
                        <template v-if="(n.balance.todayUsedUsd || 0) > 0">
                          {{ t("pools.todayTotalSub", { today: fmtUsd(n.balance.todayUsedUsd), used: fmtUsd(n.balance.usedUsd) }) }}
                        </template>
                        <template v-else-if="!n.balance.unlimited">
                          {{ t("pools.usedTotalSub", { used: fmtUsd(n.balance.usedUsd), total: fmtUsd(n.balance.totalUsd) }) }}
                        </template>
                        <template v-else>{{ n.balance.tokenName || n.balance.source }}</template>
                      </div>
                    </div>
                  </template>

                  <!-- 2C: Passthrough / Route-Origin Node -->
                  <template v-else>
                    <div class="up-hero-block">
                      <div class="up-hero-row mono">
                        <template v-if="(n.validTotal || 0) > 0">
                          <div class="up-hero-val gw-hero-compact" :style="{ color: rateColor(n.validSuccessPct, n.validTotal) }">
                            {{ safePct(n.validSuccessPct, 100).toFixed(1) }}%<small>{{ t("pools.colDirectRate") }}</small>
                          </div>
                          <span v-if="!hasAnyErr(n)" class="up-err-clean">{{ t("pools.zeroErrors") }}</span>
                          <span v-else class="up-err-bits">
                            <span v-if="(n.s429 || 0) > 0" class="up-err-chip is-warn"><em>429</em><b>{{ fmtNum(n.s429) }}</b></span>
                            <span v-if="(n.s5xx || 0) > 0" class="up-err-chip is-danger"><em>5xx</em><b>{{ fmtNum(n.s5xx) }}</b></span>
                          </span>
                        </template>
                        <template v-else>
                          <div class="up-hero-val gw-hero-compact up-muted">
                            {{ t("pools.idleState") }}<small v-if="(n.probeMs || 0) > 0">{{ t("pools.probeMsTag", { ms: n.probeMs }) }}</small>
                          </div>
                        </template>
                      </div>
                      <div class="ov-bar-track">
                        <div
                          class="ov-bar-fill"
                          :class="(n.validTotal || 0) > 0 ? rateFillCls(n.validSuccessPct) : 'idle'"
                          :style="{ width: ((n.validTotal || 0) > 0 ? Math.max(4, safePct(n.validSuccessPct, 0)) : 100) + '%' }"
                        ></div>
                      </div>
                      <div class="gw-hero-sub mono">
                        <template v-if="n.balance && n.balance.error">{{ n.balance.error }}</template>
                        <template v-else-if="n.provider === 'route-origin'">{{ t("pools.passthroughAuth") }}</template>
                        <template v-else>{{ t("pools.probeOnlyHint") }}</template>
                      </div>
                    </div>
                  </template>
                </div>

                <!-- Zone 3: Unified Single-Line Metrics Bar (Pure Declarative Metrics for Pools) -->
                <div class="rt-metrics-bar mono">
                  <template v-if="pv && pv.display && Array.isArray(pv.display.metrics) && pv.display.metrics.length">
                    <template v-for="(m, mi) in pv.display.metrics.slice(0, 3)" :key="mi">
                      <span v-if="mi > 0" class="rt-metric-sep">/</span>
                      <span class="rt-metric-item" :title="m.sub ? `${m.label}: ${m.value} (${m.sub})` : `${m.label}: ${m.value}`">
                        <span class="up-muted">{{ m.label }}</span>
                        <strong :style="{ color: toneColorVar(m.tone) }">{{ m.value }}</strong>
                      </span>
                    </template>
                  </template>
                  <template v-else-if="(n.total || 0) > 0">
                    <template v-if="n.balance && n.balance.supported">
                      <span class="rt-metric-item">
                        <strong :style="{ color: rateColor(n.validSuccessPct, n.validTotal) }">
                          {{ (n.validTotal || 0) > 0 ? `${safePct(n.validSuccessPct, 100).toFixed(1)}%` : "—" }}
                        </strong>
                        <span class="up-muted">{{ t("routes.directShortLbl") }}</span>
                      </span>
                      <span class="rt-metric-sep">/</span>
                    </template>
                    <span class="rt-metric-item">
                      <strong>{{ fmtNum(n.total) }}</strong>
                      <span class="up-muted">{{ t("pools.callsShortLbl") }}</span>
                    </span>
                    <template v-if="(n.avgSec || 0) > 0">
                      <span class="rt-metric-sep">/</span>
                      <span class="rt-metric-item">
                        <span>{{ n.avgSec }}s</span>
                        <span v-if="!(n.balance && n.balance.supported) && (n.maxSec || 0) > (n.avgSec || 0)" class="up-muted">({{ t("common.peak", { v: n.maxSec }) }})</span>
                      </span>
                    </template>
                    <template v-if="(n.balance && n.balance.supported) && hasAnyErr(n)">
                      <span class="rt-metric-sep">/</span>
                      <span class="up-err-bits">
                        <span v-if="(n.s429 || 0) > 0" class="up-err-chip is-warn"><em>429</em><b>{{ fmtNum(n.s429) }}</b></span>
                        <span v-if="(n.s5xx || 0) > 0" class="up-err-chip is-danger"><em>5xx</em><b>{{ fmtNum(n.s5xx) }}</b></span>
                      </span>
                    </template>
                  </template>
                  <template v-else>
                    <span class="up-muted">{{ t("pools.idleState") }}</span>
                    <template v-if="(n.probeMs || 0) > 0">
                      <span class="rt-metric-sep">/</span>
                      <span class="up-muted">{{ t("pools.probeMsTag", { ms: n.probeMs }) }}</span>
                    </template>
                    <template v-if="Array.isArray(n.allowedModels) && n.allowedModels.length">
                      <span class="rt-metric-sep">/</span>
                      <span class="up-foot-meta" :title="n.allowedModels.join(', ')">
                        {{ n.allowedModels.length > 1 ? `${n.allowedModels[0]} +${n.allowedModels.length - 1}` : n.allowedModels[0] }}
                      </span>
                    </template>
                  </template>
                </div>

                <!-- Optional Expandable Details Drawer (Full Declarative Metrics & Rows) -->
                <div v-if="expandedCards[n.key] && pv?.display" class="up-pool-drawer">
                  <div v-if="pv.display.metrics && pv.display.metrics.length" class="up-kv-strip mono" :class="{ 'is-2col': pv.display.metrics.length === 2 }">
                    <div v-for="(m, mi) in pv.display.metrics" :key="'dm_' + mi" class="up-kv-tile">
                      <span class="up-kv-lbl">{{ m.label }}</span>
                      <strong class="up-kv-val" :style="{ color: toneColorVar(m.tone) }">{{ m.value }}</strong>
                      <span v-if="m.sub" class="up-kv-sub" :title="m.sub">{{ m.sub }}</span>
                    </div>
                  </div>
                  <div v-if="pv.display.rows && pv.display.rows.length" class="pool-sub-list mono">
                    <div v-for="(rw, ri) in pv.display.rows" :key="'dr_' + ri" class="pool-sub-row">
                      <span style="color:var(--st-text);font-weight:600">
                        {{ rw.title }}
                        <span v-if="rw.leftSub" style="color:var(--st-text-3);font-weight:450;margin-left:4px">{{ rw.leftSub }}</span>
                      </span>
                      <span :style="{ color: rw.tone ? toneColorVar(rw.tone) : 'var(--st-text-2)' }">{{ rw.right }}</span>
                    </div>
                  </div>
                </div>

                <!-- Zone 4: Unified Pinned Footer -->
                <div class="up-card-foot">
                  <div class="up-card-foot-left mono">
                    <span v-if="(n.fbOut || 0) > 0" class="ka-badge warn up-tag">{{ t("pools.fbOutStat", { n: fmtNum(n.fbOut) }) }}</span>
                    <span v-if="(n.fbRescued || 0) > 0" class="ka-badge ok up-tag">{{ t("pools.fbRescuedStat", { n: fmtNum(n.fbRescued) }) }}</span>
                    <span v-if="!(n.fbOut || 0) && !(n.fbRescued || 0) && (n.probeMs || 0) > 0 && (n.total || 0) > 0" class="up-foot-meta">
                      {{ t("pools.probeMsTag", { ms: n.probeMs }) }}
                    </span>
                    <span v-else-if="!(n.fbOut || 0) && !(n.fbRescued || 0) && pv && pv.checkedStr" class="up-foot-meta">
                      {{ t("pools.lastCheck", { time: pv.checkedStr }) }}
                    </span>
                  </div>
                  <div class="up-card-foot-right">
                    <button
                      v-if="ps && hasCardDetails(ps, pv)"
                      type="button"
                      class="ka-btn xs"
                      @click="toggleCardDetail(n.key)"
                    >
                      {{ expandedCards[n.key] ? t("pools.collapseDetailsBtn") : t("pools.detailsBtn") }}
                    </button>
                    <button v-if="n.poolId" type="button" class="ka-btn xs" @click="openEditNodeById(n.poolId)">
                      {{ t("common.edit") }}
                    </button>
                    <button v-else-if="n.isSelfPool" type="button" class="ka-btn xs" @click="openTrackBalanceForOrigin(n)">
                      {{ t("pools.configPoolBtn") }}
                    </button>
                    <button v-else type="button" class="up-bind-pill" @click="openTrackBalanceForOrigin(n)">
                      {{ t("pools.bindBalanceBtn") }}
                    </button>
                  </div>
                </div>
              </template>
            </template>
          </article>
        </div>
      </template>

      <!-- 2B: Clean Aligned Table View for Upstream Nodes -->
      <div v-else class="dt-container">
        <div class="dt-scroll">
          <div v-if="!upNodes.length" class="up-empty-state">
            <span>{{ t("pools.noNodesHint") }}</span>
          </div>
          <div v-else-if="!filteredUpNodes.length" class="up-empty-state">
            <span>{{ t("pools.filterEmptyHint") }}</span>
            <button type="button" class="ka-btn xs" @click="nodeFilter = 'all'">{{ t("pools.showAllBtn") }}</button>
          </div>
          <table v-else class="dt-table up-table up-nodes-table">
            <colgroup>
              <col style="width:22%" />
              <col style="width:21%" />
              <col style="width:14%" />
              <col style="width:17%" />
              <col style="width:13%" />
              <col style="width:13%" />
            </colgroup>
            <thead>
              <tr>
                <th>{{ t("pools.colNode") }}</th>
                <th>{{ t("pools.colBalanceInv") }}</th>
                <th>{{ t("pools.colCallsConc") }}</th>
                <th>{{ t("pools.colDirectRate") }}</th>
                <th>{{ t("pools.colLatencyProbe") }}</th>
                <th style="text-align:right">{{ t("pools.colFailoverAct") }}</th>
              </tr>
            </thead>
            <tbody>
              <template v-for="n in filteredUpNodes" :key="n.key">
                <template v-for="ps in [poolSnapForNode(n)]" :key="n.key + '_tps'">
                  <template v-for="pv in [ps ? poolView(ps) : null]" :key="n.key + '_tpv'">
                    <tr
                      class="up-row"
                      :class="{
                        'is-disabled': !n.enabled,
                        'is-idle': !(n.total || 0) && !(n.inflight || 0) && !(pv?.cc?.inflight || 0) && !(pv?.tr?.total || 0),
                      }"
                    >
                      <td>
                        <div class="up-cell-stack">
                          <div class="up-name-row">
                            <span class="ka-status-dot" :class="!n.enabled ? 'muted' : (nodeIsAlert(n) ? 'danger' : '')"></span>
                            <strong class="up-node-name" :title="n.name">{{ n.name }}</strong>
                            <span v-if="nodeSingleTag(n)" class="ka-badge up-tag" :class="nodeSingleTag(n).cls">
                              {{ nodeSingleTag(n).text }}
                            </span>
                          </div>
                          <div class="up-cell-sub up-sub-clip mono" :title="nodeSubParts(n).title">
                            <span>{{ nodeSubParts(n).text }}</span>
                            <span v-if="!n.connected && n.lastError" style="color:var(--st-danger)"> | {{ n.lastError }}</span>
                          </div>
                        </div>
                      </td>
                      <td class="mono">
                        <div class="up-cell-stack">
                          <template v-if="n.balance && n.balance.supported">
                            <div class="up-meter">
                              <div class="up-meter-top">
                                <strong class="up-bal-val" :style="{ color: n.balance.lowAlert ? 'var(--st-danger)' : 'var(--st-ok)' }">
                                  {{ n.balance.unlimited ? t("pools.unlimitedQuota") : fmtUsd(n.balance.remainingUsd) }}
                                </strong>
                                <span v-if="!n.balance.unlimited && n.balance.totalUsd > 0" class="up-meter-pct">
                                  {{ balancePct(n.balance) }}%
                                </span>
                              </div>
                              <div v-if="!n.balance.unlimited && n.balance.totalUsd > 0" class="mini-meter-track">
                                <div class="mini-meter-fill" :class="balanceBarCls(n.balance)" :style="{ width: balancePct(n.balance) + '%' }"></div>
                              </div>
                              <span class="up-cell-sub up-cell-clip">
                                <template v-if="n.balance.unlimited">{{ n.balance.tokenName || n.balance.source }}</template>
                                <template v-else-if="(n.balance.todayUsedUsd || 0) > 0">
                                  {{ t("pools.todayTotalSub", { today: fmtUsd(n.balance.todayUsedUsd), used: fmtUsd(n.balance.usedUsd) }) }}
                                </template>
                                <template v-else>{{ t("pools.usedTotalSub", { used: fmtUsd(n.balance.usedUsd), total: fmtUsd(n.balance.totalUsd) }) }}</template>
                              </span>
                            </div>
                          </template>
                          <template v-else-if="pv && pv.displayProgress">
                            <div class="up-meter">
                              <div class="up-meter-top">
                                <span class="up-cell-clip">
                                  <span>{{ pv.displayProgress.label }}</span>
                                  <strong v-if="pv.displayProgress.total > 0" style="color:var(--st-text);margin-left:3px">{{ fmtNum(pv.displayProgress.total) }}</strong>
                                </span>
                                <span class="up-meter-pct">{{ pv.displayProgress.summary }}</span>
                              </div>
                              <div class="up-stack-mini">
                                <div
                                  v-for="(seg, si) in pv.displayProgress.segments"
                                  :key="si"
                                  class="up-stack-seg"
                                  :style="{ width: seg.pct.toFixed(1) + '%', background: seg.color }"
                                  :title="`${seg.label}: ${fmtNum(seg.value)}`"
                                ></div>
                              </div>
                              <span v-if="pv.display?.metrics?.length" class="up-cell-sub up-cell-clip">
                                <template v-for="(m, mi) in pv.display.metrics.slice(0, 2)" :key="mi">
                                  <template v-if="mi > 0"> | </template>{{ m.label }} {{ m.value }}
                                </template>
                              </span>
                            </div>
                          </template>
                          <template v-else-if="pv && pv.display?.metrics?.length">
                            <div class="up-cell-stack">
                              <strong :style="{ color: toneColorVar(pv.display.metrics[0].tone) }">
                                {{ pv.display.metrics[0].label }} {{ pv.display.metrics[0].value }}
                              </strong>
                              <span v-if="pv.display.metrics[1]" class="up-cell-sub up-cell-clip">
                                {{ pv.display.metrics[1].label }} {{ pv.display.metrics[1].value }}
                              </span>
                            </div>
                          </template>
                          <template v-else-if="n.provider === 'route-origin'">
                            <div>
                              <button v-if="n.isSelfPool" type="button" class="ka-btn xs" @click="openTrackBalanceForOrigin(n)">
                                {{ t("pools.configPoolBtn") }}
                              </button>
                              <button v-else type="button" class="up-bind-pill" @click="openTrackBalanceForOrigin(n)">
                                {{ t("pools.bindBalanceBtn") }}
                              </button>
                            </div>
                          </template>
                          <template v-else>
                            <span class="up-muted">—</span>
                            <span v-if="n.balance && n.balance.error" class="up-cell-sub up-cell-clip" :title="n.balance.error">{{ n.balance.error }}</span>
                          </template>
                        </div>
                      </td>
                      <td class="mono">
                        <div class="up-cell-stack">
                          <template v-if="(n.total || 0) > 0 || (n.inflight || 0) > 0">
                            <div class="up-calls-row">
                              <strong>{{ fmtNum(n.total || 0) }}</strong>
                              <span v-if="(n.inflight || 0) > 0" class="ka-badge ok up-tag">
                                <span class="tag-dot"></span>{{ t("pools.inflightTag", { n: fmtNum(n.inflight) }) }}
                              </span>
                            </div>
                            <span v-if="pv && (pv.cc.slotLimit || 0) > 0" class="up-cell-sub up-cell-clip">
                              {{ t("routes.slotsShort") }} {{ fmtNum(pv.cc.inflight || 0) }}/{{ fmtNum(pv.cc.slotLimit) }}
                            </span>
                            <span v-else-if="Array.isArray(n.allowedModels) && n.allowedModels.length" class="up-cell-sub up-cell-clip" :title="n.allowedModels.join(', ')">
                              {{ n.allowedModels.length > 1 ? `${n.allowedModels[0]} +${n.allowedModels.length - 1}` : n.allowedModels[0] }}
                            </span>
                          </template>
                          <template v-else-if="pv && ((pv.cc.slotLimit || 0) > 0 || (pv.tr.total || 0) > 0)">
                            <div class="up-calls-row">
                              <strong :class="{ 'up-muted': !(pv.tr.total || 0) }">{{ fmtNum(pv.tr.total || 0) }}</strong>
                              <span v-if="(pv.cc.inflight || 0) > 0" class="ka-badge info up-tag">
                                <span class="tag-dot"></span>{{ t("pools.inflightTag", { n: fmtNum(pv.cc.inflight) }) }}
                              </span>
                            </div>
                            <span v-if="(pv.cc.slotLimit || 0) > 0" class="up-cell-sub up-cell-clip">
                              {{ pv.display?.metrics?.[2]?.label || t("routes.slotsShort") }} {{ fmtNum(pv.cc.inflight || 0) }}/{{ fmtNum(pv.cc.slotLimit) }}
                            </span>
                          </template>
                          <template v-else-if="pv && pv.display?.metrics?.[2]">
                            <strong :style="{ color: toneColorVar(pv.display.metrics[2].tone) }">{{ pv.display.metrics[2].value }}</strong>
                            <span class="up-cell-sub up-cell-clip">{{ pv.display.metrics[2].label }}</span>
                          </template>
                          <template v-else>
                            <div class="up-name-row">
                              <strong class="up-muted">0</strong>
                            </div>
                            <span v-if="Array.isArray(n.allowedModels) && n.allowedModels.length" class="up-cell-sub up-cell-clip" :title="n.allowedModels.join(', ')">
                              {{ n.allowedModels.length > 1 ? `${n.allowedModels[0]} +${n.allowedModels.length - 1}` : n.allowedModels[0] }}
                            </span>
                          </template>
                        </div>
                      </td>
                      <td class="mono">
                        <div v-if="(n.validTotal || 0) > 0" class="up-meter">
                          <div class="up-meter-top">
                            <strong :style="{ color: rateColor(n.validSuccessPct, n.validTotal) }">
                              {{ safePct(n.validSuccessPct, 100).toFixed(1) }}%
                            </strong>
                            <span v-if="!hasAnyErr(n)" class="up-err-clean">{{ t("pools.zeroErrors") }}</span>
                          </div>
                          <div class="mini-meter-track">
                            <div class="mini-meter-fill" :class="rateFillCls(n.validSuccessPct)" :style="{ width: Math.max(4, safePct(n.validSuccessPct, 0)) + '%' }"></div>
                          </div>
                          <div v-if="hasAnyErr(n)" class="up-meter-errs">
                            <span v-if="(n.s429 || 0) > 0" class="up-err-chip is-warn"><em>429</em><b>{{ fmtNum(n.s429) }}</b></span>
                            <span v-if="(n.s5xx || 0) > 0" class="up-err-chip is-danger"><em>5xx</em><b>{{ fmtNum(n.s5xx) }}</b></span>
                          </div>
                        </div>
                        <div v-else-if="pv && (pv.tr.total || 0) > 0" class="up-meter">
                          <div class="up-meter-top">
                            <strong :style="{ color: rateColor(pv.tr.validSuccessPct, pv.tr.total) }">
                              {{ safePct(pv.tr.validSuccessPct, 100).toFixed(1) }}%
                            </strong>
                            <span class="up-err-clean">24h</span>
                          </div>
                          <div class="mini-meter-track">
                            <div class="mini-meter-fill" :class="rateFillCls(pv.tr.validSuccessPct)" :style="{ width: Math.max(4, safePct(pv.tr.validSuccessPct, 0)) + '%' }"></div>
                          </div>
                        </div>
                        <div v-else class="up-cell-stack">
                          <span class="up-muted">—</span>
                          <span class="up-cell-sub">{{ t("pools.idleState") }}</span>
                        </div>
                      </td>
                      <td class="mono">
                        <div class="up-cell-stack">
                          <div>
                            <span v-if="(n.avgSec || 0) > 0" class="ka-badge mono up-lat-pill">
                              {{ n.avgSec }}s<template v-if="(n.maxSec || 0) > (n.avgSec || 0)"> / {{ t("common.peak", { v: fmtNum(n.maxSec) }) }}</template>
                            </span>
                            <span v-else-if="pv && (pv.tr.avgDurationSec || 0) > 0" class="ka-badge mono up-lat-pill">
                              {{ pv.tr.avgDurationSec }}s
                            </span>
                            <span v-else class="up-muted">—</span>
                          </div>
                          <span v-if="(n.probeMs || 0) > 0" class="up-cell-sub">{{ t("pools.probeMsTag", { ms: n.probeMs }) }}</span>
                        </div>
                      </td>
                      <td style="text-align:right">
                        <div class="up-act-cell">
                          <span v-if="(n.fbOut || 0) > 0" class="ka-badge warn mono up-tag">
                            {{ t("pools.fbOutStat", { n: fmtNum(n.fbOut) }) }}
                          </span>
                          <span v-if="(n.fbRescued || 0) > 0" class="ka-badge ok mono up-tag">
                            {{ t("pools.fbRescuedStat", { n: fmtNum(n.fbRescued) }) }}
                          </span>
                          <button v-if="n.poolId" type="button" class="ka-btn xs" @click="openEditNodeById(n.poolId)">
                            {{ t("common.edit") }}
                          </button>
                          <span v-if="!n.poolId && !(n.fbOut || 0) && !(n.fbRescued || 0)" class="up-muted mono">—</span>
                        </div>
                      </td>
                    </tr>
                  </template>
                </template>
              </template>
            </tbody>
          </table>
        </div>
      </div>
    </template>

    <!-- =====================================================================
         SUB-TAB 3: VIRTUAL GATEWAY KEYS (sk-aigate-... Unified Auth & /v1 Aggregation)
         ===================================================================== -->
    <template v-else-if="subTab === 'keys'">
      <!-- Security Posture & Unified Gateway Base URL Bar -->
      <div class="st-panel gk-posture-bar">
        <div class="gk-posture-left">
          <div class="gk-endpoint-line">
            <span class="ka-badge ok up-tag">{{ t("gwKeys.unifiedEntryBadge") }}</span>
            <button
              type="button"
              class="ch-copy-pill mono"
              :title="t('settings.copyLink')"
              @click="copyPlainText(gatewayBaseOrigin)"
            >
              <span>{{ gatewayBaseOrigin }}</span>
              <svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>
            </button>
            <span class="up-cell-sub">{{ t("gwKeys.postureHint") }}</span>
          </div>
        </div>
        <div class="gk-posture-right">
          <button
            type="button"
            class="choice-chip is-compact"
            :class="{ 'is-on': gatewayAuthCfg.requireGatewayKey }"
            :title="t('gwKeys.requireKeyTip')"
            @click="toggleRequireGatewayKey"
          >
            <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
            <span>{{ t("gwKeys.requireKeyToggle") }}</span>
          </button>
          <button
            v-if="gatewayAuthCfg.requireGatewayKey"
            type="button"
            class="choice-chip is-compact"
            :class="{ 'is-on': gatewayAuthCfg.allowTrustedPeersCompat }"
            :title="t('gwKeys.trustedCompatTip')"
            @click="toggleTrustedPeersCompat"
          >
            <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
            <span>{{ t("gwKeys.trustedCompatToggle") }}</span>
          </button>
        </div>
      </div>

      <!-- Newly Issued / Rotated Key Centered Copy Modal -->
      <Teleport to="body">
        <div
          class="ka-backdrop modal-top"
          :class="{ open: Boolean(store.settings.lastIssuedKey) }"
          @click.self="dismissIssuedKeyModal"
        >
          <section
            v-if="store.settings.lastIssuedKey"
            class="ka-modal"
            style="max-width:480px"
            role="dialog"
            aria-modal="true"
            :aria-label="t('gwKeys.issuedBannerTitle', { name: store.settings.lastIssuedKey.name || 'Key' })"
          >
            <header class="ka-modal-head">
              <div class="ka-modal-head-left">
                <span class="ka-status-dot"></span>
                <strong class="ka-modal-title">{{ t("gwKeys.issuedBannerTitle", { name: store.settings.lastIssuedKey.name || "Key" }) }}</strong>
              </div>
              <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="dismissIssuedKeyModal">
                <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
              </button>
            </header>
            <div class="ka-modal-body-scroll" style="display:flex;flex-direction:column;gap:10px">
              <div class="up-cell-sub" style="line-height:1.5">{{ t("gwKeys.issuedBannerSub") }}</div>
              <code class="gk-issued-code mono">{{ store.settings.lastIssuedKey.key }}</code>
            </div>
            <footer class="ka-modal-foot-bar">
              <div class="ka-modal-foot-actions">
                <button type="button" class="ka-btn" @click="dismissIssuedKeyModal">
                  {{ t("common.close") }}
                </button>
                <button type="button" class="ka-btn primary" @click="copyIssuedSecret(store.settings.lastIssuedKey.key)">
                  {{ t("gwKeys.copyFullKeyBtn") }}
                </button>
              </div>
            </footer>
          </section>
        </div>
      </Teleport>

      <!-- 3A: Unified 3-Column Gateway Key Cards -->
      <template v-if="viewMode === 'cards'">
        <div v-if="!gatewayKeysList.length" class="st-panel up-empty-state">
          <span>{{ t("gwKeys.emptyHint") }}</span>
          <button type="button" class="ka-btn sm primary" @click="openKeyEditorModal(null)">{{ t("gwKeys.newKeyBtn") }}</button>
        </div>
        <div v-else-if="!filteredGatewayKeys.length" class="st-panel up-empty-state">
          <span>{{ t("pools.filterEmptyHint") }}</span>
          <button type="button" class="ka-btn xs" @click="keyFilter = 'all'">{{ t("pools.showAllBtn") }}</button>
        </div>
        <div v-else class="up-cards-grid is-uniform">
          <article
            v-for="gk in filteredGatewayKeys"
            :key="gk.id"
            class="up-card gw-card"
            :class="{ 'is-disabled': gk.enabled === false }"
          >
            <div class="up-card-head">
              <div class="up-card-title-col">
                <div class="up-name-row">
                  <span class="ka-status-dot" :class="gk.enabled === false ? 'muted' : ''"></span>
                  <strong class="up-card-name" :title="gk.name">{{ gk.name }}</strong>
                  <span v-if="gk.site" class="ka-badge info up-tag">{{ resolveSiteLabel(gk.site) }}</span>
                </div>
                <div class="up-route-sub-line mono">
                  <button
                    type="button"
                    class="ch-copy-pill mono gk-key-copy-pill"
                    :title="t('gwKeys.clickToCopyTip')"
                    @click="copyGatewayKeySecret(gk)"
                  >
                    <span class="gk-key-text">{{ displayedGatewayKey(gk) }}</span>
                    <svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>
                  </button>
                  <button
                    type="button"
                    class="gk-eye-btn"
                    :title="isKeyRevealed(gk.id) ? t('gwKeys.hideKeyTip') : t('gwKeys.revealKeyTip')"
                    @click="toggleRevealGatewayKey(gk)"
                  >
                    <svg v-if="isKeyRevealed(gk.id)" width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17.94 17.94A10.07 10.07 0 0 1 12 20c-7 0-11-8-11-8a18.45 18.45 0 0 1 5.06-5.94"/><path d="M9.9 4.24A9.12 9.12 0 0 1 12 4c7 0 11 8 11 8a18.5 18.5 0 0 1-2.16 3.19"/><line x1="1" y1="1" x2="23" y2="23"/></svg>
                    <svg v-else width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z"/><circle cx="12" cy="12" r="3"/></svg>
                  </button>
                  <span v-if="(gk.maxInflight || 0) > 0" class="ka-badge up-tag mono">
                    {{ t("gwKeys.capTag", { cur: gk.stats?.inflight || 0, max: gk.maxInflight }) }}
                  </span>
                </div>
              </div>
              <span
                class="ka-badge up-tag"
                :class="gk.enabled === false ? '' : ((gk.stats?.inflight || 0) > 0 ? 'ok mono' : 'ok')"
              >
                <span v-if="gk.enabled !== false" class="tag-dot"></span>
                {{ gk.enabled === false
                  ? t("pools.disabled")
                  : ((gk.stats?.inflight || 0) > 0 ? t("pools.inflightTag", { n: fmtNum(gk.stats.inflight) }) : t("gwKeys.statusActive")) }}
              </span>
            </div>

            <div class="gw-card-body">
              <div class="up-route-topo mono">
                <span class="up-hop-item is-primary">
                  <span class="up-hop-rail" aria-hidden="true"><span class="up-hop-dot"></span></span>
                  <span class="up-hop-tier" aria-hidden="true">{{ t("gwKeys.scopeRouteShort") }}</span>
                  <span class="up-hop-label" :title="formatKeyRoutesSummary(gk)">{{ formatKeyRoutesSummary(gk) }}</span>
                </span>
                <span class="up-hop-item is-backup is-ok">
                  <span class="up-hop-rail" aria-hidden="true"><span class="up-hop-dot"></span></span>
                  <span class="up-hop-tier" aria-hidden="true">{{ t("gwKeys.scopeModelShort") }}</span>
                  <span class="up-hop-label" :title="(gk.allowedModels || []).join(', ')">{{ formatKeyModelsSummary(gk) }}</span>
                </span>
              </div>
            </div>

            <div class="rt-metrics-bar mono">
              <span class="rt-metric-item">
                <strong class="rt-metric-val">{{ fmtNum(gk.stats?.totalCalls || 0) }}</strong>
                <span class="up-muted rt-metric-lbl">{{ t("pools.callsShortLbl") }}</span>
              </span>
              <span class="rt-metric-sep">/</span>
              <span class="rt-metric-item">
                <strong class="rt-metric-val" style="color:var(--st-ok)">{{ fmtNum(gk.stats?.okCalls || 0) }}</strong>
                <span class="up-muted rt-metric-lbl">2xx</span>
              </span>
              <template v-if="(gk.stats?.rejected429 || 0) > 0">
                <span class="rt-metric-sep">/</span>
                <span class="rt-metric-item">
                  <span class="up-err-chip is-warn"><em>429</em><b>{{ fmtNum(gk.stats.rejected429) }}</b></span>
                </span>
              </template>
              <span class="rt-metric-sep">/</span>
              <span class="rt-metric-item">
                <span class="up-muted rt-metric-lbl">{{ formatKeyLastUsed(gk.stats?.lastUsedMs) }}</span>
              </span>
            </div>

            <div class="up-card-foot">
              <div class="up-card-foot-left">
                <button
                  type="button"
                  class="choice-chip is-compact"
                  :class="{ 'is-on': gk.enabled !== false }"
                  @click="toggleSingleGatewayKey(gk)"
                >
                  <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                  <span>{{ gk.enabled !== false ? t("gwKeys.statusActive") : t("pools.disabled") }}</span>
                </button>
              </div>
              <div class="up-card-foot-right">
                <button type="button" class="ka-btn xs" @click="clickRotateGatewayKey(gk)">
                  {{ store.settings.pendingRotateKeyId === gk.id ? t("gwKeys.confirmRotate") : t("gwKeys.rotateBtn") }}
                </button>
                <button type="button" class="ka-btn xs" @click="openKeyEditorModal(gk)">
                  {{ t("common.edit") }}
                </button>
                <button type="button" class="ka-btn xs danger" @click="clickDeleteGatewayKey(gk)">
                  {{ store.settings.pendingDeleteKeyId === gk.id ? t("common.confirmDelete") : t("common.delete") }}
                </button>
              </div>
            </div>
          </article>
        </div>
      </template>

      <!-- 3B: Table View for Gateway Keys -->
      <div v-else class="dt-container">
        <div class="dt-scroll">
          <div v-if="!gatewayKeysList.length" class="up-empty-state">
            <span>{{ t("gwKeys.emptyHint") }}</span>
            <button type="button" class="ka-btn sm primary" @click="openKeyEditorModal(null)">{{ t("gwKeys.newKeyBtn") }}</button>
          </div>
          <div v-else-if="!filteredGatewayKeys.length" class="up-empty-state">
            <span>{{ t("pools.filterEmptyHint") }}</span>
            <button type="button" class="ka-btn xs" @click="keyFilter = 'all'">{{ t("pools.showAllBtn") }}</button>
          </div>
          <table v-else class="dt-table up-table">
            <colgroup>
              <col style="width:25%" />
              <col style="width:25%" />
              <col style="width:16%" />
              <col style="width:16%" />
              <col style="width:18%" />
            </colgroup>
            <thead>
              <tr>
                <th>{{ t("gwKeys.colKeyName") }}</th>
                <th>{{ t("gwKeys.colScope") }}</th>
                <th>{{ t("gwKeys.colSiteCap") }}</th>
                <th>{{ t("gwKeys.colUsage") }}</th>
                <th style="text-align:right">{{ t("common.actions") }}</th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="gk in filteredGatewayKeys"
                :key="gk.id"
                class="up-row"
                :class="{ 'is-disabled': gk.enabled === false }"
              >
                <td>
                  <div class="up-cell-stack">
                    <div class="up-name-row">
                      <span class="ka-status-dot" :class="gk.enabled === false ? 'muted' : ''"></span>
                      <strong class="up-node-name" :title="gk.name">{{ gk.name }}</strong>
                    </div>
                    <div class="up-route-sub-line mono">
                      <button
                        type="button"
                        class="ch-copy-pill mono gk-key-copy-pill"
                        :title="t('gwKeys.clickToCopyTip')"
                        @click="copyGatewayKeySecret(gk)"
                      >
                        <span class="gk-key-text">{{ displayedGatewayKey(gk) }}</span>
                        <svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/></svg>
                      </button>
                      <button
                        type="button"
                        class="gk-eye-btn"
                        :title="isKeyRevealed(gk.id) ? t('gwKeys.hideKeyTip') : t('gwKeys.revealKeyTip')"
                        @click="toggleRevealGatewayKey(gk)"
                      >
                        <svg v-if="isKeyRevealed(gk.id)" width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17.94 17.94A10.07 10.07 0 0 1 12 20c-7 0-11-8-11-8a18.45 18.45 0 0 1 5.06-5.94"/><path d="M9.9 4.24A9.12 9.12 0 0 1 12 4c7 0 11 8 11 8a18.5 18.5 0 0 1-2.16 3.19"/><line x1="1" y1="1" x2="23" y2="23"/></svg>
                        <svg v-else width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z"/><circle cx="12" cy="12" r="3"/></svg>
                      </button>
                    </div>
                  </div>
                </td>
                <td class="mono">
                  <div class="up-cell-stack">
                    <span class="up-cell-clip" :title="formatKeyRoutesSummary(gk)">
                      {{ formatKeyRoutesSummary(gk) }}
                    </span>
                    <span class="up-cell-sub up-cell-clip" :title="(gk.allowedModels || []).join(', ')">
                      {{ formatKeyModelsSummary(gk) }}
                    </span>
                  </div>
                </td>
                <td class="mono">
                  <div class="up-cell-stack">
                    <span>{{ gk.site ? resolveSiteLabel(gk.site) : t("gwKeys.siteAutoShort") }}</span>
                    <span class="up-cell-sub">
                      {{ (gk.maxInflight || 0) > 0
                        ? t("gwKeys.capTag", { cur: gk.stats?.inflight || 0, max: gk.maxInflight })
                        : t("gwKeys.unlimitedCap") }}
                    </span>
                  </div>
                </td>
                <td class="mono">
                  <div class="up-cell-stack">
                    <div class="up-calls-row">
                      <strong>{{ fmtNum(gk.stats?.totalCalls || 0) }}</strong>
                      <span class="up-cell-sub" style="color:var(--st-ok)">2xx {{ fmtNum(gk.stats?.okCalls || 0) }}</span>
                      <span v-if="(gk.stats?.rejected429 || 0) > 0" class="up-err-chip is-warn"><em>429</em><b>{{ fmtNum(gk.stats.rejected429) }}</b></span>
                    </div>
                    <span class="up-cell-sub">{{ formatKeyLastUsed(gk.stats?.lastUsedMs) }}</span>
                  </div>
                </td>
                <td style="text-align:right">
                  <div class="up-act-cell">
                    <button type="button" class="ka-btn xs" @click="toggleSingleGatewayKey(gk)">
                      {{ gk.enabled === false ? t("gwKeys.enableShortBtn") : t("gwKeys.disableShortBtn") }}
                    </button>
                    <button type="button" class="ka-btn xs" @click="clickRotateGatewayKey(gk)">
                      {{ store.settings.pendingRotateKeyId === gk.id ? t("gwKeys.confirmRotate") : t("gwKeys.rotateBtn") }}
                    </button>
                    <button type="button" class="ka-btn xs" @click="openKeyEditorModal(gk)">
                      {{ t("common.edit") }}
                    </button>
                    <button type="button" class="ka-btn xs danger" @click="clickDeleteGatewayKey(gk)">
                      {{ store.settings.pendingDeleteKeyId === gk.id ? t("common.confirmDelete") : t("common.delete") }}
                    </button>
                  </div>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>
    </template>

    <!-- =====================================================================
         SUB-TAB 4: PROTOCOL COMPATIBILITY RULES (Unified Cards + Table View)
         ===================================================================== -->
    <template v-else>
      <!-- 3A: Unified 3-Column Rule Cards -->
      <template v-if="viewMode === 'cards'">
        <div v-if="!availableRulesList.length" class="st-panel up-empty-state">
          <span>{{ t("routes.rulesEmpty") }}</span>
        </div>
        <div v-else-if="!filteredRules.length" class="st-panel up-empty-state">
          <span>{{ t("pools.filterEmptyHint") }}</span>
          <button type="button" class="ka-btn xs" @click="ruleFilter = 'all'">{{ t("pools.showAllBtn") }}</button>
        </div>
        <div v-else class="up-cards-grid is-uniform">
          <article v-for="rl in filteredRules" :key="rl.id" class="up-card gw-card">
            <div class="up-card-head">
              <div class="up-card-title-col">
                <div class="up-name-row">
                  <span class="ka-status-dot" :class="rl.enabled === false ? 'muted' : ''"></span>
                  <strong class="up-card-name" :title="formatRuleName(rl)">{{ formatRuleName(rl) }}</strong>
                  <span class="ka-badge up-tag" :class="categoryBadgeInfo(resolveRuleCategory(rl)).cls">
                    {{ categoryBadgeInfo(resolveRuleCategory(rl)).short }}
                  </span>
                </div>
                <div class="up-route-sub-line mono">
                  <span class="up-foot-meta">{{ rl.id }}</span>
                </div>
              </div>
              <span class="ka-badge up-tag" :class="rl.builtin ? '' : 'ok'">
                {{ rl.builtin ? t("routes.builtinBadge") : t("settings.customBadge") }}
              </span>
            </div>

            <div class="gw-card-body">
              <div class="up-rule-desc">
                {{ formatRuleDesc(rl, t("routes.ruleDefaultDesc")) }}
              </div>
            </div>

            <div class="rt-metrics-bar is-rule-bar mono">
              <template v-if="routesUsingRuleMap.get(rl.id)?.length">
                <span class="ka-status-dot" style="width:6px;height:6px;flex-shrink:0"></span>
                <span class="up-flex-clip" :title="routesUsingRuleMap.get(rl.id).join(', ')">{{ t("routes.boundRoutes", { n: routesUsingRuleMap.get(rl.id).length, names: routesUsingRuleMap.get(rl.id).slice(0, 2).join(", ") + (routesUsingRuleMap.get(rl.id).length > 2 ? ` +${routesUsingRuleMap.get(rl.id).length - 2}` : "") }) }}</span>
              </template>
              <span v-else class="up-muted up-flex-clip">{{ t("routes.unboundRule") }}</span>
            </div>

            <div class="up-card-foot">
              <div class="up-card-foot-left mono">
                <span class="up-foot-meta">
                  {{ categoryBadgeInfo(resolveRuleCategory(rl)).full }}
                </span>
              </div>
              <div class="up-card-foot-right">
                <button v-if="rl.builtin" type="button" class="ka-btn xs" @click="openRuleEditorModal(rl, true)">
                  {{ t("settings.cloneRule") }}
                </button>
                <template v-else>
                  <button type="button" class="ka-btn xs" @click="openRuleEditorModal(rl, false)">
                    {{ t("common.edit") }}
                  </button>
                  <button type="button" class="ka-btn xs danger" @click="clickDeleteCustomRule(rl.id)">
                    {{ store.settings.pendingDeleteRuleId === rl.id ? t("common.confirmDelete") : t("common.delete") }}
                  </button>
                </template>
              </div>
            </div>
          </article>
        </div>
      </template>

      <!-- 3B: Unified Table View for Protocol Rules -->
      <div v-else class="dt-container">
        <div class="dt-scroll">
          <div v-if="!availableRulesList.length" class="up-empty-state">
            <span>{{ t("routes.rulesEmpty") }}</span>
          </div>
          <div v-else-if="!filteredRules.length" class="up-empty-state">
            <span>{{ t("pools.filterEmptyHint") }}</span>
            <button type="button" class="ka-btn xs" @click="ruleFilter = 'all'">{{ t("pools.showAllBtn") }}</button>
          </div>
          <table v-else class="dt-table up-table up-rules-table">
            <colgroup>
              <col style="width:24%" />
              <col style="width:14%" />
              <col style="width:32%" />
              <col style="width:16%" />
              <col style="width:14%" />
            </colgroup>
            <thead>
              <tr>
                <th>{{ t("routes.colRuleName") }}</th>
                <th>{{ t("routes.colRuleProto") }}</th>
                <th>{{ t("routes.colRuleDesc") }}</th>
                <th>{{ t("routes.colRuleBound") }}</th>
                <th style="text-align:right">{{ t("common.actions") }}</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="rl in filteredRules" :key="rl.id" class="up-row">
                <td>
                  <div class="up-cell-stack">
                    <div class="up-name-row">
                      <span class="ka-status-dot" :class="rl.enabled === false ? 'muted' : ''"></span>
                      <strong class="up-node-name" :title="formatRuleName(rl)">{{ formatRuleName(rl) }}</strong>
                      <span class="ka-badge up-tag" :class="rl.builtin ? '' : 'ok'">
                        {{ rl.builtin ? t("routes.builtinBadge") : t("settings.customBadge") }}
                      </span>
                    </div>
                    <span class="up-cell-sub mono">{{ rl.id }}</span>
                  </div>
                </td>
                <td>
                  <div class="up-name-row">
                    <span class="ka-badge up-tag" :class="categoryBadgeInfo(resolveRuleCategory(rl)).cls">
                      {{ categoryBadgeInfo(resolveRuleCategory(rl)).short }}
                    </span>
                  </div>
                </td>
                <td class="up-wrap-cell">
                  <span class="up-cell-sub" style="color:var(--st-text-2)">{{ formatRuleDesc(rl, t("routes.ruleDefaultDesc")) }}</span>
                </td>
                <td class="mono">
                  <div class="up-cell-stack">
                    <template v-if="routesUsingRuleMap.get(rl.id)?.length">
                      <strong>{{ routesUsingRuleMap.get(rl.id).length }}</strong>
                      <span class="up-cell-sub up-cell-clip" :title="routesUsingRuleMap.get(rl.id).join(', ')">
                        {{ routesUsingRuleMap.get(rl.id).slice(0, 2).join(", ") }}
                      </span>
                    </template>
                    <span v-else class="up-muted">—</span>
                  </div>
                </td>
                <td style="text-align:right">
                  <div class="up-act-cell">
                    <button v-if="rl.builtin" type="button" class="ka-btn xs" @click="openRuleEditorModal(rl, true)">
                      {{ t("settings.cloneRule") }}
                    </button>
                    <template v-else>
                      <button type="button" class="ka-btn xs" @click="openRuleEditorModal(rl, false)">
                        {{ t("common.edit") }}
                      </button>
                      <button type="button" class="ka-btn xs danger" @click="clickDeleteCustomRule(rl.id)">
                        {{ store.settings.pendingDeleteRuleId === rl.id ? t("common.confirmDelete") : t("common.delete") }}
                      </button>
                    </template>
                  </div>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>
    </template>
  </section>
</template>
