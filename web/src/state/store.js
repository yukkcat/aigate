import { reactive, markRaw } from "vue";
import { fmtMinShort, fmtMinFull } from "../utils/format";
import { t } from "../i18n";

const boot = window.__AIGATE_BOOT__ || {};
export const BRAND_TITLE = (boot.brandTitle && !boot.brandTitle.includes("BRAND_TITLE"))
  ? boot.brandTitle
  : "AIGate";
export const IS_GUEST_PAGE = Boolean(boot.guestPage)
  || location.pathname === "/status"
  || location.pathname === "/status/";
const rawBootVer = String(boot.version || "").trim();
export const BOOT_VERSION = (IS_GUEST_PAGE ? "" : ((rawBootVer && !rawBootVer.includes("__AIGATE_")) ? rawBootVer : ""))
  .replace(/^v/i, "");
const rawBootRepoUrl = String(boot.repoUrl || "").trim();
export const BOOT_REPO_URL = IS_GUEST_PAGE
  ? ""
  : ((rawBootRepoUrl && !rawBootRepoUrl.includes("__AIGATE_")) ? rawBootRepoUrl : "");
const rawBootImageRepo = String(boot.imageRepo || "").trim();
export const BOOT_IMAGE_REPO = IS_GUEST_PAGE
  ? ""
  : ((rawBootImageRepo && !rawBootImageRepo.includes("__AIGATE_")) ? rawBootImageRepo : "");
const RAW_TOKEN = (!IS_GUEST_PAGE && boot.opsToken && !boot.opsToken.includes("__AIGATE_OPS_TOKEN__"))
  ? boot.opsToken
  : "";

if (location.search.includes("token=")) {
  const cleanUrl = new URL(location.href);
  cleanUrl.searchParams.delete("token");
  history.replaceState(null, "", cleanUrl.pathname + cleanUrl.search);
}

export function buildUrl(path, params) {
  const u = new URL(path, location.origin);
  if (RAW_TOKEN) u.searchParams.set("token", RAW_TOKEN);
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== null && v !== "") u.searchParams.set(k, String(v));
    }
  }
  return u.pathname + u.search;
}

let initSite = "all";
try {
  const s = localStorage.getItem("aigate-ops-site");
  if (s && typeof s === "string") initSite = s;
} catch (e) {}

function getSystemTheme() {
  try {
    return (window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches) ? "dark" : "light";
  } catch (e) {
    return "dark";
  }
}

function readInitThemePref() {
  try {
    const saved = localStorage.getItem("aigate-ops-theme-pref");
    if (saved === "light" || saved === "dark" || saved === "system") return saved;
  } catch (e) {}
  return "system";
}

function resolveThemeFromPref(pref) {
  if (pref === "light" || pref === "dark") return pref;
  return getSystemTheme();
}

const initThemePref = readInitThemePref();
const initTheme = resolveThemeFromPref(initThemePref);

export const store = reactive({
  themePref: initThemePref,
  theme: initTheme,
  isGuest: IS_GUEST_PAGE,
  site: initSite,
  page: "overview",
  prevPage: "overview",
  routesSubTab: "channels",
  poolScope: "all",
  zoomMins: 1440,
  groupFilter: "all",
  routeWin: "h24",
  showModels: true,
  expandedGroups: {},
  latGroup: "multi",
  eventFilter: "all",
  hiddenCurves: {},
  data: null,
  seriesRev: 0,
  dynamicGroupIds: [],
  refreshing: false,
  pollCount: 0,
  knownBuildId: null,
  toasts: [],

  // Modals & settings state
  modals: {
    settings: false,
    updater: false,
    channelEditor: false,
    ruleEditor: false,
    siteEditor: false,
    poolMgr: false,
    poolEditor: false,
    keyEditor: false,
    poolSpec: false,
  },
  modalDirty: {
    settings: false,
    channelEditor: false,
    ruleEditor: false,
    siteEditor: false,
    poolEditor: false,
    keyEditor: false,
  },
  updater: {
    loading: false,
    info: null,
  },
  settings: {
    loaded: false,
    data: null,
    draftRoutes: [],
    activeTab: "policies",
    groupSiteFilter: "all",
    expandedGroupKeys: {},
    expandedInactiveSites: {},
    pendingDeleteSiteId: "",
    pendingDeleteChannelIdx: -1,
    pendingDeletePoolId: "",
    pendingDeleteRuleId: "",
    pendingDeleteKeyId: "",
    pendingRotateKeyId: "",
    revealedKeys: {},
    visibleKeyIds: {},
    persistedAt: "",
    editingChannelIdx: -1,
    editingChannel: null,
    editingRule: null,
    ruleCloneMode: false,
    onRuleSavedCallback: null,
    editingSite: null,
    editingPool: null,
    editingKey: null,
    lastIssuedKey: null,
    poolSpecText: "",
  },
});

let toastSeq = 1;
export function dismissToast(id) {
  const idx = store.toasts.findIndex((t) => t.id === id);
  if (idx !== -1) store.toasts.splice(idx, 1);
}

export function toast(msg, kind = "ok") {
  const id = toastSeq++;
  store.toasts.push({ id, msg, kind });
  if (store.toasts.length > 4) {
    store.toasts.shift();
  }
  setTimeout(() => {
    dismissToast(id);
  }, 2600);
}

export function resolveSiteLabel(siteId) {
  if (!siteId || siteId === "shared") return t("common.sharedSites");
  if (siteId === "all") return t("common.allSites");
  const list = store.settings.data?.monitorSites || store.data?.monitorSites || [];
  const found = list.find((s) => s.id === siteId);
  if (found && found.name) return found.name;
  if (siteId === "custom") return t("common.gatewayChannel");
  return siteId;
}

export function markPersistedNow() {
  store.settings.persistedAt = new Date(Date.now() + 8 * 3600000).toISOString().slice(11, 19);
}

function syncDynamicFavicon(resolved) {
  try {
    const isLight = resolved === "light";
    const big = isLight ? "%23101B24" : "%23F5FAF9";
    const sm = isLight ? "%2310B981" : "%2347E7B3";
    const href = `data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 72 72'><path fill='${big}' d='M36.00 3.00 L45.71 23.44 L39.61 36.28 L36.00 28.68 L16.85 69.00 L4.65 69.00 Z'/><path fill='${sm}' d='M48.59 29.50 L67.35 69.00 L56.75 69.00 L48.59 51.82 L40.43 69.00 L29.83 69.00 Z'/></svg>`;
    let link = document.querySelector("link[rel='icon'][type='image/svg+xml']") || document.querySelector("link[rel='icon']");
    if (!link) {
      link = document.createElement("link");
      link.rel = "icon";
      link.type = "image/svg+xml";
      document.head.appendChild(link);
    }
    link.href = href;
  } catch (e) {}
}

function applyEffectiveTheme(resolved) {
  store.theme = resolved;
  document.documentElement.dataset.theme = resolved;
  document.documentElement.style.colorScheme = resolved;
  try {
    const tc = document.querySelector('meta[name="theme-color"]');
    if (tc) tc.setAttribute("content", resolved === "light" ? "#ffffff" : "#171719");
  } catch (e) {}
  syncDynamicFavicon(resolved);
  store.seriesRev += 1;
}

syncDynamicFavicon(initTheme);

export function setThemePref(pref) {
  const clean = (pref === "light" || pref === "dark") ? pref : "system";
  store.themePref = clean;
  try { localStorage.setItem("aigate-ops-theme-pref", clean); } catch (e) {}
  applyEffectiveTheme(resolveThemeFromPref(clean));
}

export function toggleTheme() {
  const sysDark = getSystemTheme() === "dark";
  let next;
  if (store.themePref === "system") {
    next = sysDark ? "light" : "dark";
  } else if (store.themePref === "light") {
    next = sysDark ? "dark" : "system";
  } else {
    next = sysDark ? "system" : "light";
  }
  setThemePref(next);
}

try {
  const mq = window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)");
  if (mq) {
    const onSystemChange = (ev) => {
      if (store.themePref === "system") {
        applyEffectiveTheme(ev.matches ? "dark" : "light");
      }
    };
    if (typeof mq.addEventListener === "function") mq.addEventListener("change", onSystemChange);
    else if (typeof mq.addListener === "function") mq.addListener(onSystemChange);
  }
} catch (e) {}

const COL_KEYS = ["total", "ok", "rescued", "s400", "s451", "err", "rate", "latGen", "latPri", "latFb", "latMax"];

// Plain non-reactive storage for heavy 1440-minute arrays & per-site instant-switch cache (zero Vue Proxy overhead)
let rawSeries1440 = [];
const siteCache = new Map();
let activeStatsAbort = null;
let hasPrefetchedSites = false;

function mergeSeriesColumnarInto(targetSeries, col) {
  if (!col || typeof col.len !== "number" || col.len <= 0) {
    return { series: targetSeries, grpIds: null };
  }
  const len = col.len;
  const startMin = col.startMin;
  const endMin = startMin + len - 1;
  const byGrp = col.byGroup || {};
  const grpIds = Object.keys(byGrp);
  const nextGrpIds = (grpIds.length > 0 || len >= 1400) ? grpIds : null;

  // O(len) fast in-place update on 6-minute incremental polls
  if (
    len < 1400 &&
    targetSeries.length === 1440 &&
    targetSeries[1439] &&
    endMin >= targetSeries[1439].mIdx &&
    endMin - targetSeries[1439].mIdx <= 12
  ) {
    const shift = endMin - targetSeries[1439].mIdx;
    if (shift > 0) {
      targetSeries.splice(0, shift);
      for (let s = 0; s < shift; s++) {
        const m = endMin - (shift - 1 - s);
        const blank = { mIdx: m, time: fmtMinShort(m), fullTime: fmtMinFull(m), rate: -1 };
        for (let k = 0; k < COL_KEYS.length; k++) {
          if (COL_KEYS[k] !== "rate") blank[COL_KEYS[k]] = 0;
        }
        targetSeries.push(blank);
      }
    }
    const baseMin = targetSeries[0].mIdx;
    for (let i = 0; i < len; i++) {
      const mIdx = startMin + i;
      const arrIdx = mIdx - baseMin;
      if (arrIdx < 0 || arrIdx >= 1440) continue;
      const pt = targetSeries[arrIdx];
      for (let k = 0; k < COL_KEYS.length; k++) {
        const key = COL_KEYS[k];
        pt[key] = col[key] ? col[key][i] : 0;
      }
      for (let g = 0; g < grpIds.length; g++) {
        const gid = grpIds[g];
        const gs = byGrp[gid];
        if (!gs) continue;
        pt["g_lat_" + gid] = gs.lat ? (gs.lat[i] || 0) : 0;
        pt["g_max_" + gid] = gs.maxLat ? (gs.maxLat[i] || 0) : 0;
        pt["g_tot_" + gid] = gs.total ? (gs.total[i] || 0) : 0;
        pt["g_ok_" + gid] = gs.ok ? (gs.ok[i] || 0) : 0;
        pt["g_err_" + gid] = gs.err ? (gs.err[i] || 0) : 0;
        pt["g_rate_" + gid] = (gs.rate && gs.rate[i] !== undefined) ? gs.rate[i] : -1;
      }
    }
    return { series: targetSeries, grpIds: nextGrpIds };
  }

  const byMin = new Map();
  for (let i = 0; i < targetSeries.length; i++) {
    const p = targetSeries[i];
    byMin.set(p.mIdx, p);
  }
  for (let i = 0; i < len; i++) {
    const mIdx = startMin + i;
    let pt = byMin.get(mIdx);
    if (!pt) {
      pt = { mIdx, time: fmtMinShort(mIdx), fullTime: fmtMinFull(mIdx) };
      byMin.set(mIdx, pt);
    }
    for (let k = 0; k < COL_KEYS.length; k++) {
      const key = COL_KEYS[k];
      pt[key] = col[key] ? col[key][i] : 0;
    }
    for (let g = 0; g < grpIds.length; g++) {
      const gid = grpIds[g];
      const gs = byGrp[gid];
      if (!gs) continue;
      pt["g_lat_" + gid] = gs.lat ? (gs.lat[i] || 0) : 0;
      pt["g_max_" + gid] = gs.maxLat ? (gs.maxLat[i] || 0) : 0;
      pt["g_tot_" + gid] = gs.total ? (gs.total[i] || 0) : 0;
      pt["g_ok_" + gid] = gs.ok ? (gs.ok[i] || 0) : 0;
      pt["g_err_" + gid] = gs.err ? (gs.err[i] || 0) : 0;
      pt["g_rate_" + gid] = (gs.rate && gs.rate[i] !== undefined) ? gs.rate[i] : -1;
    }
  }
  const firstMin = endMin - 1439;
  const out = new Array(1440);
  for (let i = 0; i < 1440; i++) {
    const m = firstMin + i;
    let pt = byMin.get(m);
    if (!pt) {
      pt = { mIdx: m, time: fmtMinShort(m), fullTime: fmtMinFull(m), rate: -1 };
      for (let k = 0; k < COL_KEYS.length; k++) {
        if (COL_KEYS[k] !== "rate") pt[COL_KEYS[k]] = 0;
      }
    }
    out[i] = pt;
  }
  return { series: out, grpIds: nextGrpIds };
}

function mergeSeriesColumnar(col) {
  const res = mergeSeriesColumnarInto(rawSeries1440, col);
  rawSeries1440 = res.series;
  if (res.grpIds !== null) {
    store.dynamicGroupIds = res.grpIds;
  }
  store.seriesRev += 1;
}

export function resetSeriesCache() {
  rawSeries1440 = [];
  siteCache.clear();
}

export function getActiveSeriesSlice() {
  void store.seriesRev;
  if (!rawSeries1440.length) return [];
  const n = Math.min(rawSeries1440.length, store.zoomMins || 1440);
  return rawSeries1440.slice(rawSeries1440.length - n);
}

export function switchSite(nextSite) {
  if (!nextSite || nextSite === store.site) return;
  store.site = nextSite;
  try { localStorage.setItem("aigate-ops-site", nextSite); } catch (e) {}
  store.pollCount = 0;
  const cached = siteCache.get(nextSite);
  if (cached && cached.data && cached.series1440.length === 1440) {
    rawSeries1440 = cached.series1440;
    store.dynamicGroupIds = cached.dynamicGroupIds;
    store.data = cached.data;
    store.seriesRev += 1;
    const isFresh = (Date.now() - cached.fetchedAt) < 45_000;
    refreshStats(false, !isFresh);
    return;
  }
  rawSeries1440 = [];
  store.dynamicGroupIds = [];
  refreshStats(true, true);
}

async function prefetchSiteInBackground(siteId) {
  if (siteCache.has(siteId) || siteId === store.site) return;
  try {
    const queryParams = { site: siteId, tail: 0 };
    if (IS_GUEST_PAGE) queryParams.guest = 1;
    const r = await fetch(buildUrl("/ops/stats", queryParams), { cache: "no-store" });
    if (!r.ok) return;
    const d = await r.json();
    const res = d.series24h ? mergeSeriesColumnarInto([], d.series24h) : { series: [], grpIds: [] };
    siteCache.set(siteId, {
      data: markRaw(d),
      series1440: res.series,
      dynamicGroupIds: res.grpIds || [],
      fetchedAt: Date.now(),
    });
  } catch (_) {}
}

function scheduleSitePrefetch(d) {
  if (hasPrefetchedSites) return;
  hasPrefetchedSites = true;
  const monSites = Array.isArray(d.monitorSites) ? d.monitorSites : [];
  const ids = monSites.length >= 2 ? ["all", ...monSites.map((s) => s.id)] : monSites.map((s) => s.id);
  const others = ids.filter((id) => id && id !== store.site).slice(0, 3);
  if (!others.length) return;
  setTimeout(async () => {
    for (const sid of others) {
      if (document.hidden) break;
      await prefetchSiteInBackground(sid);
    }
  }, 900);
}

let refreshReqSeq = 0;
export async function refreshStats(manual = false, forceFull = false) {
  if (store.refreshing && !manual && !forceFull) return;
  if (activeStatsAbort && (manual || forceFull)) {
    try { activeStatsAbort.abort(); } catch (_) {}
  }
  const ac = typeof AbortController !== "undefined" ? new AbortController() : null;
  activeStatsAbort = ac;
  store.refreshing = true;
  const mySeq = ++refreshReqSeq;
  const reqSite = store.site;
  try {
    const needFull = forceFull || rawSeries1440.length < 1440 || (store.pollCount % 30 === 0);
    store.pollCount += 1;
    const queryParams = { site: reqSite, tail: needFull ? 0 : 6 };
    if (IS_GUEST_PAGE) queryParams.guest = 1;
    const r = await fetch(buildUrl("/ops/stats", queryParams), {
      cache: "no-store",
      signal: ac ? ac.signal : undefined,
    });
    if (r.status === 401 || (IS_GUEST_PAGE && r.status === 404)) {
      location.reload();
      return;
    }
    if (!r.ok) throw new Error("HTTP " + r.status);
    const d = await r.json();
    if (reqSite !== store.site || mySeq < refreshReqSeq) return;
    if (d.buildId) {
      if (store.knownBuildId && d.buildId !== store.knownBuildId) {
        store.knownBuildId = d.buildId;
        toast(t("common.newVersionReloading"));
        setTimeout(() => location.reload(), 1000);
        return;
      }
      store.knownBuildId = d.buildId;
    }
    const rawData = markRaw(d);
    store.data = rawData;
    store.isGuest = IS_GUEST_PAGE || Boolean(d.guestMode);
    if (store.isGuest && (store.page === "routes" || store.page === "events")) {
      store.page = "overview";
    }
    if (d.series24h) mergeSeriesColumnar(d.series24h);
    siteCache.set(reqSite, {
      data: rawData,
      series1440: rawSeries1440,
      dynamicGroupIds: store.dynamicGroupIds,
      fetchedAt: Date.now(),
    });
    const monSites = Array.isArray(d.monitorSites) ? d.monitorSites : [];
    const validIds = monSites.length >= 2 ? ["all", ...monSites.map((s) => s.id)] : monSites.map((s) => s.id);
    if (validIds.length > 0 && !validIds.includes(store.site)) {
      store.site = validIds[0];
    }
    scheduleSitePrefetch(d);
  } catch (e) {
    if (e && e.name === "AbortError") return;
    if (manual) toast(t("common.refreshFailed", { err: e.message }), "danger");
  } finally {
    if (mySeq === refreshReqSeq) store.refreshing = false;
  }
}

export async function loadSettingsCenter(silent = false) {
  try {
    const r = await fetch(buildUrl("/ops/settings"), { cache: "no-store" });
    if (r.status === 401) {
      location.reload();
      return;
    }
    if (!r.ok) throw new Error("HTTP " + r.status);
    const d = await r.json();
    store.settings.loaded = true;
    store.settings.data = d;
    store.settings.draftRoutes = Array.isArray(d.routes) ? JSON.parse(JSON.stringify(d.routes)) : [];
  } catch (err) {
    if (!silent) toast(t("common.loadConfigFailed", { err: err.message }), "danger");
  }
}

export async function fastPolicyPatch(patch, okMsg) {
  if (okMsg) toast(okMsg);
  try {
    const r = await fetch(buildUrl("/ops/settings"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(Object.assign({ section: "policies", fastPatch: true }, patch)),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) throw new Error(d.error || ("HTTP " + r.status));
    if (d.controls) {
      if (store.settings.data) store.settings.data.controls = d.controls;
      if (store.data) store.data = markRaw({ ...store.data, controls: d.controls });
    }
    if (typeof d.backfillImageUsage === "boolean" && store.settings.data?.sources) {
      store.settings.data.sources.backfillImageUsage = d.backfillImageUsage;
    }
    markPersistedNow();
    refreshStats(false, false);
  } catch (err) {
    toast(t("common.saveFailed", { err: err.message }), "danger");
    loadSettingsCenter(true);
  }
}

export async function patchControls(patch, okMsg) {
  if (store.data && store.data.controls) {
    store.data = markRaw({ ...store.data, controls: { ...store.data.controls, ...patch } });
  }
  if (store.settings.data && store.settings.data.controls) Object.assign(store.settings.data.controls, patch);
  if (okMsg) toast(okMsg);
  try {
    const r = await fetch(buildUrl("/ops/config"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(patch),
    });
    if (!r.ok) throw new Error("HTTP " + r.status);
    const d = await r.json().catch(() => ({}));
    if (d && d.controls) {
      if (store.data) store.data = markRaw({ ...store.data, controls: d.controls });
      if (store.settings.data) store.settings.data.controls = d.controls;
    }
    markPersistedNow();
    refreshStats(false, false);
  } catch (err) {
    toast(t("common.saveFailed", { err: err.message }), "danger");
    loadSettingsCenter(true);
  }
}

export async function postSettingsSection(payload, okMsg) {
  try {
    const r = await fetch(buildUrl("/ops/settings"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) throw new Error(d.error || ("HTTP " + r.status));
    store.settings.loaded = true;
    store.settings.data = d;
    store.settings.draftRoutes = Array.isArray(d.routes) ? JSON.parse(JSON.stringify(d.routes)) : [];
    markPersistedNow();
    if (okMsg) toast(okMsg);
    refreshStats(false, false);
    return true;
  } catch (err) {
    toast(t("common.saveFailed", { err: err.message }), "danger");
    return false;
  }
}

export async function postRuleAction(payload, okMsg) {
  try {
    const r = await fetch(buildUrl("/ops/rules"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) throw new Error(d.error || ("HTTP " + r.status));
    store.settings.loaded = true;
    store.settings.data = d;
    store.settings.draftRoutes = Array.isArray(d.routes) ? JSON.parse(JSON.stringify(d.routes)) : [];
    markPersistedNow();
    if (okMsg) toast(okMsg);
    refreshStats(false, false);
    return true;
  } catch (err) {
    toast(t("common.ruleOpFailed", { err: err.message }), "danger");
    return false;
  }
}

export function openRuleEditorModal(ruleObj = null, cloneAsNew = false, onSaved = null, preferredCategory = "") {
  store.settings.editingRule = ruleObj ? JSON.parse(JSON.stringify(ruleObj)) : null;
  store.settings.ruleCloneMode = Boolean(cloneAsNew);
  store.settings.onRuleSavedCallback = onSaved;
  store.settings.preferredRuleCategory = String(preferredCategory || "");
  store.modals.ruleEditor = true;
}

export async function postPoolAction(payload, okMsg) {
  try {
    const r = await fetch(buildUrl("/ops/pools"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) throw new Error(d.error || ("HTTP " + r.status));
    if (d && Array.isArray(d.pools) && store.data) {
      store.data = markRaw({
        ...store.data,
        accountPools: {
          ...(store.data.accountPools || {}),
          globalSummary: d.globalSummary || store.data.accountPools?.globalSummary,
          siteSummary: d.siteSummary || store.data.accountPools?.siteSummary,
          pools: d.pools,
        },
      });
    }
    if (okMsg) toast(okMsg);
    refreshStats(false, false);
    if (store.settings.loaded) loadSettingsCenter(true);
    // Slow overseas upstream probes finish asynchronously in backend: trigger a silent follow-up refresh
    if (payload?.action === "add" || payload?.action === "update" || payload?.action === "toggle") {
      setTimeout(() => {
        if (!document.hidden) refreshStats(false, false);
      }, 2400);
    }
    return true;
  } catch (err) {
    toast(t("common.opFailed", { err: err.message }), "danger");
    return false;
  }
}

export async function toggleRouteSwitch(prefix, patch, okMsg) {
  const cleanPrefix = String(prefix || "").trim();
  if (!cleanPrefix) return false;
  if (Array.isArray(store.settings.draftRoutes)) {
    const r = store.settings.draftRoutes.find((it) => it && it.prefix === cleanPrefix);
    if (r) {
      if (typeof patch.enable_fallback === "boolean") r.enable_fallback = patch.enable_fallback;
      if (typeof patch.size_intercept_enabled === "boolean") r.size_intercept_enabled = patch.size_intercept_enabled;
    }
  }
  if (store.data?.upstreamTelemetry?.windows) {
    const wins = store.data.upstreamTelemetry.windows;
    for (const wk of Object.keys(wins)) {
      const chs = wins[wk]?.channels;
      if (!Array.isArray(chs)) continue;
      const ch = chs.find((c) => c && c.prefix === cleanPrefix);
      if (ch) {
        if (typeof patch.enable_fallback === "boolean") {
          ch.enableFallback = patch.enable_fallback;
          ch.hasFailover = Boolean(ch.hasChain && patch.enable_fallback);
        }
        if (typeof patch.size_intercept_enabled === "boolean") {
          ch.sizeInterceptEnabled = patch.size_intercept_enabled;
        }
      }
    }
    store.data = markRaw({ ...store.data });
  }
  if (okMsg) toast(okMsg);
  try {
    const r = await fetch(buildUrl("/ops/settings"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(Object.assign({ section: "route_toggle", prefix: cleanPrefix }, patch)),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) throw new Error(d.error || ("HTTP " + r.status));
    if (Array.isArray(d.routes)) {
      store.settings.draftRoutes = JSON.parse(JSON.stringify(d.routes));
      if (store.settings.data) store.settings.data.routes = d.routes;
    }
    markPersistedNow();
    refreshStats(false, false);
    return true;
  } catch (err) {
    toast(t("common.saveFailed", { err: err.message }), "danger");
    loadSettingsCenter(true);
    refreshStats(false, false);
    return false;
  }
}

export async function resetCircuitBreaker(prefix = "", model = "") {
  if (store.isGuest) return false;
  try {
    const body = {};
    if (prefix) body.prefix = String(prefix).trim();
    if (model) body.model = String(model).trim();
    const r = await fetch(buildUrl("/ops/circuit-breaker/reset"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) throw new Error(d.error || ("HTTP " + r.status));
    const cleared = Number(d.cleared || 0);
    toast(t("routes.cbResetToast", { n: cleared }));
    refreshStats(false, false);
    return true;
  } catch (err) {
    toast(t("common.saveFailed", { err: err.message }), "danger");
    return false;
  }
}

export function openKeyEditorModal(keyObj = null) {
  store.settings.editingKey = keyObj ? JSON.parse(JSON.stringify(keyObj)) : null;
  store.modals.keyEditor = true;
}

export async function postGatewayKeyAction(payload, okMsg) {
  try {
    const r = await fetch(buildUrl("/ops/keys"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) throw new Error(d.error || ("HTTP " + r.status));
    if (!store.settings.data) {
      store.settings.data = { ok: true };
      store.settings.loaded = true;
    }
    if (Array.isArray(d.gatewayKeys)) {
      store.settings.data.gatewayKeys = d.gatewayKeys;
    }
    if (d.gatewayAuth) {
      store.settings.data.gatewayAuth = d.gatewayAuth;
    }
    if (payload?.action === "delete" && payload.id) {
      delete store.settings.revealedKeys[payload.id];
      delete store.settings.visibleKeyIds[payload.id];
    }
    if (d.issuedKey) {
      const matched = (d.gatewayKeys || []).find((x) => x.id === d.issuedKeyId);
      if (d.issuedKeyId) {
        store.settings.revealedKeys[d.issuedKeyId] = d.issuedKey;
      }
      store.settings.lastIssuedKey = {
        id: d.issuedKeyId || "",
        name: matched ? matched.name : "",
        key: d.issuedKey,
      };
    }
    markPersistedNow();
    if (okMsg) toast(okMsg);
    return true;
  } catch (err) {
    toast(t("common.saveFailed", { err: err.message }), "danger");
    return false;
  }
}

export async function revealGatewayKeySecret(id) {
  if (!id) return "";
  const cached = store.settings.revealedKeys?.[id];
  if (cached) return cached;
  try {
    const r = await fetch(buildUrl("/ops/keys"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ action: "reveal", id }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false || !d.key) throw new Error(d.error || ("HTTP " + r.status));
    store.settings.revealedKeys[id] = d.key;
    return d.key;
  } catch (err) {
    toast(t("common.saveFailed", { err: err.message }), "danger");
    return "";
  }
}

export function openSettingsPage(tab = null) {
  if (store.isGuest) return;
  if (tab === "routes" || tab === "channels" || tab === "nodes" || tab === "pools" || tab === "keys" || tab === "rules") {
    store.modals.settings = false;
    store.page = "routes";
    store.routesSubTab = tab === "nodes" || tab === "pools"
      ? "nodes"
      : (tab === "keys" ? "keys" : (tab === "rules" ? "rules" : "channels"));
    loadSettingsCenter(false);
    return;
  }
  const validTabs = ["policies", "storage", "guard", "sources"];
  if (tab && validTabs.includes(tab)) {
    store.settings.activeTab = tab;
  } else if (!validTabs.includes(store.settings.activeTab)) {
    store.settings.activeTab = "policies";
  }
  store.modals.settings = true;
  loadSettingsCenter(true);
}

export function openSettingsForSiteToken(siteId) {
  openSettingsPage("sources");
  loadSettingsCenter(true).then(() => {
    const sites = store.settings.data?.monitorSites || [];
    const found = sites.find((s) => s.id === siteId);
    if (found) {
      store.settings.editingSite = found;
      store.modals.siteEditor = true;
    }
  });
}
