<script setup>
import { ref, computed, watch, onMounted, onBeforeUnmount, nextTick } from "vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import { store, getActiveSeriesSlice, openSettingsForSiteToken } from "../state/store";
import { fmtNum, fmtMinShort, groupCurveColor } from "../utils/format";
import { createEChart, renderLatencyEChart, renderVolumeEChart } from "../utils/echartsCharts";
import { onHScrollWheel, measureHScrollMask, scrollActiveChipIntoView } from "../utils/hscroll";
import { t, locale } from "../i18n";

const ovLatEl = ref(null);
const ovVolEl = ref(null);
const filterStripEl = ref(null);
const filterMask = ref({ left: false, right: false });
let latChart = null;
let volChart = null;
let resizeObs = null;
let hasAnimatedOnce = false;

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

// Server pre-aggregated 24-segment hourly availability strip (zero call counts, works for gen, groups & individual models)
function buildBarsFromPctArray(arr, startMin) {
  if (!Array.isArray(arr) || arr.length === 0) return [];
  const out = new Array(arr.length);
  const baseMin = typeof startMin === "number" && startMin > 0 ? startMin : 0;
  for (let h = 0; h < arr.length; h++) {
    const v = arr[h];
    const tLabel = baseMin > 0
      ? `${fmtMinShort(baseMin + h * 60)} - ${fmtMinShort(baseMin + h * 60 + 59)}`
      : t("status.hourIndex", { n: h + 1 });
    if (typeof v !== "number" || v < 0) {
      out[h] = { cls: "idle", tip: t("status.hourIdle", { range: tLabel }) };
    } else {
      const cls = v >= 95 ? "ok" : (v >= 80 ? "warn" : "danger");
      out[h] = { cls, tip: t("status.hourRate", { range: tLabel, pct: fmtPctDisplay(v, 1) }) };
    }
  }
  return out;
}

const genUptimeBars = computed(() => {
  void locale.value;
  const u = store.data?.uptime24h;
  if (!u || !Array.isArray(u.gen)) return [];
  return buildBarsFromPctArray(u.gen, u.startMin);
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
}

function toggleCurve(tid) {
  store.hiddenCurves[tid] = !store.hiddenCurves[tid];
  paintCharts(true);
}

function paintCharts(animate = false) {
  ensureCharts();
  const slice = getActiveSeriesSlice();
  const cInfo = chartCtx.value;
  const doAnim = Boolean(animate && slice.length > 0);
  const isLight = store.theme === "light";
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
    });
  }
  if (volChart && !store.isGuest) {
    renderVolumeEChart(volChart, {
      series: slice,
      dynIds: store.dynamicGroupIds,
      isLight,
      animate: doAnim,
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

  return filteredCatalog.value.map((def) => {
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
    const modelRows = rawModels.map((mr) => ({
      ...mr,
      uptimeBars: buildBarsFromPctArray(modUptimeMap[mr.model], startMin),
    }));
    const isGwRouted = gwSet.has(def.id) || act > 0 || pk > 0;
    const isExpanded = store.expandedGroups[def.id] !== undefined ? store.expandedGroups[def.id] : store.showModels;
    const concExtra = t("overview.peakShort", { n: pk });
    return {
      def,
      rs,
      act,
      pk,
      activeModelsMap,
      modelRows,
      isGwRouted,
      isExpanded,
      concExtra,
      uptimeBars: buildBarsFromPctArray(u.routes?.[def.id], startMin),
    };
  });
});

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
});

onBeforeUnmount(() => {
  window.removeEventListener("resize", onWinResize);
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
              :title="bar.tip"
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
          <span class="ov-label" :title="t('overview.rateFormulaTip')">{{ t("overview.validRateTitle") }}</span>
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
            <span class="st-leg-item"><span class="st-leg-bar" style="background:#60a5fa"></span>{{ t("overview.leg2xx") }}</span>
            <span class="st-leg-item"><span class="st-leg-bar" style="background:#fbbf24"></span>{{ t("overview.legRescued") }}</span>
            <span class="st-leg-item"><span class="st-leg-bar" style="background:#f87171"></span>{{ t("overview.legErr") }}</span>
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
        <button
          type="button"
          class="pill-toggle ov-models-toggle"
          :class="{ active: store.showModels }"
          :title="store.showModels ? t('overview.collapseModels') : t('overview.expandModels')"
          :aria-label="store.showModels ? t('overview.collapseModels') : t('overview.expandModels')"
          @click="toggleAllModels"
        >
          <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M8 6h13"/><path d="M8 12h13"/><path d="M8 18h13"/><path d="M3 6h.01"/><path d="M3 12h.01"/><path d="M3 18h.01"/></svg>
          <span class="ov-models-toggle-lbl">{{ store.showModels ? t("overview.collapseModels") : t("overview.expandModels") }}</span>
        </button>
        <SegmentedTabs v-model="store.routeWin" :options="winOptions" size="sm" />
      </div>
    </div>

    <!-- Group & Model Table -->
    <div class="dt-container is-ov-table">
      <div class="dt-scroll desktop-table-wrap">
        <table class="dt-table" :class="{ 'is-guest-table': store.isGuest }">
          <thead>
            <tr>
              <th class="dt-col-name" :style="{ width: store.isGuest ? '30%' : '214px' }">{{ store.isGuest ? t("overview.colGroupModelGuest") : t("overview.colGroupModelAdmin") }}</th>
              <th :style="{ width: store.isGuest ? '11%' : '92px' }">{{ t("overview.colStatus") }}</th>
              <th v-if="store.isGuest" style="width:22%">{{ t("overview.colUptime24h") }}</th>
              <th v-if="!store.isGuest" style="width:104px">{{ t("overview.colConc") }}</th>
              <th v-if="!store.isGuest" style="width:120px">{{ t("overview.colReqs") }}</th>
              <th :style="{ width: store.isGuest ? '19%' : '146px' }">{{ store.isGuest ? t("overview.colRateGuest") : t("overview.colRateAdmin") }}</th>
              <th :style="{ width: store.isGuest ? '18%' : '124px', textAlign: store.isGuest ? 'right' : 'left' }">{{ store.isGuest ? t("overview.colLatencyGuest") : t("overview.colLatency") }}</th>
              <th v-if="!store.isGuest">{{ t("overview.colCodes") }}</th>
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
                    :title="bar.tip"
                  ></span>
                </div>
              </td>
              <td v-if="!store.isGuest" class="mono">
                <strong style="font-size:13px">{{ kpis.activeGen }}</strong>
                <span style="color:var(--st-text-3)">
                  {{ " " + t("overview.peakShort", { n: kpis.peakConc }) }}
                </span>
              </td>
              <td v-if="!store.isGuest" class="mono"><strong>{{ currentWindow.gen.total || 0 }}</strong> <span style="color:var(--st-text-3)">({{ t("common.perMin", { n: currentWindow.gen.rpm || 0 }) }})</span></td>
              <td>
                <div v-if="hasValidFlag(currentWindow.gen)" class="mini-meter" :title="meterTip(currentWindow.gen)">
                  <div class="mini-meter-top mono">
                    <span :style="{ color: currentWindow.gen.validSuccessPct >= 95 ? 'var(--st-ok)' : (currentWindow.gen.validSuccessPct >= 80 ? 'var(--st-warn)' : 'var(--st-danger)'), fontWeight: 650 }">
                      {{ fmtPctDisplay(currentWindow.gen.validSuccessPct, 1) }}%
                    </span>
                    <span v-if="!store.isGuest">{{ t("common.times", { n: currentWindow.gen.validTotal }) }}</span>
                  </div>
                  <div v-if="!store.isGuest && genUptimeBars.length" class="uptime-strip is-admin-mini" :aria-label="t('overview.colUptime24h')">
                    <span v-for="(bar, bIdx) in genUptimeBars" :key="'adm_sum_u_' + bIdx" class="uptime-bar" :class="bar.cls" :title="bar.tip"></span>
                  </div>
                  <div v-else class="mini-meter-track">
                    <div class="mini-meter-fill" :class="currentWindow.gen.validSuccessPct >= 95 ? '' : (currentWindow.gen.validSuccessPct >= 80 ? 'warn' : 'danger')" :style="{ width: Math.max(4, currentWindow.gen.validSuccessPct) + '%' }"></div>
                  </div>
                </div>
                <span v-else style="color:var(--st-text-3)">—</span>
              </td>
              <td :style="store.isGuest ? { textAlign: 'right' } : null">
                <span v-if="hasTrafficFlag(currentWindow.gen) && currentWindow.gen.avgLatencySec > 0" class="ka-badge mono">
                  {{ currentWindow.gen.avgLatencySec }}s{{ !store.isGuest && currentWindow.gen.maxLatencySec > currentWindow.gen.avgLatencySec ? ` / ${t("common.peak", { v: currentWindow.gen.maxLatencySec })}` : "" }}
                </span>
                <span v-else style="color:var(--st-text-3)">—</span>
              </td>
              <td v-if="!store.isGuest" class="mono" style="font-size:11px">
                <span style="color:var(--st-ok)">2xx {{ currentWindow.gen.ok2xx || 0 }}</span>
                <span style="color:var(--st-text-3)"> / 400 {{ currentWindow.gen.s400 || 0 }}</span>
                <span style="color:var(--st-text-3)"> / 451 {{ currentWindow.gen.s451 || 0 }}</span>
                <span :style="{ color: (currentWindow.gen.s429 || 0) > 0 ? 'var(--st-warn)' : 'var(--st-text-3)' }"> / 429 {{ currentWindow.gen.s429 || 0 }}</span>
                <span :style="{ color: (currentWindow.gen.s5xx || 0) > 0 ? 'var(--st-danger)' : 'var(--st-text-3)' }"> / 5xx {{ currentWindow.gen.s5xx || 0 }}</span>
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
                      :title="bar.tip"
                    ></span>
                  </div>
                </td>
                <td v-if="!store.isGuest" class="mono">
                  <template v-if="row.isGwRouted">
                    <strong style="font-size:13px">{{ row.act }}</strong> <span style="color:var(--st-text-3)">{{ row.concExtra }}</span>
                  </template>
                  <span v-else style="color:var(--st-text-3);font-size:11.5px" :title="t('overview.directTip')">{{ t("common.direct") }}</span>
                </td>
                <td v-if="!store.isGuest" class="mono"><strong>{{ row.rs.total }}</strong> <span style="color:var(--st-text-3)">({{ t("common.perMin", { n: row.rs.rpm }) }})</span></td>
                <td>
                  <div v-if="hasValidFlag(row.rs)" class="mini-meter" :title="meterTip(row.rs)">
                    <div class="mini-meter-top mono">
                      <span :style="{ color: row.rs.validSuccessPct >= 95 ? 'var(--st-ok)' : (row.rs.validSuccessPct >= 80 ? 'var(--st-warn)' : 'var(--st-danger)'), fontWeight: 650 }">
                        {{ fmtPctDisplay(row.rs.validSuccessPct, 1) }}%
                      </span>
                      <span v-if="!store.isGuest">{{ t("common.times", { n: row.rs.validTotal }) }}</span>
                    </div>
                    <div v-if="!store.isGuest && row.uptimeBars.length" class="uptime-strip is-admin-mini" :aria-label="t('overview.colUptime24h')">
                      <span v-for="(bar, bIdx) in row.uptimeBars" :key="'adm_' + row.def.id + '_' + bIdx" class="uptime-bar" :class="bar.cls" :title="bar.tip"></span>
                    </div>
                    <div v-else class="mini-meter-track">
                      <div class="mini-meter-fill" :class="row.rs.validSuccessPct >= 95 ? '' : (row.rs.validSuccessPct >= 80 ? 'warn' : 'danger')" :style="{ width: Math.max(4, row.rs.validSuccessPct) + '%' }"></div>
                    </div>
                  </div>
                  <span v-else-if="onlyClientFilteredFlag(row.rs)" class="mono" style="color:var(--st-text-3);font-size:11px">
                    {{ store.isGuest ? t("overview.onlyClientFilteredGuest") : t("overview.onlyClientFilteredAdmin", { n: row.rs.total }) }}
                  </span>
                  <span v-else style="color:var(--st-text-3)">—</span>
                </td>
                <td :style="store.isGuest ? { textAlign: 'right' } : null">
                  <span v-if="hasTrafficFlag(row.rs) && row.rs.avgLatencySec > 0" class="ka-badge mono">
                    {{ row.rs.avgLatencySec }}s{{ !store.isGuest && row.rs.maxLatencySec > row.rs.avgLatencySec ? ` / ${t("common.peak", { v: row.rs.maxLatencySec })}` : "" }}
                  </span>
                  <span v-else style="color:var(--st-text-3)">—</span>
                </td>
                <td v-if="!store.isGuest" class="mono" style="font-size:11px">
                  <span style="color:var(--st-ok)">2xx {{ row.rs.ok2xx }}</span>
                  <span style="color:var(--st-text-3)"> / 400 {{ row.rs.s400 || 0 }}</span>
                  <span style="color:var(--st-text-3)"> / 451 {{ row.rs.s451 }}</span>
                  <span :style="{ color: row.rs.s429 > 0 ? 'var(--st-warn)' : 'var(--st-text-3)' }"> / 429 {{ row.rs.s429 }}</span>
                  <span :style="{ color: row.rs.s5xx > 0 ? 'var(--st-danger)' : 'var(--st-text-3)' }"> / 5xx {{ row.rs.s5xx }}</span>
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
                        :title="bar.tip"
                      ></span>
                    </div>
                    <span v-else class="guest-sub-hint">—</span>
                  </td>
                  <td v-if="!store.isGuest" class="mono">
                    <template v-if="(row.activeModelsMap[mr.model] || 0) > 0">
                      <strong>{{ row.activeModelsMap[mr.model] }}</strong> {{ t("overview.inflightShort") }}
                    </template>
                    <span v-else style="color:var(--st-text-3)">{{ row.isGwRouted ? "0" : "--" }}</span>
                  </td>
                  <td v-if="!store.isGuest" class="mono">{{ mr.total }} <span style="color:var(--st-text-3)">({{ t("common.perMin", { n: mr.rpm }) }})</span></td>
                  <td>
                    <div v-if="hasValidFlag(mr)" class="mini-meter" :title="meterTip(mr)">
                      <div class="mini-meter-top mono">
                        <span :style="{ color: mr.validSuccessPct >= 95 ? 'var(--st-ok)' : (mr.validSuccessPct >= 80 ? 'var(--st-warn)' : 'var(--st-danger)'), fontWeight: 650 }">
                          {{ fmtPctDisplay(mr.validSuccessPct, 1) }}%
                        </span>
                        <span v-if="!store.isGuest">{{ t("common.times", { n: mr.validTotal }) }}</span>
                      </div>
                      <div v-if="!store.isGuest && mr.uptimeBars.length" class="uptime-strip is-admin-mini" :aria-label="t('overview.colUptime24h')">
                        <span v-for="(bar, bIdx) in mr.uptimeBars" :key="'adm_' + row.def.id + '_' + mr.model + '_' + bIdx" class="uptime-bar" :class="bar.cls" :title="bar.tip"></span>
                      </div>
                      <div v-else class="mini-meter-track">
                        <div class="mini-meter-fill" :class="mr.validSuccessPct >= 95 ? '' : (mr.validSuccessPct >= 80 ? 'warn' : 'danger')" :style="{ width: Math.max(4, mr.validSuccessPct) + '%' }"></div>
                      </div>
                    </div>
                    <span v-else-if="onlyClientFilteredFlag(mr)" class="mono" style="color:var(--st-text-3);font-size:11px">
                      {{ store.isGuest ? t("overview.onlyClientFilteredGuest") : t("overview.onlyClientFilteredAdmin", { n: mr.total }) }}
                    </span>
                    <span v-else style="color:var(--st-text-3)">—</span>
                  </td>
                  <td :style="store.isGuest ? { textAlign: 'right' } : null">
                    <span v-if="hasTrafficFlag(mr) && mr.avgLatencySec > 0" class="ka-badge mono">
                      {{ mr.avgLatencySec }}s{{ !store.isGuest && mr.maxLatencySec > mr.avgLatencySec ? ` / ${t("common.peak", { v: mr.maxLatencySec })}` : "" }}
                    </span>
                    <span v-else style="color:var(--st-text-3)">—</span>
                  </td>
                  <td v-if="!store.isGuest" class="mono" style="font-size:11px">
                    <span style="color:var(--st-ok)">2xx {{ mr.ok2xx }}</span>
                    <span style="color:var(--st-text-3)"> / 400 {{ mr.s400 || 0 }}</span>
                    <span style="color:var(--st-text-3)"> / 451 {{ mr.s451 }}</span>
                    <span :style="{ color: mr.s429 > 0 ? 'var(--st-warn)' : 'var(--st-text-3)' }"> / 429 {{ mr.s429 }}</span>
                    <span :style="{ color: mr.s5xx > 0 ? 'var(--st-danger)' : 'var(--st-text-3)' }"> / 5xx {{ mr.s5xx }}</span>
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
            <div v-if="!store.isGuest"><div class="m-kv-l">{{ t("overview.mobileConc") }}</div><div class="m-kv-v">{{ row.isGwRouted ? row.act : t("common.direct") }}</div></div>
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
            <div v-if="!store.isGuest"><div class="m-kv-l">{{ t("overview.mobileReq") }}</div><div class="m-kv-v">{{ row.rs.total }} ({{ row.rs.rpm }})</div></div>
          </div>
          <div v-if="row.modelRows.length && row.isExpanded" class="m-models-box mono">
            <div v-for="mr in row.modelRows" :key="mr.model" class="m-model-item-wrap">
              <div class="m-model-item">
                <span class="m-model-name" :title="mr.model">{{ mr.model }}</span>
                <span v-if="store.isGuest" style="flex-shrink:0;color:var(--st-text-2)">{{ hasValidFlag(mr) ? fmtPctDisplay(mr.validSuccessPct, 1) + "%" : "—" }} | {{ mr.avgLatencySec > 0 ? mr.avgLatencySec + "s" : "—" }}</span>
                <span v-else style="flex-shrink:0;color:var(--st-text-2)">{{ t("common.times", { n: mr.total }) }} | {{ mr.validTotal > 0 ? mr.validSuccessPct.toFixed(0) + "%" : "—" }} | {{ mr.avgLatencySec > 0 ? mr.avgLatencySec + "s" : "—" }}</span>
              </div>
              <div v-if="mr.uptimeBars.length" class="uptime-strip is-mobile-mini">
                <span v-for="(bar, bIdx) in mr.uptimeBars" :key="'mob_m_' + row.def.id + '_' + mr.model + '_' + bIdx" class="uptime-bar" :class="bar.cls" :title="bar.tip"></span>
              </div>
            </div>
          </div>
          <div v-if="!store.isGuest" class="mono" style="font-size:11px;color:var(--st-text-3);line-height:1.45">
            2xx {{ row.rs.ok2xx }} / 400 {{ row.rs.s400 || 0 }} / 451 {{ row.rs.s451 }} / 429 {{ row.rs.s429 }} / 5xx {{ row.rs.s5xx }}
          </div>
        </div>
      </div>

      <div class="dt-footer mono">
        <span v-if="store.isGuest">{{ t("overview.footerGuestFull") }}</span>
        <span v-else>{{ t("overview.footerAdminFull", { source: kpis.sourceDesc, ok: fmtNum(kpis.todayOk), rescued: fmtNum(kpis.todayRescued), shrink: fmtNum(kpis.todayShrink) }) }}</span>
        <span>{{ kpis.serverClock }}</span>
      </div>
    </div>
  </section>
</template>
