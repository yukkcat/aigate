<script setup>
import { ref, computed, watch, onMounted, onBeforeUnmount, nextTick } from "vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import { store, getActiveSeriesSlice, openSettingsForSiteToken } from "../state/store";
import { fmtNum, fmtMinShort, fmtMinFull, groupCurveColor } from "../utils/format";
import {
  createEChart,
  connectCharts,
  disconnectCharts,
  computeSharedBucketSpan,
  renderLatencyEChart,
  renderVolumeEChart,
} from "../utils/echartsCharts";
import { onHScrollWheel, measureHScrollMask, scrollActiveChipIntoView } from "../utils/hscroll";
import { t, locale } from "../i18n";

const ovLatEl = ref(null);
const ovVolEl = ref(null);
const filterStripEl = ref(null);
const filterMask = ref({ left: false, right: false });
const hiddenVolBars = ref({});
let latChart = null;
let volChart = null;
let resizeObs = null;
let hasAnimatedOnce = false;

function loadSavedOverviewView() {
  try {
    const saved = window.localStorage.getItem("aigate_overview_view");
    if (saved === "cards" || saved === "table") return saved;
  } catch (_) {}
  return "table";
}
const ovViewMode = ref(loadSavedOverviewView());
const drawerGroupId = ref(null);
const drawerSort = ref("calls");
const barTip = ref(null);
let barTipHideTimer = null;

function showBarTip(bar, ev) {
  if (barTipHideTimer) {
    clearTimeout(barTipHideTimer);
    barTipHideTimer = null;
  }
  const el = ev?.currentTarget;
  if (!el || !bar) return;
  const rect = el.getBoundingClientRect();
  const tipHalfW = 112;
  const rawCenterX = rect.left + rect.width / 2;
  const x = Math.min(window.innerWidth - tipHalfW - 12, Math.max(tipHalfW + 12, rawCenterX));
  const arrowOffset = Math.max(-tipHalfW + 20, Math.min(tipHalfW - 20, rawCenterX - x));
  const placeBottom = rect.top < 130;
  const y = placeBottom ? rect.bottom + 10 : rect.top - 10;
  barTip.value = {
    range: bar.range,
    statusText: bar.statusText,
    pctText: bar.pctText,
    cls: bar.cls,
    hasCounts: bar.hasCounts,
    ok: bar.ok,
    err: bar.err,
    x,
    y,
    arrowOffset,
    placement: placeBottom ? "bottom" : "top",
  };
}

function hideBarTip(immediate = false) {
  if (barTipHideTimer) {
    clearTimeout(barTipHideTimer);
    barTipHideTimer = null;
  }
  if (immediate === true) {
    barTip.value = null;
    return;
  }
  barTipHideTimer = setTimeout(() => {
    barTip.value = null;
    barTipHideTimer = null;
  }, 55);
}

function onScrollHideBarTip() {
  hideBarTip(true);
}

function setOvViewMode(mode) {
  ovViewMode.value = mode === "cards" ? "cards" : "table";
  if (ovViewMode.value !== "cards") drawerGroupId.value = null;
  hideBarTip(true);
  try {
    window.localStorage.setItem("aigate_overview_view", ovViewMode.value);
  } catch (_) {}
}

function openGroupDrawer(id) {
  hideBarTip(true);
  drawerGroupId.value = id;
  drawerSort.value = "calls";
}

function closeGroupDrawer() {
  hideBarTip(true);
  drawerGroupId.value = null;
}

const drawerSortOptions = computed(() => {
  if (store.isGuest) {
    return [
      { value: "calls", label: t("overview.sortDefault") },
      { value: "errors", label: t("overview.sortErrors") },
      { value: "latency", label: t("overview.sortLatency") },
    ];
  }
  return [
    { value: "calls", label: t("overview.sortCalls") },
    { value: "errors", label: t("overview.sortErrors") },
    { value: "latency", label: t("overview.sortLatency") },
  ];
});

function fmtRpmNum(v) {
  const n = Number(v || 0);
  if (!Number.isFinite(n) || n <= 0) return "0";
  if (n >= 100) return Math.round(n).toLocaleString("en-US");
  return n.toFixed(1);
}

const winOptions = computed(() => {
  if (store.isGuest) {
    return [
      { value: "h1", label: t("zoom.h1Full") },
      { value: "h24", label: t("zoom.h24Full") },
    ];
  }
  return [
    { value: "m5", label: t("zoom.m5") },
    { value: "h1", label: t("zoom.h1Full") },
    { value: "h24", label: t("zoom.h24Full") },
    { value: "today", label: t("zoom.today") },
  ];
});

watch(
  () => [store.isGuest, store.routeWin],
  ([guest, rw]) => {
    if (guest && rw !== "h1" && rw !== "h24") {
      store.routeWin = "h24";
    }
  },
  { immediate: true }
);

const allCatalog = computed(() => Array.isArray(store.data?.routeCatalog) ? store.data.routeCatalog : []);
const catalogChips = computed(() => allCatalog.value.map((def, idx) => ({ def, idx })));

function syncFilterMask() {
  filterMask.value = measureHScrollMask(filterStripEl.value);
}

function selectGroupChip(id, ev) {
  store.groupFilter = id;
  scrollActiveChipIntoView(ev);
  nextTick(syncFilterMask);
}

const siteName = computed(() => {
  const monList = Array.isArray(store.data?.monitorSites) ? store.data.monitorSites : [];
  const matched = monList.find((s) => s.id === store.site);
  if (matched && matched.name) return matched.name;
  return store.site === "all" ? t("common.allSites") : store.site;
});

const matchedSite = computed(() => {
  const monList = Array.isArray(store.data?.monitorSites) ? store.data.monitorSites : [];
  return monList.find((s) => s.id === store.site) || null;
});

const kpis = computed(() => {
  const d = store.data;
  if (!d) return null;
  const c = d.concurrency || {};
  const ctrl = d.controls || {};
  const m5 = d.windows?.m5 || { gen: {}, routes: {} };
  const h1 = d.windows?.h1 || { gen: {}, routes: {} };
  const h24 = d.windows?.h24 || d.windows?.today || { gen: {}, routes: {} };
  const td = d.windows?.today || { gen: {}, routes: {} };
  const shortWin = store.isGuest ? h1 : m5;
  const catalog = allCatalog.value;

  const concScale = Math.max(100, c.peakConcurrency || 100);

  const distinctModels = new Set();
  const h24Routes = h24.routes || {};
  catalog.forEach((def) => {
    const rObj = h24Routes[def.id];
    if (rObj && Array.isArray(rObj.models)) {
      rObj.models.forEach((m) => { if (m && m.model) distinctModels.add(m.model); });
    }
  });
  const liveRpm = Number(m5.gen?.rpm || 0);
  const avg24Rpm = Math.max(1, Number(h24.gen?.rpm || 1));

  const use5mRate = Boolean(shortWin.gen?.hasValid || (shortWin.gen?.validTotal || 0) > 0);
  const rateSrc = use5mRate ? (shortWin.gen || {}) : (h24.gen || {});
  const ratePct = Number(rateSrc.validSuccessPct ?? 100);
  const rateHasCalls = Boolean(rateSrc.hasValid || (rateSrc.validTotal || 0) > 0);
  const h24HasRate = Boolean(h24.gen?.hasValid || (h24.gen?.validTotal || 0) > 0);
  const h24RateNum = Number(h24.gen?.validSuccessPct ?? 100);
  const h24RateCls = !h24HasRate ? "" : (h24RateNum >= 95 ? "ok" : (h24RateNum >= 80 ? "warn" : "danger"));

  const latSrc = (shortWin.gen?.avgLatencySec || 0) > 0 ? shortWin.gen : h24.gen;
  const avgLatS = Number(latSrc?.avgLatencySec || 0);
  const maxLatS = Number(latSrc?.maxLatencySec || 0);

  const channels = Array.isArray(d?.upstreamTelemetry?.windows?.h1?.channels)
    ? d.upstreamTelemetry.windows.h1.channels
    : [];
  const hasRouteFb = channels.length > 0 ? channels.some((ch) => ch.hasFailover) : true;
  const fbEffectiveOn = Boolean(ctrl.fallbackEnabled) && hasRouteFb;
  const fbCapVal = typeof ctrl.fallbackConcurrencyLimit === "number" ? Math.max(0, Math.floor(ctrl.fallbackConcurrencyLimit)) : 60;
  const isFbAtCap = fbEffectiveOn && fbCapVal > 0 && (c.activeFallbacks || 0) >= fbCapVal;

  return {
    activeGen: c.activeGen || 0,
    peakConc: c.peakConcurrency || 0,
    activeFb: c.activeFallbacks || 0,
    concBarW: Math.min(100, Math.max(5, Math.round(((c.activeGen || 0) / concScale) * 100))) + "%",
    concDisconnected: Boolean(matchedSite.value && !matchedSite.value.connected),
    concRunning: (c.activeGen || 0) > 0,

    h24Total: h24.gen?.total || 0,
    liveRpm: liveRpm.toFixed(1),
    todayTotal: td.gen?.total || 0,
    groupCount: catalog.length,
    modelCount: distinctModels.size,
    reqBarW: ((h24.gen?.total || 0) > 0 ? Math.min(100, Math.max(8, Math.round((liveRpm / (avg24Rpm * 1.5)) * 100))) : 6) + "%",

    use5mRate,
    rateHasCalls,
    ratePct,
    rateCls: !rateHasCalls ? "" : (ratePct >= 95 ? "ok" : (ratePct >= 80 ? "warn" : "danger")),
    rateBarCls: !rateHasCalls ? "idle" : (ratePct >= 95 ? "" : (ratePct >= 80 ? "warn" : "danger")),
    rateBarW: (!rateHasCalls ? 100 : Math.max(6, ratePct)).toFixed(0) + "%",
    h24HasRate,
    h24RateCls,
    h24RatePct: fmtPctDisplay(h24RateNum, 2),
    guestStatusHeading: !rateHasCalls ? t("status.idle") : (ratePct >= 95 ? t("status.healthy") : (ratePct >= 80 ? t("status.degraded") : t("status.incident"))),
    guestHealthCls: !rateHasCalls ? "ok" : (ratePct >= 95 ? "ok" : (ratePct >= 80 ? "warn" : "danger")),
    m5Ok: m5.gen?.ok2xx || 0,
    m5S400: m5.gen?.s400 || 0,
    m5S451: m5.gen?.s451 || 0,
    m5Err: m5.gen?.errCount || 0,

    avgLatS,
    maxLatS,
    latBarW: (avgLatS > 0 ? Math.min(100, Math.max(10, Math.round((avgLatS / 90) * 100))) : 8) + "%",
    fbEffectiveOn,
    fbBadgeCls: !fbEffectiveOn ? "" : (isFbAtCap ? "warn" : "ok"),
    fbBadgeText: fbEffectiveOn
      ? t("overview.fbInflight", { used: c.activeFallbacks || 0, cap: fbCapVal > 0 ? "/" + fbCapVal : "" })
      : t("nav.fbOff"),
    todayRescued: td.fbRescued || 0,
    h24Shrink: h24.sizeShrink || 0,
    todayOk: td.gen?.ok2xx || 0,
    todayShrink: td.sizeShrink || 0,
    sourceDesc: d.sourceMode === "site_native"
      ? t("overview.sourceNative")
      : (d.sourceMode === "site_hybrid" ? t("overview.sourceHybrid") : t("overview.sourceGateway")),
    serverClock: (d.serverTimeCst || "--") + " CST",
    serverClockShort: (d.serverTimeCst && d.serverTimeCst.length >= 19) ? d.serverTimeCst.slice(11, 19) : (d.serverTimeCst || "--"),
  };
});

const healthExcludeCodes = computed(() => {
  const raw = store.data?.controls?.healthExcludeCodes;
  if (!Array.isArray(raw)) return ["400", "451"];
  return raw.map((c) => String(c || "").trim()).filter((c) => c === "400" || c === "451" || c === "429");
});
const dynamicValidRateTitle = computed(() => {
  const list = healthExcludeCodes.value;
  if (!list.length) return t("overview.validRateTitleAll");
  return t("overview.validRateTitleExcl", { codes: list.join("/") });
});
const barTipErrLabel = computed(() => {
  const list = healthExcludeCodes.value;
  if (list.length === 2 && list.includes("400") && list.includes("451")) return "429 / 5xx";
  if (list.length === 3 && list.includes("400") && list.includes("451") && list.includes("429")) return "5xx";
  return t("overview.barTipErrLabel");
});

function fmtPctDisplay(v, adminDecimals = 1) {
  const num = Number(v);
  if (!Number.isFinite(num)) return "0";
  if (store.isGuest) {
    return Math.abs(num - Math.round(num)) < 0.05 ? String(Math.round(num)) : num.toFixed(1);
  }
  return num.toFixed(adminDecimals);
}

function fmtSecDisplay(v) {
  const num = Number(v);
  if (!Number.isFinite(num) || num <= 0) return "0";
  return store.isGuest ? String(Math.round(num)) : num.toFixed(1);
}

// Server pre-aggregated 24 clock-hour availability strip (admin mode includes per-hour ok/err counts; guest stays strictly percentage-only)
function buildBarsFromPctArray(arr, startMin, countsArr) {
  if (!Array.isArray(arr) || arr.length === 0) return [];
  const out = new Array(arr.length);
  const baseMin = typeof startMin === "number" && startMin > 0 ? startMin : 0;
  const allowCounts = !store.isGuest && Array.isArray(countsArr);
  for (let h = 0; h < arr.length; h++) {
    const v = arr[h];
    const slotMin = baseMin > 0 ? baseMin + h * 60 : 0;
    const tLabel = slotMin > 0
      ? `${fmtMinFull(slotMin)}–${fmtMinShort(slotMin + 60)}`
      : t("status.hourIndex", { n: h + 1 });
    const pair = allowCounts && Array.isArray(countsArr[h]) && countsArr[h].length >= 2 ? countsArr[h] : null;
    const okCnt = pair ? Number(pair[0] || 0) : 0;
    const errCnt = pair ? Number(pair[1] || 0) : 0;
    const hasCounts = Boolean(pair && (okCnt > 0 || errCnt > 0));
    if (typeof v !== "number" || v < 0) {
      out[h] = {
        cls: "idle",
        range: tLabel,
        statusText: t("common.idle"),
        pctText: "—",
        hasCounts: false,
        ok: 0,
        err: 0,
        tip: t("status.hourIdle", { range: tLabel }),
      };
    } else {
      const cls = v >= 95 ? "ok" : (v >= 80 ? "warn" : "danger");
      const statusText = cls === "ok"
        ? t("common.normal")
        : (cls === "warn" ? t("common.minorFluctuation") : t("common.highErrors"));
      const pctStr = fmtPctDisplay(v, 1);
      out[h] = {
        cls,
        range: tLabel,
        statusText,
        pctText: pctStr + "%",
        hasCounts,
        ok: okCnt,
        err: errCnt,
        tip: t("status.hourRate", { range: tLabel, pct: pctStr }),
      };
    }
  }
  return out;
}

const genUptimeBars = computed(() => {
  void locale.value;
  const u = store.data?.uptime24h;
  if (!u || !Array.isArray(u.gen)) return [];
  return buildBarsFromPctArray(u.gen, u.startMin, u.counts?.gen);
});

const chartCtx = computed(() => {
  const catalog = allCatalog.value;
  if (store.groupFilter !== "all") {
    const idx = catalog.findIndex((r) => r.id === store.groupFilter);
    const found = idx >= 0 ? catalog[idx] : null;
    if (found) {
      return {
        title: t("overview.chartSingleLatTitle", { label: found.label }),
        focusGid: found.id,
        specs: [{ key: "g_lat_" + found.id, toggleId: found.id, label: found.label, color: groupCurveColor(idx), fill: true }],
      };
    }
  }
  const specs = [{ key: "latGen", toggleId: "latGen", label: t("overview.chartTotalAvg"), color: "#60a5fa", fill: true }];
  catalog.slice(0, 4).forEach((def, idx) => {
    specs.push({ key: "g_lat_" + def.id, toggleId: def.id, label: def.label, color: groupCurveColor(idx), fill: false });
  });
  return { title: t("overview.chartLatTitle"), focusGid: null, specs };
});

const volSumText = computed(() => {
  const slice = getActiveSeriesSlice();
  let sum = 0;
  for (let i = 0; i < slice.length; i++) sum += slice[i].total || 0;
  return t("common.times", { n: fmtNum(sum) });
});

function ensureCharts() {
  if (ovLatEl.value && !latChart) {
    latChart = createEChart(ovLatEl.value);
    if (resizeObs) resizeObs.observe(ovLatEl.value);
  }
  if (!store.isGuest && ovVolEl.value && !volChart) {
    volChart = createEChart(ovVolEl.value);
    if (resizeObs) resizeObs.observe(ovVolEl.value);
  }
  if (latChart && volChart && !store.isGuest) {
    connectCharts("ov-sync", [latChart, volChart]);
  }
}

function toggleCurve(tid) {
  store.hiddenCurves[tid] = !store.hiddenCurves[tid];
  paintCharts(true);
}

function toggleVolBar(key) {
  hiddenVolBars.value = {
    ...hiddenVolBars.value,
    [key]: !hiddenVolBars.value[key],
  };
  paintCharts(true);
}

function paintCharts(animate = false) {
  ensureCharts();
  const slice = getActiveSeriesSlice();
  const cInfo = chartCtx.value;
  const doAnim = Boolean(animate && slice.length > 0);
  const isLight = store.theme === "light";
  const sharedSpan = !store.isGuest && latChart && volChart
    ? computeSharedBucketSpan(
        slice.length,
        Math.min(
          Math.max(240, (latChart.getWidth() || 600) - 80),
          Math.max(240, (volChart.getWidth() || 600) - 60)
        ),
        false
      )
    : 0;
  if (latChart) {
    renderLatencyEChart(latChart, {
      series: slice,
      specs: cInfo.specs,
      hiddenCurves: store.hiddenCurves,
      dynIds: store.dynamicGroupIds,
      focusGid: cInfo.focusGid,
      allowFullPeak: false,
      isGuest: store.isGuest,
      isLight,
      animate: doAnim,
      forceSpan: sharedSpan,
    });
  }
  if (volChart && !store.isGuest) {
    renderVolumeEChart(volChart, {
      series: slice,
      dynIds: store.dynamicGroupIds,
      hiddenBars: hiddenVolBars.value,
      isGuest: store.isGuest,
      isLight,
      animate: doAnim,
      forceSpan: sharedSpan,
    });
  }
  if (slice.length > 0) hasAnimatedOnce = true;
}

const filteredCatalog = computed(() => {
  const all = allCatalog.value;
  if (store.groupFilter !== "all" && !all.some((r) => r.id === store.groupFilter)) {
    store.groupFilter = "all";
  }
  return store.groupFilter === "all" ? all : all.filter((r) => r.id === store.groupFilter);
});

const currentWindow = computed(() => {
  const d = store.data;
  if (!d || !d.windows) return { gen: {}, routes: {} };
  return d.windows[store.routeWin] || d.windows.h24 || d.windows.m5 || { gen: {}, routes: {} };
});

const gwGroupSet = computed(() => new Set(Array.isArray(store.data?.concurrency?.gatewayGroups) ? store.data.concurrency.gatewayGroups : []));

function hasTrafficFlag(rs) {
  return Boolean(rs && (rs.hasTraffic || (rs.total || 0) > 0));
}

function hasValidFlag(rs) {
  return Boolean(rs && (rs.hasValid || (rs.validTotal || 0) > 0));
}

function onlyClientFilteredFlag(rs) {
  if (!rs) return false;
  if (rs.onlyClientFiltered) return true;
  return (rs.total || 0) > 0 && (rs.validTotal || 0) === 0 && ((rs.s400 || 0) + (rs.s451 || 0)) > 0;
}

function statusMeta(act, rs) {
  if (act === 0 && !hasTrafficFlag(rs)) return { cls: "", text: t("common.idle") };
  if (hasValidFlag(rs) && rs.validSuccessPct < 80) return { cls: "danger", text: t("common.highErrors") };
  if (hasValidFlag(rs) && rs.validSuccessPct < 95) return { cls: "warn", text: t("common.minorFluctuation") };
  return { cls: "ok", text: t("common.normal") };
}

function meterTip(rs) {
  if (store.isGuest) {
    return hasValidFlag(rs) ? `${t("overview.colRateAdmin")}: ${fmtPctDisplay(rs.validSuccessPct, 1)}%` : "";
  }
  if (!rs || !rs.validTotal) return "";
  const rawTotal = rs.total || rs.validTotal;
  const okCnt = rs.ok2xx || 0;
  const s400 = rs.s400 || 0;
  const s451 = rs.s451 || 0;
  const rawPct = rawTotal > 0 ? ((okCnt / rawTotal) * 100) : rs.validSuccessPct;
  const filterNote = (s400 + s451) > 0 ? ` (400x${s400} / 451x${s451})` : "";
  return `${t("overview.colRateAdmin")}: ${rs.validSuccessPct.toFixed(1)}% (${okCnt}/${rs.validTotal}) | Raw: ${rawPct.toFixed(1)}% (${okCnt}/${rawTotal}${filterNote})`;
}

// Single-pass computed rows (eliminates 7x repeated per-group work during Vue renders)
const groupRowsList = computed(() => {
  void locale.value;
  const winObj = currentWindow.value;
  const c = store.data?.concurrency || {};
  const u = store.data?.uptime24h || {};
  const startMin = u.startMin || 0;
  const gwSet = gwGroupSet.value;

  const all = allCatalog.value;
  return filteredCatalog.value.map((def) => {
    const colorIdx = Math.max(0, all.findIndex((x) => x.id === def.id));
    const rs = winObj.routes?.[def.id] || {
      total: 0, rpm: 0, ok2xx: 0, s400: 0, s451: 0, s429: 0, s5xx: 0,
      validTotal: 0, validSuccessPct: 100, avgLatencySec: 0, maxLatencySec: 0, models: [],
    };
    const act = c.byRoute?.[def.id] || 0;
    const pk = c.peakByRoute?.[def.id] || 0;
    const activeModelsMap = c.byRouteModel?.[def.id] || {};
    const rawModels = Array.isArray(rs.models) ? rs.models.slice() : [];
    const seen = new Set(rawModels.map((m) => m.model));
    for (const [am, aCnt] of Object.entries(activeModelsMap)) {
      if (aCnt > 0 && !seen.has(am)) {
        rawModels.unshift({
          model: am, total: 0, rpm: 0, ok2xx: 0, s400: 0, s451: 0, s429: 0, s5xx: 0,
          validTotal: 0, validSuccessPct: 100, avgLatencySec: 0, maxLatencySec: 0,
        });
      }
    }
    const modUptimeMap = u.models?.[def.id] || {};
    const modCountMap = u.counts?.models?.[def.id] || {};
    const modelRows = rawModels.map((mr) => ({
      ...mr,
      uptimeBars: buildBarsFromPctArray(modUptimeMap[mr.model], startMin, modCountMap[mr.model]),
    }));
    const isGwRouted = gwSet.has(def.id) || act > 0 || pk > 0;
    const isExpanded = store.expandedGroups[def.id] !== undefined ? store.expandedGroups[def.id] : store.showModels;
    const concExtra = t("overview.peakShort", { n: fmtNum(pk) });
    return {
      def,
      color: groupCurveColor(colorIdx),
      rs,
      act,
      pk,
      activeModelsMap,
      modelRows,
      isGwRouted,
      isExpanded,
      concExtra,
      uptimeBars: buildBarsFromPctArray(u.routes?.[def.id], startMin, u.counts?.routes?.[def.id]),
    };
  });
});

const drawerRow = computed(() => {
  if (!drawerGroupId.value) return null;
  return groupRowsList.value.find((r) => r.def.id === drawerGroupId.value) || null;
});

const drawerModels = computed(() => {
  const row = drawerRow.value;
  if (!row || !Array.isArray(row.modelRows)) return [];
  const list = row.modelRows.slice();
  const actMap = row.activeModelsMap || {};
  if (drawerSort.value === "errors") {
    list.sort((a, b) => {
      const ae = (a.s429 || 0) + (a.s5xx || 0);
      const be = (b.s429 || 0) + (b.s5xx || 0);
      if (be !== ae) return be - ae;
      const ar = hasValidFlag(a) ? a.validSuccessPct : 101;
      const br = hasValidFlag(b) ? b.validSuccessPct : 101;
      if (ar !== br) return ar - br;
      return (b.total || 0) - (a.total || 0);
    });
  } else if (drawerSort.value === "latency") {
    list.sort((a, b) => {
      const d = (b.avgLatencySec || 0) - (a.avgLatencySec || 0);
      if (d !== 0) return d;
      return (b.maxLatencySec || 0) - (a.maxLatencySec || 0);
    });
  } else {
    list.sort((a, b) => {
      const bt = b.total || 0;
      const at = a.total || 0;
      if (bt !== at) return bt - at;
      return (actMap[b.model] || 0) - (actMap[a.model] || 0);
    });
  }
  return list;
});

watch(
  () => [store.site, store.groupFilter],
  () => {
    if (drawerGroupId.value && !groupRowsList.value.some((r) => r.def.id === drawerGroupId.value)) {
      drawerGroupId.value = null;
    }
  }
);

function onDrawerKeydown(ev) {
  if (ev.key === "Escape" && drawerGroupId.value) {
    ev.preventDefault();
    ev.stopPropagation();
    drawerGroupId.value = null;
  }
}

function toggleGroupRow(id) {
  const cur = store.expandedGroups[id] !== undefined ? store.expandedGroups[id] : store.showModels;
  store.expandedGroups[id] = !cur;
}

function toggleAllModels() {
  store.showModels = !store.showModels;
  store.expandedGroups = {};
}

function jumpToShrinks() {
  store.eventFilter = "shrink";
  store.page = "events";
}

watch(() => store.seriesRev, () => {
  nextTick(() => paintCharts(!hasAnimatedOnce));
});

watch(() => [store.site, store.zoomMins, store.groupFilter], () => {
  nextTick(() => paintCharts(true));
});

watch(() => [store.theme, locale.value], () => {
  nextTick(() => paintCharts(false));
});

watch(() => allCatalog.value.length, () => {
  nextTick(syncFilterMask);
});

function onWinResize() {
  latChart?.resize();
  volChart?.resize();
  syncFilterMask();
}

onMounted(() => {
  if (typeof ResizeObserver !== "undefined") {
    resizeObs = new ResizeObserver(() => {
      latChart?.resize();
      volChart?.resize();
      syncFilterMask();
    });
  }
  nextTick(() => {
    paintCharts(true);
    if (filterStripEl.value && resizeObs) resizeObs.observe(filterStripEl.value);
    syncFilterMask();
  });
  window.addEventListener("resize", onWinResize);
  document.addEventListener("keydown", onDrawerKeydown, true);
  window.addEventListener("scroll", onScrollHideBarTip, { passive: true, capture: true });
});

onBeforeUnmount(() => {
  hideBarTip(true);
  window.removeEventListener("resize", onWinResize);
  document.removeEventListener("keydown", onDrawerKeydown, true);
  window.removeEventListener("scroll", onScrollHideBarTip, { capture: true });
  disconnectCharts("ov-sync");
  if (resizeObs) {
    resizeObs.disconnect();
    resizeObs = null;
  }
  if (latChart) {
    latChart.dispose();
    latChart = null;
  }
  if (volChart) {
    volChart.dispose();
    volChart = null;
  }
});
</script>

<template>
  <section class="section-page" v-if="kpis">
    <!-- Guest Mode: Minimalist Neutral Status Top Bar + 3 Equal KPI Cards -->
    <template v-if="store.isGuest">
      <div class="guest-status-bar">
        <div class="guest-status-lead">
          <span class="guest-beacon" :class="kpis.guestHealthCls"></span>
          <div class="guest-status-copy">
            <h1 class="guest-status-title">{{ store.site === "all" ? kpis.guestStatusHeading : `${siteName} ${kpis.guestStatusHeading}` }}</h1>
            <p class="guest-status-sub">
              {{ t("status.monitoringSub", { groups: kpis.groupCount, models: kpis.modelCount }) }}
            </p>
          </div>
        </div>
        <span class="guest-sync-pill mono">
          <span class="ka-status-dot" :class="kpis.guestHealthCls === 'ok' ? '' : kpis.guestHealthCls"></span>
          <span>{{ t("status.syncedAt", { time: kpis.serverClockShort }) }}</span>
        </span>
      </div>

      <div class="ov-grid guest-3">
        <!-- Card 1: 24H Overall Uptime + Embedded 24-Segment Strip -->
        <div class="ov-card">
          <div class="ov-head">
            <span class="ov-label">{{ t("status.uptime24hTitle") }}</span>
            <span class="ka-badge" :class="kpis.h24RateCls">{{ t("status.uptime24hBadge") }}</span>
          </div>
          <div class="ov-val-row">
            <div class="ov-val mono" :class="kpis.h24RateCls">
              {{ kpis.h24HasRate ? kpis.h24RatePct + "%" : "—" }}
            </div>
          </div>
          <div v-if="genUptimeBars.length" class="uptime-strip is-card-embed" :aria-label="t('status.uptime24hTitle')">
            <span
              v-for="(bar, bIdx) in genUptimeBars"
              :key="'guest_card_u_' + bIdx"
              class="uptime-bar"
              :class="bar.cls"
              @mouseenter="showBarTip(bar, $event)"
              @mouseleave="hideBarTip"
            ></span>
          </div>
          <div v-else class="ov-bar-track"><div class="ov-bar-fill idle" style="width:100%"></div></div>
        </div>

        <!-- Card 2: 1h Effective Success Rate -->
        <div class="ov-card">
          <div class="ov-head">
            <span class="ov-label">{{ t("status.rate1hTitle") }}</span>
            <span class="ka-badge" :class="kpis.rateCls">{{ kpis.use5mRate ? t("status.rate1hBadge") : t("status.rate24hBadge") }}</span>
          </div>
          <div class="ov-val-row">
            <div class="ov-val mono" :class="kpis.rateCls">
              {{ kpis.rateHasCalls ? fmtPctDisplay(kpis.ratePct, 2) + "%" : "—" }}
            </div>
          </div>
          <div class="ov-sub">{{ t("status.rateSub") }}</div>
          <div class="ov-bar-track"><div class="ov-bar-fill" :class="kpis.rateBarCls" :style="{ width: kpis.rateBarW }"></div></div>
        </div>

        <!-- Card 3: Average Latency -->
        <div class="ov-card">
          <div class="ov-head">
            <span class="ov-label">{{ t("status.latencyTitle") }}</span>
            <span class="ka-badge">{{ t("status.latencyBadge") }}</span>
          </div>
          <div class="ov-val-row">
            <div class="ov-val mono">
              {{ kpis.avgLatS > 0 ? fmtSecDisplay(kpis.avgLatS) + "s" : "—" }}
            </div>
          </div>
          <div class="ov-sub">{{ kpis.avgLatS > 0 ? t("status.latencySub") : t("status.idle") }}</div>
          <div class="ov-bar-track"><div class="ov-bar-fill purple" :style="{ width: kpis.latBarW }"></div></div>
        </div>
      </div>
    </template>

    <!-- Admin Mode: 4 KPI Cards -->
    <div v-else class="ov-grid">
      <div class="ov-card">
        <div class="ov-head">
          <span class="ov-label">{{ t("overview.liveConc", { site: siteName }) }}</span>
          <span v-if="kpis.concDisconnected" class="ka-badge warn"><span class="tag-dot"></span>{{ t("overview.needToken") }}</span>
          <span v-else class="ka-badge ok"><span class="tag-dot"></span>{{ kpis.concRunning ? t("overview.running") : t("overview.steady") }}</span>
        </div>
        <div class="ov-val-row">
          <div class="ov-val mono">{{ fmtNum(kpis.activeGen) }}<small>{{ t("overview.gwPeak", { n: fmtNum(kpis.peakConc) }) }}</small></div>
        </div>
        <div class="ov-sub mono">
          {{ t("overview.gwAndFbInflight", { gen: fmtNum(kpis.activeGen), fb: fmtNum(kpis.activeFb) }) }}
        </div>
        <div class="ov-bar-track"><div class="ov-bar-fill info" :style="{ width: kpis.concBarW }"></div></div>
      </div>

      <div class="ov-card">
        <div class="ov-head">
          <span class="ov-label">{{ t("overview.throughputTitle") }}</span>
          <span class="ka-badge mono">{{ t("common.perMin", { n: kpis.liveRpm }) }}</span>
        </div>
        <div class="ov-val-row">
          <div class="ov-val mono">{{ fmtNum(kpis.h24Total) }}<small>{{ t("overview.h24Req") }}</small></div>
        </div>
        <div class="ov-sub mono">{{ t("overview.todayAndActive", { today: fmtNum(kpis.todayTotal), groups: kpis.groupCount, models: kpis.modelCount }) }}</div>
        <div class="ov-bar-track"><div class="ov-bar-fill info" :style="{ width: kpis.reqBarW }"></div></div>
      </div>

      <div class="ov-card">
        <div class="ov-head">
          <span class="ov-label" :title="t('overview.rateFormulaTip')">{{ dynamicValidRateTitle }}</span>
          <span class="ka-badge mono" :class="kpis.rateCls">{{ kpis.use5mRate ? t("zoom.m5") : t("zoom.h24Full") }}</span>
        </div>
        <div class="ov-val-row">
          <div class="ov-val mono">
            {{ kpis.rateHasCalls ? kpis.ratePct.toFixed(2) + "%" : "—" }}
            <small v-if="kpis.h24HasRate">{{ t("overview.h24Rate", { pct: kpis.h24RatePct }) }}</small>
          </div>
        </div>
        <div class="ov-sub mono">{{ t("overview.m5Breakdown", { ok: fmtNum(kpis.m5Ok), s400: fmtNum(kpis.m5S400), s451: fmtNum(kpis.m5S451), err: fmtNum(kpis.m5Err) }) }}</div>
        <div class="ov-bar-track"><div class="ov-bar-fill" :class="kpis.rateBarCls" :style="{ width: kpis.rateBarW }"></div></div>
      </div>

      <div class="ov-card">
        <div class="ov-head">
          <span class="ov-label">{{ t("overview.latencyFbTitle") }}</span>
          <span class="ka-badge" :class="kpis.fbBadgeCls">{{ kpis.fbBadgeText }}</span>
        </div>
        <div class="ov-val-row">
          <div class="ov-val mono">
            {{ kpis.avgLatS > 0 ? kpis.avgLatS.toFixed(1) + "s" : "—" }}
          </div>
        </div>
        <div class="ov-sub mono">
          {{ t("overview.todayRescued", { n: fmtNum(kpis.todayRescued) }) }} /
          <button type="button" class="link-inline-btn" @click="jumpToShrinks">{{ t("overview.shrinkRecords", { n: fmtNum(kpis.h24Shrink) }) }}</button>
        </div>
        <div class="ov-bar-track"><div class="ov-bar-fill purple" :style="{ width: kpis.latBarW }"></div></div>
      </div>
    </div>

    <!-- Dual 24H ECharts Panels (Single full-width latency/success chart in Guest Mode) -->
    <div class="charts-grid" :class="{ 'guest-1': store.isGuest }">
      <div class="st-panel">
        <div class="st-panel-head">
          <div class="st-panel-title"><span>{{ chartCtx.title }}</span></div>
          <div class="st-legend">
            <button
              v-for="sp in chartCtx.specs"
              :key="sp.toggleId || sp.key"
              type="button"
              class="st-leg-item"
              :class="{ 'is-off': store.hiddenCurves[sp.toggleId || sp.key] }"
              @click="toggleCurve(sp.toggleId || sp.key)"
            >
              <span class="st-leg-dot" :style="{ background: sp.color }"></span>
              <span>{{ sp.label }}</span>
            </button>
            <button
              type="button"
              class="st-leg-item"
              :class="{ 'is-off': store.hiddenCurves.__rate__ }"
              @click="toggleCurve('__rate__')"
            >
              <span class="st-leg-dash"></span>
              <span>{{ t("overview.chartSuccessRate") }}</span>
            </button>
          </div>
        </div>
        <div class="st-panel-body">
          <div class="chart-stage" :class="{ 'guest-chart': store.isGuest }">
            <div ref="ovLatEl" class="echart-host"></div>
          </div>
        </div>
      </div>

      <div v-if="!store.isGuest" class="st-panel">
        <div class="st-panel-head">
          <div class="st-panel-title">
            <span>{{ t("overview.chartVolTitle") }}</span>
            <span class="st-panel-sub mono">{{ volSumText }}</span>
          </div>
          <div class="st-legend">
            <button
              type="button"
              class="st-leg-item"
              :class="{ 'is-off': hiddenVolBars.ok }"
              @click="toggleVolBar('ok')"
            >
              <span class="st-leg-bar" :style="{ background: store.theme === 'light' ? '#3b82f6' : '#60a5fa' }"></span>
              <span>{{ t("overview.leg2xx") }}</span>
            </button>
            <button
              type="button"
              class="st-leg-item"
              :class="{ 'is-off': hiddenVolBars.rescued }"
              @click="toggleVolBar('rescued')"
            >
              <span class="st-leg-bar" :style="{ background: store.theme === 'light' ? '#f59e0b' : '#fbbf24' }"></span>
              <span>{{ t("overview.legRescued") }}</span>
            </button>
            <button
              type="button"
              class="st-leg-item"
              :class="{ 'is-off': hiddenVolBars.err }"
              @click="toggleVolBar('err')"
            >
              <span class="st-leg-bar" :style="{ background: store.theme === 'light' ? '#ef4444' : '#f87171' }"></span>
              <span>{{ t("overview.legErr") }}</span>
            </button>
          </div>
        </div>
        <div class="st-panel-body">
          <div class="chart-stage">
            <div ref="ovVolEl" class="echart-host"></div>
          </div>
        </div>
      </div>
    </div>

    <!-- Group Filter Strip (Cross-Browser Smooth Horizontal Scroll) -->
    <div class="dt-toolbar">
      <div class="ka-filter-wrap">
        <div
          ref="filterStripEl"
          class="ka-filter-strip is-hscroll"
          :class="{ 'mask-left': filterMask.left, 'mask-right': filterMask.right }"
          role="tablist"
          @wheel="onHScrollWheel"
          @scroll="syncFilterMask"
        >
          <button
            type="button"
            class="ka-filter-chip"
            :class="{ active: store.groupFilter === 'all' }"
            @click="selectGroupChip('all', $event)"
          >
            <span>{{ t("overview.allGroups") }}</span>
            <span v-if="allCatalog.length" class="chip-cnt mono">{{ allCatalog.length }}</span>
          </button>
          <button
            v-for="item in catalogChips"
            :key="item.def.id"
            type="button"
            class="ka-filter-chip"
            :class="{ active: store.groupFilter === item.def.id }"
            @click="selectGroupChip(item.def.id, $event)"
          >
            <span class="chip-dot" :style="{ background: groupCurveColor(item.idx) }"></span>
            <span>{{ item.def.label }}</span>
          </button>
        </div>
      </div>
      <div class="dt-toolbar-right ov-toolbar-right">
        <div class="up-view-switch ov-view-switch" role="group">
          <span class="up-view-glider" :class="{ 'is-table': ovViewMode === 'table' }" aria-hidden="true"></span>
          <button
            type="button"
            class="up-view-btn"
            :class="{ active: ovViewMode === 'cards' }"
            :title="t('pools.viewCards')"
            :aria-label="t('pools.viewCards')"
            @click="setOvViewMode('cards')"
          >
            <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="3" width="7" height="7" rx="1.5"/><rect x="3" y="14" width="7" height="7" rx="1.5"/><rect x="14" y="14" width="7" height="7" rx="1.5"/></svg>
          </button>
          <button
            type="button"
            class="up-view-btn"
            :class="{ active: ovViewMode === 'table' }"
            :title="t('pools.viewTable')"
            :aria-label="t('pools.viewTable')"
            @click="setOvViewMode('table')"
          >
            <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M8 6h13"/><path d="M8 12h13"/><path d="M8 18h13"/><path d="M3 6h.01"/><path d="M3 12h.01"/><path d="M3 18h.01"/></svg>
          </button>
        </div>
        <button
          v-if="ovViewMode === 'table'"
          type="button"
          class="pill-toggle ov-models-toggle"
          :class="{ active: store.showModels }"
          :title="store.showModels ? t('overview.collapseModels') : t('overview.expandModels')"
          :aria-label="store.showModels ? t('overview.collapseModels') : t('overview.expandModels')"
          @click="toggleAllModels"
        >
          <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m12 2 9 4.5-9 4.5-9-4.5Z"/><path d="m3 12 9 4.5 9-4.5"/><path d="m3 17.5 9 4.5 9-4.5"/></svg>
          <span class="ov-models-toggle-lbl">{{ store.showModels ? t("overview.collapseModels") : t("overview.expandModels") }}</span>
        </button>
        <SegmentedTabs v-model="store.routeWin" :options="winOptions" size="sm" />
      </div>
    </div>

    <!-- Group & Model Section (Card View OR Full-Page Natural Table View) -->
    <div v-if="ovViewMode === 'cards'" class="ov-cards-wrap">
      <!-- All-Groups Summary Strip in Card Mode -->
      <div v-if="store.groupFilter === 'all' && allCatalog.length > 0 && currentWindow.gen" class="ov-summary-strip">
        <div class="ov-sum-head">
          <div class="route-title-line">
            <span class="route-name">{{ t("overview.allGroups") }}</span>
            <span class="ka-badge info">{{ t("overview.summaryBadge") }}</span>
            <span class="ov-sum-sub">{{ t("common.groupsCount", { n: allCatalog.length }) }}</span>
          </div>
          <span class="ka-badge" :class="statusMeta(kpis.activeGen, currentWindow.gen).cls">
            <span class="tag-dot"></span>{{ statusMeta(kpis.activeGen, currentWindow.gen).text }}
          </span>
        </div>
        <div class="ov-sum-metrics mono">
          <div v-if="!store.isGuest" class="ov-sum-kv">
            <span class="ov-sum-lbl">{{ t("overview.colConc") }}</span>
            <strong class="ov-sum-val">{{ fmtNum(kpis.activeGen) }}</strong>
            <span class="ov-sum-meta">{{ t("overview.peakShort", { n: fmtNum(kpis.peakConc) }).replace(/^\s*\/\s*/, "") }}</span>
          </div>
          <div v-if="!store.isGuest" class="ov-sum-kv">
            <span class="ov-sum-lbl">{{ t("overview.colReqs") }}</span>
            <strong class="ov-sum-val">{{ fmtNum(currentWindow.gen.total || 0) }}</strong>
            <span class="ov-sum-meta">{{ t("common.perMin", { n: fmtRpmNum(currentWindow.gen.rpm) }) }}</span>
          </div>
          <div class="ov-sum-kv">
            <span class="ov-sum-lbl">{{ t("overview.colRateGuest") }}</span>
            <strong
              class="ov-sum-val"
              :style="hasValidFlag(currentWindow.gen) ? { color: currentWindow.gen.validSuccessPct >= 95 ? 'var(--st-ok)' : (currentWindow.gen.validSuccessPct >= 80 ? 'var(--st-warn)' : 'var(--st-danger)') } : null"
            >
              {{ hasValidFlag(currentWindow.gen) ? fmtPctDisplay(currentWindow.gen.validSuccessPct, 1) + "%" : "—" }}
            </strong>
            <span v-if="!store.isGuest && hasValidFlag(currentWindow.gen)" class="ov-sum-meta">{{ t("common.times", { n: fmtNum(currentWindow.gen.validTotal) }) }}</span>
          </div>
          <div class="ov-sum-kv">
            <span class="ov-sum-lbl">{{ t("latency.avg") }}</span>
            <strong class="ov-sum-val">{{ hasTrafficFlag(currentWindow.gen) && currentWindow.gen.avgLatencySec > 0 ? currentWindow.gen.avgLatencySec + "s" : "—" }}</strong>
            <span v-if="!store.isGuest && currentWindow.gen.maxLatencySec > currentWindow.gen.avgLatencySec" class="ov-sum-meta">{{ t("common.peak", { v: fmtNum(currentWindow.gen.maxLatencySec) }) }}</span>
          </div>
          <div v-if="!store.isGuest" class="ov-sum-codes">
            <span class="ov-code-pill is-ok" :class="{ 'is-zero': !(currentWindow.gen.ok2xx || 0) }"><em>2xx</em><b>{{ fmtNum(currentWindow.gen.ok2xx || 0) }}</b></span>
            <span class="ov-code-pill is-muted" :class="{ 'is-zero': !(currentWindow.gen.s400 || 0) }"><em>400</em><b>{{ fmtNum(currentWindow.gen.s400 || 0) }}</b></span>
            <span class="ov-code-pill is-soft-warn" :class="{ 'is-zero': !(currentWindow.gen.s451 || 0) }"><em>451</em><b>{{ fmtNum(currentWindow.gen.s451 || 0) }}</b></span>
            <span class="ov-code-pill is-warn" :class="{ 'is-zero': !(currentWindow.gen.s429 || 0) }"><em>429</em><b>{{ fmtNum(currentWindow.gen.s429 || 0) }}</b></span>
            <span class="ov-code-pill is-danger" :class="{ 'is-zero': !(currentWindow.gen.s5xx || 0) }"><em>5xx</em><b>{{ fmtNum(currentWindow.gen.s5xx || 0) }}</b></span>
          </div>
        </div>
      </div>

      <!-- Empty State -->
      <div v-if="groupRowsList.length === 0" class="dt-container" style="padding:38px 20px;text-align:center;color:var(--st-text-3);line-height:1.6">
        <template v-if="!store.isGuest && matchedSite && !matchedSite.connected">
          {{ matchedSite.name }} {{ t("banner.disconnected", { reason: matchedSite.lastError || t("banner.missingToken") }) }}
          <div style="margin-top:10px">
            <button type="button" class="ka-btn sm primary" @click="openSettingsForSiteToken(matchedSite.id)">{{ t("banner.configToken") }}</button>
          </div>
        </template>
        <template v-else>
          {{ store.isGuest ? t("overview.emptyGuest") : t("overview.emptyAdmin") }}
        </template>
      </div>

      <!-- Responsive Group Cards Grid (Fixed Uniform Height; Click Opens Right Slide-Over Drawer) -->
      <div v-else class="ov-grp-grid">
        <article
          v-for="row in groupRowsList"
          :key="'card_' + row.def.id"
          class="ov-grp-card"
          :class="{ clickable: row.modelRows.length > 0, 'is-drawer-active': drawerGroupId === row.def.id }"
          @click="row.modelRows.length > 0 && openGroupDrawer(row.def.id)"
        >
          <div class="ov-grp-head">
            <div class="ov-grp-title-col">
              <div class="route-title-line" :title="row.def.label">
                <span class="st-leg-dot" :style="{ background: row.color }"></span>
                <span class="route-name">{{ row.def.label }}</span>
                <span v-if="row.modelRows.length > 0" class="ka-badge" style="height:19px;padding:0 7px;font-size:10.5px">{{ t("common.modelsCount", { n: row.modelRows.length }) }}</span>
              </div>
              <div v-if="!store.isGuest && store.site === 'all' && row.def.upstream" class="route-sub" :title="row.def.upstream">{{ row.def.upstream }}</div>
            </div>
            <div class="ov-grp-head-right">
              <span v-if="!store.isGuest && row.isGwRouted" class="ka-badge mono" :class="row.act > 0 ? 'info' : ''" style="height:21px;font-size:10.5px">
                {{ fmtNum(row.act) }} {{ t("overview.mobileConc") }}
              </span>
              <span v-else-if="!store.isGuest" class="ka-badge" style="height:21px;font-size:10.5px" :title="t('overview.directTip')">{{ t("common.direct") }}</span>
              <span class="ka-badge" :class="statusMeta(row.act, row.rs).cls">
                <span class="tag-dot"></span>{{ statusMeta(row.act, row.rs).text }}
              </span>
              <span v-if="row.modelRows.length > 0" class="chev ov-card-chev">
                <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6"/></svg>
              </span>
            </div>
          </div>

          <div v-if="row.uptimeBars.length" class="uptime-strip is-mobile" :aria-label="t('overview.colUptime24h')">
            <span
              v-for="(bar, bIdx) in row.uptimeBars"
              :key="'card_u_' + row.def.id + '_' + bIdx"
              class="uptime-bar"
              :class="bar.cls"
              @mouseenter="showBarTip(bar, $event)"
              @mouseleave="hideBarTip"
            ></span>
          </div>

          <div class="ov-grp-kpis mono" :class="{ 'is-2col': store.isGuest }">
            <div class="ov-grp-kpi" :title="meterTip(row.rs)">
              <span class="ov-grp-kpi-l">{{ t("overview.colRateGuest") }}</span>
              <strong
                class="ov-grp-kpi-v"
                :style="hasValidFlag(row.rs) ? { color: row.rs.validSuccessPct >= 95 ? 'var(--st-ok)' : (row.rs.validSuccessPct >= 80 ? 'var(--st-warn)' : 'var(--st-danger)') } : null"
              >
                {{ hasValidFlag(row.rs) ? fmtPctDisplay(row.rs.validSuccessPct, 1) + "%" : "—" }}
              </strong>
              <span v-if="!store.isGuest && hasValidFlag(row.rs)" class="ov-grp-kpi-sub">{{ t("common.times", { n: fmtNum(row.rs.validTotal) }) }}</span>
              <span v-else-if="onlyClientFilteredFlag(row.rs)" class="ov-grp-kpi-sub">
                {{ store.isGuest ? t("overview.onlyClientFilteredGuest") : t("overview.onlyClientFilteredAdmin", { n: fmtNum(row.rs.total) }) }}
              </span>
            </div>
            <div v-if="!store.isGuest" class="ov-grp-kpi">
              <span class="ov-grp-kpi-l">{{ t("overview.mobileReq") }}</span>
              <strong class="ov-grp-kpi-v">{{ fmtNum(row.rs.total) }}</strong>
              <span class="ov-grp-kpi-sub">{{ t("common.perMin", { n: fmtRpmNum(row.rs.rpm) }) }}</span>
            </div>
            <div class="ov-grp-kpi">
              <span class="ov-grp-kpi-l">{{ t("latency.avg") }}</span>
              <strong class="ov-grp-kpi-v">{{ hasTrafficFlag(row.rs) && row.rs.avgLatencySec > 0 ? row.rs.avgLatencySec + "s" : "—" }}</strong>
              <span v-if="!store.isGuest && row.rs.maxLatencySec > row.rs.avgLatencySec" class="ov-grp-kpi-sub">{{ t("common.peak", { v: fmtNum(row.rs.maxLatencySec) }) }}</span>
              <span v-else-if="!store.isGuest && row.isGwRouted && row.pk > 0" class="ov-grp-kpi-sub">{{ row.concExtra.replace(/^\s*\/\s*/, "") }}</span>
            </div>
          </div>

          <div v-if="!store.isGuest" class="ov-code-pills mono">
            <span class="ov-code-pill is-ok" :class="{ 'is-zero': !(row.rs.ok2xx || 0) }"><em>2xx</em><b>{{ fmtNum(row.rs.ok2xx || 0) }}</b></span>
            <span class="ov-code-pill is-muted" :class="{ 'is-zero': !(row.rs.s400 || 0) }"><em>400</em><b>{{ fmtNum(row.rs.s400 || 0) }}</b></span>
            <span class="ov-code-pill is-soft-warn" :class="{ 'is-zero': !(row.rs.s451 || 0) }"><em>451</em><b>{{ fmtNum(row.rs.s451 || 0) }}</b></span>
            <span class="ov-code-pill is-warn" :class="{ 'is-zero': !(row.rs.s429 || 0) }"><em>429</em><b>{{ fmtNum(row.rs.s429 || 0) }}</b></span>
            <span class="ov-code-pill is-danger" :class="{ 'is-zero': !(row.rs.s5xx || 0) }"><em>5xx</em><b>{{ fmtNum(row.rs.s5xx || 0) }}</b></span>
          </div>
        </article>
      </div>

      <!-- Animated Right Slide-Over Drawer for Per-Model Status & Breakdown -->
      <Teleport to="body">
        <Transition name="ov-drawer-slide">
          <div
            v-if="drawerRow"
            class="ov-drawer-backdrop"
            @click.self="closeGroupDrawer"
          >
            <aside
              class="ov-drawer"
              role="dialog"
              aria-modal="true"
              :aria-label="drawerRow.def.label"
            >
              <header class="ov-drawer-head">
                <div class="ov-drawer-title-wrap">
                  <span class="st-leg-dot" :style="{ background: drawerRow.color }"></span>
                  <strong class="ov-drawer-title" :title="drawerRow.def.label">{{ drawerRow.def.label }}</strong>
                  <span class="ka-badge" style="height:20px;padding:0 7px;font-size:10.5px">{{ t("common.modelsCount", { n: drawerRow.modelRows.length }) }}</span>
                  <span class="ka-badge" :class="statusMeta(drawerRow.act, drawerRow.rs).cls">
                    <span class="tag-dot"></span>{{ statusMeta(drawerRow.act, drawerRow.rs).text }}
                  </span>
                </div>
                <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="closeGroupDrawer">
                  <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
                </button>
              </header>

              <div class="ov-drawer-bar">
                <div class="ov-drawer-brief mono">
                  <strong
                    v-if="hasValidFlag(drawerRow.rs)"
                    :style="{ color: drawerRow.rs.validSuccessPct >= 95 ? 'var(--st-ok)' : (drawerRow.rs.validSuccessPct >= 80 ? 'var(--st-warn)' : 'var(--st-danger)') }"
                  >
                    {{ fmtPctDisplay(drawerRow.rs.validSuccessPct, 1) }}%
                  </strong>
                  <span v-if="!store.isGuest">{{ t("common.times", { n: fmtNum(drawerRow.rs.total) }) }}</span>
                  <span v-if="drawerRow.rs.avgLatencySec > 0">{{ drawerRow.rs.avgLatencySec }}s</span>
                </div>
                <div class="ov-drawer-sort">
                  <SegmentedTabs v-model="drawerSort" :options="drawerSortOptions" size="xs" />
                </div>
              </div>

              <div class="ov-drawer-body" @scroll.passive="hideBarTip">
                <div
                  v-for="mr in drawerModels"
                  :key="'dm_' + drawerRow.def.id + '_' + mr.model"
                  class="ov-dm-card"
                >
                  <div class="ov-dm-top">
                    <div class="ov-dm-name-wrap">
                      <span
                        class="ka-status-dot"
                        :class="statusMeta(drawerRow.activeModelsMap[mr.model] || 0, mr).cls === 'ok' ? '' : (statusMeta(drawerRow.activeModelsMap[mr.model] || 0, mr).cls || 'muted')"
                      ></span>
                      <strong class="ov-dm-name mono" :title="mr.model">{{ mr.model }}</strong>
                      <span
                        v-if="!store.isGuest && (drawerRow.activeModelsMap[mr.model] || 0) > 0"
                        class="ka-badge info mono"
                        style="height:19px;padding:0 7px;font-size:10px"
                      >
                        {{ fmtNum(drawerRow.activeModelsMap[mr.model]) }} {{ t("overview.inflightShort") }}
                      </span>
                      <span
                        v-else-if="store.isGuest || (hasValidFlag(mr) && mr.validSuccessPct < 95)"
                        class="ka-badge"
                        :class="statusMeta(0, mr).cls"
                        style="height:19px;padding:0 7px;font-size:10px"
                      >
                        {{ statusMeta(0, mr).text }}
                      </span>
                    </div>
                    <div class="ov-dm-kpis mono" :title="meterTip(mr)">
                      <strong
                        v-if="hasValidFlag(mr)"
                        class="ov-dm-rate"
                        :style="{ color: mr.validSuccessPct >= 95 ? 'var(--st-ok)' : (mr.validSuccessPct >= 80 ? 'var(--st-warn)' : 'var(--st-danger)') }"
                      >
                        {{ fmtPctDisplay(mr.validSuccessPct, 1) }}%
                      </strong>
                      <span v-else class="up-muted">—</span>
                      <span v-if="!store.isGuest" class="ov-dm-num">{{ fmtNum(mr.total) }}</span>
                      <span class="ov-dm-lat">{{ mr.avgLatencySec > 0 ? mr.avgLatencySec + "s" : "—" }}</span>
                    </div>
                  </div>

                  <div v-if="mr.uptimeBars && mr.uptimeBars.length" class="uptime-strip is-drawer-model" :aria-label="mr.model + ' ' + t('overview.colUptime24h')">
                    <span
                      v-for="(bar, bIdx) in mr.uptimeBars"
                      :key="'dm_u_' + drawerRow.def.id + '_' + mr.model + '_' + bIdx"
                      class="uptime-bar"
                      :class="bar.cls"
                      @mouseenter="showBarTip(bar, $event)"
                      @mouseleave="hideBarTip"
                    ></span>
                  </div>
                  <div v-else-if="hasValidFlag(mr)" class="mini-meter-track" style="height:5px">
                    <div
                      class="mini-meter-fill"
                      :class="mr.validSuccessPct >= 95 ? '' : (mr.validSuccessPct >= 80 ? 'warn' : 'danger')"
                      :style="{ width: Math.max(4, mr.validSuccessPct) + '%' }"
                    ></div>
                  </div>

                  <div v-if="!store.isGuest" class="ov-dm-foot mono">
                    <div class="ov-code-pills">
                      <span class="ov-code-pill is-xs is-ok" :class="{ 'is-zero': !(mr.ok2xx || 0) }"><em>2xx</em><b>{{ fmtNum(mr.ok2xx || 0) }}</b></span>
                      <span class="ov-code-pill is-xs is-muted" :class="{ 'is-zero': !(mr.s400 || 0) }"><em>400</em><b>{{ fmtNum(mr.s400 || 0) }}</b></span>
                      <span class="ov-code-pill is-xs is-soft-warn" :class="{ 'is-zero': !(mr.s451 || 0) }"><em>451</em><b>{{ fmtNum(mr.s451 || 0) }}</b></span>
                      <span class="ov-code-pill is-xs is-warn" :class="{ 'is-zero': !(mr.s429 || 0) }"><em>429</em><b>{{ fmtNum(mr.s429 || 0) }}</b></span>
                      <span class="ov-code-pill is-xs is-danger" :class="{ 'is-zero': !(mr.s5xx || 0) }"><em>5xx</em><b>{{ fmtNum(mr.s5xx || 0) }}</b></span>
                    </div>
                    <div class="ov-dm-meta">
                      <span v-if="mr.rpm > 0">{{ t("common.perMin", { n: fmtRpmNum(mr.rpm) }) }}</span>
                      <span v-if="mr.maxLatencySec > mr.avgLatencySec">{{ t("common.peak", { v: fmtNum(mr.maxLatencySec) }) }}</span>
                    </div>
                  </div>
                </div>
              </div>

              <footer class="ov-drawer-foot">
                <SegmentedTabs v-model="store.routeWin" :options="winOptions" size="xs" />
                <button type="button" class="ka-btn sm" @click="closeGroupDrawer">{{ t("common.close") }}</button>
              </footer>
            </aside>
          </div>
        </Transition>
      </Teleport>

      <div class="dt-container" style="overflow:hidden">
        <div class="dt-footer mono" style="border-top:0">
          <span v-if="store.isGuest">{{ t("overview.footerGuestFull") }}</span>
          <span v-else>{{ t("overview.footerAdminFull", { source: kpis.sourceDesc, ok: fmtNum(kpis.todayOk), rescued: fmtNum(kpis.todayRescued), shrink: fmtNum(kpis.todayShrink) }) }}</span>
          <span>{{ kpis.serverClock }}</span>
        </div>
      </div>
    </div>

    <!-- Group & Model Table (Natural Full-Page Scroll, Formatted Numbers & Clean Status Pills) -->
    <div v-else class="dt-container is-ov-table">
      <div class="dt-scroll desktop-table-wrap">
        <table class="dt-table" :class="{ 'is-guest-table': store.isGuest }">
          <thead>
            <tr>
              <th class="dt-col-name" :style="{ width: store.isGuest ? '30%' : '19%' }">{{ store.isGuest ? t("overview.colGroupModelGuest") : t("overview.colGroupModelAdmin") }}</th>
              <th :style="{ width: store.isGuest ? '11%' : '8%' }">{{ t("overview.colStatus") }}</th>
              <th v-if="store.isGuest" style="width:22%">{{ t("overview.colUptime24h") }}</th>
              <th v-if="!store.isGuest" style="width:8%">{{ t("overview.colConc") }}</th>
              <th v-if="!store.isGuest" style="width:10%">{{ t("overview.colReqs") }}</th>
              <th :style="{ width: store.isGuest ? '19%' : '15%' }">{{ store.isGuest ? t("overview.colRateGuest") : dynamicValidRateTitle }}</th>
              <th :style="{ width: store.isGuest ? '18%' : '9%', textAlign: store.isGuest ? 'right' : 'left' }">{{ store.isGuest ? t("overview.colLatencyGuest") : t("overview.colLatency") }}</th>
              <th v-if="!store.isGuest" style="width:31%;text-align:right">{{ t("overview.colCodes") }}</th>
            </tr>
          </thead>
          <tbody>
            <!-- Summary Row -->
            <tr v-if="store.groupFilter === 'all' && allCatalog.length > 0 && currentWindow.gen" class="summary-row">
              <td class="dt-col-name">
                <div class="route-title-line"><span class="route-name">{{ t("overview.allGroups") }}</span><span class="ka-badge info">{{ t("overview.summaryBadge") }}</span></div>
                <div class="route-sub">{{ t("common.groupsCount", { n: allCatalog.length }) }}</div>
              </td>
              <td>
                <span class="ka-badge" :class="statusMeta(kpis.activeGen, currentWindow.gen).cls">
                  <span class="tag-dot"></span>{{ statusMeta(kpis.activeGen, currentWindow.gen).text }}
                </span>
              </td>
              <td v-if="store.isGuest">
                <div class="uptime-strip" :aria-label="t('overview.colUptime24h')">
                  <span
                    v-for="(bar, bIdx) in genUptimeBars"
                    :key="'sum_u_' + bIdx"
                    class="uptime-bar"
                    :class="bar.cls"
                    @mouseenter="showBarTip(bar, $event)"
                    @mouseleave="hideBarTip"
                  ></span>
                </div>
              </td>
              <td v-if="!store.isGuest" class="mono">
                <div class="ov-num-cell">
                  <strong class="ov-num-main">{{ fmtNum(kpis.activeGen) }}</strong>
                  <span class="ov-num-sub">{{ t("overview.peakShort", { n: fmtNum(kpis.peakConc) }).replace(/^\s*\/\s*/, "") }}</span>
                </div>
              </td>
              <td v-if="!store.isGuest" class="mono">
                <div class="ov-num-cell">
                  <strong class="ov-num-main">{{ fmtNum(currentWindow.gen.total || 0) }}</strong>
                  <span class="ov-num-sub">{{ t("common.perMin", { n: fmtRpmNum(currentWindow.gen.rpm) }) }}</span>
                </div>
              </td>
              <td>
                <div v-if="hasValidFlag(currentWindow.gen)" class="mini-meter" :title="meterTip(currentWindow.gen)">
                  <div class="mini-meter-top mono">
                    <span :style="{ color: currentWindow.gen.validSuccessPct >= 95 ? 'var(--st-ok)' : (currentWindow.gen.validSuccessPct >= 80 ? 'var(--st-warn)' : 'var(--st-danger)'), fontWeight: 650 }">
                      {{ fmtPctDisplay(currentWindow.gen.validSuccessPct, 1) }}%
                    </span>
                    <span v-if="!store.isGuest">{{ t("common.times", { n: fmtNum(currentWindow.gen.validTotal) }) }}</span>
                  </div>
                  <div v-if="!store.isGuest && genUptimeBars.length" class="uptime-strip is-admin-mini" :aria-label="t('overview.colUptime24h')">
                    <span v-for="(bar, bIdx) in genUptimeBars" :key="'adm_sum_u_' + bIdx" class="uptime-bar" :class="bar.cls" @mouseenter="showBarTip(bar, $event)" @mouseleave="hideBarTip"></span>
                  </div>
                  <div v-else class="mini-meter-track">
                    <div class="mini-meter-fill" :class="currentWindow.gen.validSuccessPct >= 95 ? '' : (currentWindow.gen.validSuccessPct >= 80 ? 'warn' : 'danger')" :style="{ width: Math.max(4, currentWindow.gen.validSuccessPct) + '%' }"></div>
                  </div>
                </div>
                <span v-else style="color:var(--st-text-3)">—</span>
              </td>
              <td :style="store.isGuest ? { textAlign: 'right' } : null">
                <div v-if="hasTrafficFlag(currentWindow.gen) && currentWindow.gen.avgLatencySec > 0" class="ov-num-cell mono" :style="store.isGuest ? { alignItems: 'flex-end' } : null">
                  <strong class="ov-num-main">{{ currentWindow.gen.avgLatencySec }}s</strong>
                  <span v-if="!store.isGuest && currentWindow.gen.maxLatencySec > currentWindow.gen.avgLatencySec" class="ov-num-sub">{{ t("common.peak", { v: fmtNum(currentWindow.gen.maxLatencySec) }) }}</span>
                </div>
                <span v-else style="color:var(--st-text-3)">—</span>
              </td>
              <td v-if="!store.isGuest">
                <div class="ov-code-pills mono">
                  <span class="ov-code-pill is-ok" :class="{ 'is-zero': !(currentWindow.gen.ok2xx || 0) }"><em>2xx</em><b>{{ fmtNum(currentWindow.gen.ok2xx || 0) }}</b></span>
                  <span class="ov-code-pill is-muted" :class="{ 'is-zero': !(currentWindow.gen.s400 || 0) }"><em>400</em><b>{{ fmtNum(currentWindow.gen.s400 || 0) }}</b></span>
                  <span class="ov-code-pill is-soft-warn" :class="{ 'is-zero': !(currentWindow.gen.s451 || 0) }"><em>451</em><b>{{ fmtNum(currentWindow.gen.s451 || 0) }}</b></span>
                  <span class="ov-code-pill is-warn" :class="{ 'is-zero': !(currentWindow.gen.s429 || 0) }"><em>429</em><b>{{ fmtNum(currentWindow.gen.s429 || 0) }}</b></span>
                  <span class="ov-code-pill is-danger" :class="{ 'is-zero': !(currentWindow.gen.s5xx || 0) }"><em>5xx</em><b>{{ fmtNum(currentWindow.gen.s5xx || 0) }}</b></span>
                </div>
              </td>
            </tr>

            <!-- Empty state -->
            <tr v-if="groupRowsList.length === 0">
              <td :colspan="store.isGuest ? 5 : 7" style="padding:38px 20px;text-align:center;color:var(--st-text-3);white-space:normal;line-height:1.6">
                <template v-if="!store.isGuest && matchedSite && !matchedSite.connected">
                  {{ matchedSite.name }} {{ t("banner.disconnected", { reason: matchedSite.lastError || t("banner.missingToken") }) }}
                  <div style="margin-top:10px">
                    <button type="button" class="ka-btn sm primary" @click="openSettingsForSiteToken(matchedSite.id)">{{ t("banner.configToken") }}</button>
                  </div>
                </template>
                <template v-else>
                  {{ store.isGuest ? t("overview.emptyGuest") : t("overview.emptyAdmin") }}
                </template>
              </td>
            </tr>

            <!-- Group & Model Rows -->
            <template v-for="row in groupRowsList" :key="row.def.id">
              <tr
                class="group-row"
                :class="{ clickable: row.modelRows.length > 0 }"
                @click="row.modelRows.length > 0 && toggleGroupRow(row.def.id)"
              >
                <td class="dt-col-name">
                  <div class="route-title-line" :title="row.def.label">
                    <span v-if="row.modelRows.length > 0" class="chev" :class="{ open: row.isExpanded }">
                      <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6"/></svg>
                    </span>
                    <span class="route-name">{{ row.def.label }}</span>
                    <span v-if="row.modelRows.length > 0" class="ka-badge" style="height:19px;padding:0 7px;font-size:10.5px">{{ t("common.modelsCount", { n: row.modelRows.length }) }}</span>
                  </div>
                  <div v-if="!store.isGuest && store.site === 'all' && row.def.upstream" class="route-sub" :title="row.def.upstream">{{ row.def.upstream }}</div>
                </td>
                <td>
                  <span class="ka-badge" :class="statusMeta(row.act, row.rs).cls">
                    <span class="tag-dot"></span>{{ statusMeta(row.act, row.rs).text }}
                  </span>
                </td>
                <td v-if="store.isGuest">
                  <div class="uptime-strip" :aria-label="t('overview.colUptime24h')">
                    <span
                      v-for="(bar, bIdx) in row.uptimeBars"
                      :key="row.def.id + '_u_' + bIdx"
                      class="uptime-bar"
                      :class="bar.cls"
                      @mouseenter="showBarTip(bar, $event)"
                      @mouseleave="hideBarTip"
                    ></span>
                  </div>
                </td>
                <td v-if="!store.isGuest" class="mono">
                  <div v-if="row.isGwRouted" class="ov-num-cell">
                    <strong class="ov-num-main">{{ fmtNum(row.act) }}</strong>
                    <span class="ov-num-sub">{{ row.concExtra.replace(/^\s*\/\s*/, "") }}</span>
                  </div>
                  <span v-else style="color:var(--st-text-3);font-size:11.5px" :title="t('overview.directTip')">{{ t("common.direct") }}</span>
                </td>
                <td v-if="!store.isGuest" class="mono">
                  <div class="ov-num-cell">
                    <strong class="ov-num-main">{{ fmtNum(row.rs.total) }}</strong>
                    <span class="ov-num-sub">{{ t("common.perMin", { n: fmtRpmNum(row.rs.rpm) }) }}</span>
                  </div>
                </td>
                <td>
                  <div v-if="hasValidFlag(row.rs)" class="mini-meter" :title="meterTip(row.rs)">
                    <div class="mini-meter-top mono">
                      <span :style="{ color: row.rs.validSuccessPct >= 95 ? 'var(--st-ok)' : (row.rs.validSuccessPct >= 80 ? 'var(--st-warn)' : 'var(--st-danger)'), fontWeight: 650 }">
                        {{ fmtPctDisplay(row.rs.validSuccessPct, 1) }}%
                      </span>
                      <span v-if="!store.isGuest">{{ t("common.times", { n: fmtNum(row.rs.validTotal) }) }}</span>
                    </div>
                    <div v-if="!store.isGuest && row.uptimeBars.length" class="uptime-strip is-admin-mini" :aria-label="t('overview.colUptime24h')">
                      <span v-for="(bar, bIdx) in row.uptimeBars" :key="'adm_' + row.def.id + '_' + bIdx" class="uptime-bar" :class="bar.cls" @mouseenter="showBarTip(bar, $event)" @mouseleave="hideBarTip"></span>
                    </div>
                    <div v-else class="mini-meter-track">
                      <div class="mini-meter-fill" :class="row.rs.validSuccessPct >= 95 ? '' : (row.rs.validSuccessPct >= 80 ? 'warn' : 'danger')" :style="{ width: Math.max(4, row.rs.validSuccessPct) + '%' }"></div>
                    </div>
                  </div>
                  <span v-else-if="onlyClientFilteredFlag(row.rs)" class="mono" style="color:var(--st-text-3);font-size:11px">
                    {{ store.isGuest ? t("overview.onlyClientFilteredGuest") : t("overview.onlyClientFilteredAdmin", { n: fmtNum(row.rs.total) }) }}
                  </span>
                  <span v-else style="color:var(--st-text-3)">—</span>
                </td>
                <td :style="store.isGuest ? { textAlign: 'right' } : null">
                  <div v-if="hasTrafficFlag(row.rs) && row.rs.avgLatencySec > 0" class="ov-num-cell mono" :style="store.isGuest ? { alignItems: 'flex-end' } : null">
                    <strong class="ov-num-main">{{ row.rs.avgLatencySec }}s</strong>
                    <span v-if="!store.isGuest && row.rs.maxLatencySec > row.rs.avgLatencySec" class="ov-num-sub">{{ t("common.peak", { v: fmtNum(row.rs.maxLatencySec) }) }}</span>
                  </div>
                  <span v-else style="color:var(--st-text-3)">—</span>
                </td>
                <td v-if="!store.isGuest">
                  <div class="ov-code-pills mono">
                    <span class="ov-code-pill is-ok" :class="{ 'is-zero': !(row.rs.ok2xx || 0) }"><em>2xx</em><b>{{ fmtNum(row.rs.ok2xx || 0) }}</b></span>
                    <span class="ov-code-pill is-muted" :class="{ 'is-zero': !(row.rs.s400 || 0) }"><em>400</em><b>{{ fmtNum(row.rs.s400 || 0) }}</b></span>
                    <span class="ov-code-pill is-soft-warn" :class="{ 'is-zero': !(row.rs.s451 || 0) }"><em>451</em><b>{{ fmtNum(row.rs.s451 || 0) }}</b></span>
                    <span class="ov-code-pill is-warn" :class="{ 'is-zero': !(row.rs.s429 || 0) }"><em>429</em><b>{{ fmtNum(row.rs.s429 || 0) }}</b></span>
                    <span class="ov-code-pill is-danger" :class="{ 'is-zero': !(row.rs.s5xx || 0) }"><em>5xx</em><b>{{ fmtNum(row.rs.s5xx || 0) }}</b></span>
                  </div>
                </td>
              </tr>

              <template v-if="row.modelRows.length > 0 && row.isExpanded">
                <tr v-for="mr in row.modelRows" :key="row.def.id + '_m_' + mr.model" class="model-subrow">
                  <td class="dt-col-name">
                    <span class="model-indent mono" :title="mr.model">
                      <span class="model-branch">└</span>
                      <span class="model-name-txt">{{ mr.model }}</span>
                    </span>
                  </td>
                  <td>
                    <span v-if="!store.isGuest && (row.activeModelsMap[mr.model] || 0) > 0" class="ka-badge info" style="height:19px;font-size:10.5px">{{ t("overview.running") }}</span>
                    <span v-else-if="store.isGuest" class="ka-badge" :class="statusMeta(0, mr).cls" style="height:19px;font-size:10.5px">{{ statusMeta(0, mr).text }}</span>
                    <span v-else style="color:var(--st-text-3);font-size:11px">{{ t("common.model") }}</span>
                  </td>
                  <td v-if="store.isGuest">
                    <div v-if="mr.uptimeBars.length" class="uptime-strip is-subrow" :aria-label="mr.model + ' ' + t('overview.colUptime24h')">
                      <span
                        v-for="(bar, bIdx) in mr.uptimeBars"
                        :key="row.def.id + '_' + mr.model + '_u_' + bIdx"
                        class="uptime-bar"
                        :class="bar.cls"
                        @mouseenter="showBarTip(bar, $event)"
                        @mouseleave="hideBarTip"
                      ></span>
                    </div>
                    <span v-else class="guest-sub-hint">—</span>
                  </td>
                  <td v-if="!store.isGuest" class="mono">
                    <template v-if="(row.activeModelsMap[mr.model] || 0) > 0">
                      <strong>{{ fmtNum(row.activeModelsMap[mr.model]) }}</strong> <span style="color:var(--st-text-3)">{{ t("overview.inflightShort") }}</span>
                    </template>
                    <span v-else style="color:var(--st-text-3)">{{ row.isGwRouted ? "0" : "--" }}</span>
                  </td>
                  <td v-if="!store.isGuest" class="mono">
                    <div class="ov-num-cell is-compact">
                      <span class="ov-num-main">{{ fmtNum(mr.total) }}</span>
                      <span class="ov-num-sub">{{ t("common.perMin", { n: fmtRpmNum(mr.rpm) }) }}</span>
                    </div>
                  </td>
                  <td>
                    <div v-if="hasValidFlag(mr)" class="mini-meter" :title="meterTip(mr)">
                      <div class="mini-meter-top mono">
                        <span :style="{ color: mr.validSuccessPct >= 95 ? 'var(--st-ok)' : (mr.validSuccessPct >= 80 ? 'var(--st-warn)' : 'var(--st-danger)'), fontWeight: 650 }">
                          {{ fmtPctDisplay(mr.validSuccessPct, 1) }}%
                        </span>
                        <span v-if="!store.isGuest">{{ t("common.times", { n: fmtNum(mr.validTotal) }) }}</span>
                      </div>
                      <div v-if="!store.isGuest && mr.uptimeBars.length" class="uptime-strip is-admin-mini" :aria-label="t('overview.colUptime24h')">
                        <span v-for="(bar, bIdx) in mr.uptimeBars" :key="'adm_' + row.def.id + '_' + mr.model + '_' + bIdx" class="uptime-bar" :class="bar.cls" @mouseenter="showBarTip(bar, $event)" @mouseleave="hideBarTip"></span>
                      </div>
                      <div v-else class="mini-meter-track">
                        <div class="mini-meter-fill" :class="mr.validSuccessPct >= 95 ? '' : (mr.validSuccessPct >= 80 ? 'warn' : 'danger')" :style="{ width: Math.max(4, mr.validSuccessPct) + '%' }"></div>
                      </div>
                    </div>
                    <span v-else-if="onlyClientFilteredFlag(mr)" class="mono" style="color:var(--st-text-3);font-size:11px">
                      {{ store.isGuest ? t("overview.onlyClientFilteredGuest") : t("overview.onlyClientFilteredAdmin", { n: fmtNum(mr.total) }) }}
                    </span>
                    <span v-else style="color:var(--st-text-3)">—</span>
                  </td>
                  <td :style="store.isGuest ? { textAlign: 'right' } : null">
                    <div v-if="hasTrafficFlag(mr) && mr.avgLatencySec > 0" class="ov-num-cell is-compact mono" :style="store.isGuest ? { alignItems: 'flex-end' } : null">
                      <span class="ov-num-main">{{ mr.avgLatencySec }}s</span>
                      <span v-if="!store.isGuest && mr.maxLatencySec > mr.avgLatencySec" class="ov-num-sub">{{ t("common.peak", { v: fmtNum(mr.maxLatencySec) }) }}</span>
                    </div>
                    <span v-else style="color:var(--st-text-3)">—</span>
                  </td>
                  <td v-if="!store.isGuest">
                    <div class="ov-code-pills is-sub mono">
                      <span class="ov-code-pill is-xs is-ok" :class="{ 'is-zero': !(mr.ok2xx || 0) }"><em>2xx</em><b>{{ fmtNum(mr.ok2xx || 0) }}</b></span>
                      <span class="ov-code-pill is-xs is-muted" :class="{ 'is-zero': !(mr.s400 || 0) }"><em>400</em><b>{{ fmtNum(mr.s400 || 0) }}</b></span>
                      <span class="ov-code-pill is-xs is-soft-warn" :class="{ 'is-zero': !(mr.s451 || 0) }"><em>451</em><b>{{ fmtNum(mr.s451 || 0) }}</b></span>
                      <span class="ov-code-pill is-xs is-warn" :class="{ 'is-zero': !(mr.s429 || 0) }"><em>429</em><b>{{ fmtNum(mr.s429 || 0) }}</b></span>
                      <span class="ov-code-pill is-xs is-danger" :class="{ 'is-zero': !(mr.s5xx || 0) }"><em>5xx</em><b>{{ fmtNum(mr.s5xx || 0) }}</b></span>
                    </div>
                  </td>
                </tr>
              </template>
            </template>
          </tbody>
        </table>
      </div>

      <!-- Mobile Responsive Cards -->
      <div class="m-route-list">
        <div v-if="groupRowsList.length === 0" style="padding:32px 16px;text-align:center;color:var(--st-text-3);line-height:1.6">
          <template v-if="!store.isGuest && matchedSite && !matchedSite.connected">
            {{ matchedSite.name }} {{ t("banner.disconnected", { reason: matchedSite.lastError || t("banner.missingToken") }) }}
            <div style="margin-top:10px">
              <button type="button" class="ka-btn sm primary" @click="openSettingsForSiteToken(matchedSite.id)">{{ t("banner.configToken") }}</button>
            </div>
          </template>
          <template v-else>
            {{ store.isGuest ? t("overview.emptyGuest") : t("overview.emptyAdmin") }}
          </template>
        </div>
        <div v-for="row in groupRowsList" :key="'mob_' + row.def.id" class="m-route-card">
          <div class="m-route-top" :style="{ cursor: row.modelRows.length ? 'pointer' : 'default' }" @click="row.modelRows.length && toggleGroupRow(row.def.id)">
            <span class="route-title-line" style="flex:1;min-width:0">
              <span v-if="row.modelRows.length" class="chev" :class="{ open: row.isExpanded }">
                <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6"/></svg>
              </span>
              <span class="route-name">{{ row.def.label }}</span>
              <span v-if="row.modelRows.length" class="ka-badge" style="height:19px;padding:0 7px;font-size:10.5px">{{ t("common.modelsCount", { n: row.modelRows.length }) }}</span>
            </span>
            <span class="ka-badge" :class="statusMeta(row.act, row.rs).cls">
              <span class="tag-dot"></span>{{ statusMeta(row.act, row.rs).text }}
            </span>
          </div>
          <div v-if="row.uptimeBars.length" class="uptime-strip is-mobile" :aria-label="t('overview.colUptime24h')">
            <span
              v-for="(bar, bIdx) in row.uptimeBars"
              :key="'mob_u_' + row.def.id + '_' + bIdx"
              class="uptime-bar"
              :class="bar.cls"
              :title="bar.tip"
            ></span>
          </div>
          <div class="m-route-grid mono" :style="store.isGuest ? { gridTemplateColumns: 'repeat(2,minmax(0,1fr))' } : null">
            <div v-if="!store.isGuest"><div class="m-kv-l">{{ t("overview.mobileConc") }}</div><div class="m-kv-v">{{ row.isGwRouted ? fmtNum(row.act) : t("common.direct") }}</div></div>
            <div>
              <div class="m-kv-l">{{ t("overview.colRateGuest") }}</div>
              <div
                class="m-kv-v"
                :style="hasValidFlag(row.rs) ? { color: row.rs.validSuccessPct >= 95 ? 'var(--st-ok)' : (row.rs.validSuccessPct >= 80 ? 'var(--st-warn)' : 'var(--st-danger)') } : null"
              >
                {{ hasValidFlag(row.rs) ? fmtPctDisplay(row.rs.validSuccessPct, 1) + "%" : "—" }}
              </div>
            </div>
            <div><div class="m-kv-l">{{ t("latency.avg") }}</div><div class="m-kv-v">{{ row.rs.avgLatencySec > 0 ? row.rs.avgLatencySec + "s" : "—" }}</div></div>
            <div v-if="!store.isGuest"><div class="m-kv-l">{{ t("overview.mobileReq") }}</div><div class="m-kv-v">{{ fmtNum(row.rs.total) }} <span class="up-muted">({{ fmtRpmNum(row.rs.rpm) }})</span></div></div>
          </div>
          <div v-if="row.modelRows.length && row.isExpanded" class="m-models-box mono">
            <div v-for="mr in row.modelRows" :key="mr.model" class="m-model-item-wrap">
              <div class="m-model-item">
                <span class="m-model-name" :title="mr.model">{{ mr.model }}</span>
                <span v-if="store.isGuest" style="flex-shrink:0;color:var(--st-text-2)">{{ hasValidFlag(mr) ? fmtPctDisplay(mr.validSuccessPct, 1) + "%" : "—" }} | {{ mr.avgLatencySec > 0 ? mr.avgLatencySec + "s" : "—" }}</span>
                <span v-else style="flex-shrink:0;color:var(--st-text-2)">{{ t("common.times", { n: fmtNum(mr.total) }) }} | {{ mr.validTotal > 0 ? mr.validSuccessPct.toFixed(1) + "%" : "—" }} | {{ mr.avgLatencySec > 0 ? mr.avgLatencySec + "s" : "—" }}</span>
              </div>
              <div v-if="mr.uptimeBars.length" class="uptime-strip is-mobile-mini">
                <span v-for="(bar, bIdx) in mr.uptimeBars" :key="'mob_m_' + row.def.id + '_' + mr.model + '_' + bIdx" class="uptime-bar" :class="bar.cls" :title="bar.tip"></span>
              </div>
            </div>
          </div>
          <div v-if="!store.isGuest" class="ov-code-pills mono">
            <span class="ov-code-pill is-xs is-ok" :class="{ 'is-zero': !(row.rs.ok2xx || 0) }"><em>2xx</em><b>{{ fmtNum(row.rs.ok2xx || 0) }}</b></span>
            <span class="ov-code-pill is-xs is-muted" :class="{ 'is-zero': !(row.rs.s400 || 0) }"><em>400</em><b>{{ fmtNum(row.rs.s400 || 0) }}</b></span>
            <span class="ov-code-pill is-xs is-soft-warn" :class="{ 'is-zero': !(row.rs.s451 || 0) }"><em>451</em><b>{{ fmtNum(row.rs.s451 || 0) }}</b></span>
            <span class="ov-code-pill is-xs is-warn" :class="{ 'is-zero': !(row.rs.s429 || 0) }"><em>429</em><b>{{ fmtNum(row.rs.s429 || 0) }}</b></span>
            <span class="ov-code-pill is-xs is-danger" :class="{ 'is-zero': !(row.rs.s5xx || 0) }"><em>5xx</em><b>{{ fmtNum(row.rs.s5xx || 0) }}</b></span>
          </div>
        </div>
      </div>

      <div class="dt-footer mono">
        <span v-if="store.isGuest">{{ t("overview.footerGuestFull") }}</span>
        <span v-else>{{ t("overview.footerAdminFull", { source: kpis.sourceDesc, ok: fmtNum(kpis.todayOk), rescued: fmtNum(kpis.todayRescued), shrink: fmtNum(kpis.todayShrink) }) }}</span>
        <span>{{ kpis.serverClock }}</span>
      </div>
    </div>

    <Teleport to="body">
      <div
        v-if="barTip"
        class="uptime-float-tip mono"
        :class="{ 'is-bottom': barTip.placement === 'bottom' }"
        :style="{ left: barTip.x + 'px', top: barTip.y + 'px', '--arrow-x': barTip.arrowOffset + 'px' }"
      >
        <div class="uptime-float-head">
          <span class="uptime-float-range">{{ barTip.range }}</span>
          <span class="uptime-float-status" :class="barTip.cls">
            <span class="uptime-float-dot"></span>{{ barTip.statusText }}
          </span>
        </div>
        <div class="uptime-float-rows">
          <div class="uptime-float-row">
            <span class="uptime-float-lbl">{{ t("overview.colRateGuest") }}</span>
            <strong class="uptime-float-metric" :class="barTip.cls">{{ barTip.pctText }}</strong>
          </div>
          <template v-if="barTip.hasCounts">
            <div class="uptime-float-row">
              <span class="uptime-float-lbl"><i class="uptime-float-bullet is-ok"></i>2xx</span>
              <strong class="uptime-float-num">{{ fmtNum(barTip.ok) }}</strong>
            </div>
            <div class="uptime-float-row">
              <span class="uptime-float-lbl"><i class="uptime-float-bullet" :class="barTip.err > 0 ? 'is-err' : 'is-zero'"></i>{{ barTipErrLabel }}</span>
              <strong class="uptime-float-num" :class="{ 'is-err': barTip.err > 0, 'is-zero': barTip.err === 0 }">{{ fmtNum(barTip.err) }}</strong>
            </div>
          </template>
        </div>
      </div>
    </Teleport>
  </section>
</template>
