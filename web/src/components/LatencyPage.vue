<script setup>
import { ref, computed, watch, onMounted, onBeforeUnmount, nextTick } from "vue";
import { store, getActiveSeriesSlice } from "../state/store";
import { fmtNum, groupCurveColor } from "../utils/format";
import { createEChart, renderLatencyEChart } from "../utils/echartsCharts";
import { onHScrollWheel, measureHScrollMask, scrollActiveChipIntoView } from "../utils/hscroll";
import { t, locale } from "../i18n";

const detailChartEl = ref(null);
const latFilterStripEl = ref(null);
const latFilterMask = ref({ left: false, right: false });
let detailChart = null;
let resizeObs = null;
let hasAnimatedOnce = false;

const allCatalog = computed(() => Array.isArray(store.data?.routeCatalog) ? store.data.routeCatalog : []);
const latCatalogChips = computed(() => allCatalog.value.map((def, idx) => ({ def, idx })));

function syncLatFilterMask() {
  latFilterMask.value = measureHScrollMask(latFilterStripEl.value);
}

function selectLatChip(id, ev) {
  store.latGroup = id;
  scrollActiveChipIntoView(ev);
  nextTick(syncLatFilterMask);
}

const latCtx = computed(() => {
  const catalog = allCatalog.value;
  if (store.isGuest && store.latGroup === "peak") {
    store.latGroup = "multi";
  }
  if (store.latGroup !== "multi" && store.latGroup !== "peak" && !catalog.some((r) => r.id === store.latGroup)) {
    store.latGroup = "multi";
  }
  if (store.latGroup === "peak" && !store.isGuest) {
    return {
      title: t("latency.peakTitle"),
      focusGid: null,
      allowFullPeak: true,
      specs: [
        { key: "latGen", toggleId: "latGen", label: t("overview.chartTotalAvg"), color: "#60a5fa", fill: true },
        { key: "latMax", toggleId: "latMax", label: t("latency.peak"), color: "#f87171", fill: false },
      ],
    };
  }
  if (store.latGroup !== "multi") {
    const idx = catalog.findIndex((r) => r.id === store.latGroup);
    const found = idx >= 0 ? catalog[idx] : null;
    if (found) {
      const specs = [
        { key: "g_lat_" + found.id, toggleId: found.id, label: t("latency.singleAvgLabel", { label: found.label }), color: groupCurveColor(idx), fill: true },
      ];
      if (!store.isGuest) {
        specs.push({ key: "g_max_" + found.id, toggleId: "max_" + found.id, label: t("latency.peakShortLabel"), color: "#fbbf24", fill: false });
      }
      return {
        title: t("latency.singleTitle", { label: found.label }),
        focusGid: found.id,
        allowFullPeak: false,
        specs,
      };
    }
  }
  const specs = [{ key: "latGen", toggleId: "latGen", label: t("overview.chartTotalAvg"), color: "#60a5fa", fill: true }];
  catalog.slice(0, 6).forEach((def, idx) => {
    specs.push({ key: "g_lat_" + def.id, toggleId: def.id, label: def.label, color: groupCurveColor(idx), fill: false });
  });
  return { title: t("latency.multiTitle"), focusGid: null, allowFullPeak: false, specs };
});

const peakBadge = computed(() => {
  const slice = getActiveSeriesSlice();
  const fg = latCtx.value.focusGid;
  let mx = 0;
  for (let i = 0; i < slice.length; i++) {
    const v = fg ? (slice[i]["g_max_" + fg] || 0) : (slice[i].latMax || 0);
    if (v > mx) mx = v;
  }
  return `${t("latency.peak")} ${mx > 0 ? (store.isGuest ? Math.round(mx) : mx.toFixed(1)) + "s" : "—"}`;
});

function ensureChart() {
  if (detailChartEl.value && !detailChart) {
    detailChart = createEChart(detailChartEl.value);
    if (resizeObs) resizeObs.observe(detailChartEl.value);
  }
}

function toggleCurve(tid) {
  store.hiddenCurves[tid] = !store.hiddenCurves[tid];
  paint(true);
}

function paint(animate = false) {
  ensureChart();
  if (!detailChart) return;
  const slice = getActiveSeriesSlice();
  const cInfo = latCtx.value;
  const doAnim = Boolean(animate && slice.length > 0);
  renderLatencyEChart(detailChart, {
    series: slice,
    specs: cInfo.specs,
    hiddenCurves: store.hiddenCurves,
    dynIds: store.dynamicGroupIds,
    focusGid: cInfo.focusGid,
    allowFullPeak: cInfo.allowFullPeak,
    isGuest: store.isGuest,
    isLight: store.theme === "light",
    animate: doAnim,
  });
  if (slice.length > 0) hasAnimatedOnce = true;
}

function benchStat(def) {
  const d = store.data;
  const rShort = store.isGuest
    ? (d?.windows?.h1?.routes?.[def.id] || { total: 0, avgLatencySec: 0 })
    : (d?.windows?.m5?.routes?.[def.id] || { total: 0, avgLatencySec: 0 });
  const r24 = d?.windows?.h24?.routes?.[def.id] || d?.windows?.today?.routes?.[def.id] || { total: 0, ok2xx: 0, validTotal: 0, hasValid: false, validSuccessPct: 100, avgLatencySec: 0 };
  const hasValid = Boolean(r24.hasValid || (r24.validTotal || 0) > 0);
  const rateCls = !hasValid ? "" : (r24.validSuccessPct >= 95 ? "ok" : (r24.validSuccessPct >= 80 ? "warn" : "danger"));
  return { rShort, r24, hasValid, rateCls };
}

watch(() => store.seriesRev, () => {
  nextTick(() => paint(!hasAnimatedOnce));
});

watch(() => [store.site, store.zoomMins, store.latGroup], () => {
  nextTick(() => paint(true));
});

watch(() => [store.theme, locale.value], () => {
  nextTick(() => paint(false));
});

watch(() => allCatalog.value.length, () => {
  nextTick(syncLatFilterMask);
});

function onWinResize() {
  detailChart?.resize();
  syncLatFilterMask();
}

onMounted(() => {
  if (typeof ResizeObserver !== "undefined") {
    resizeObs = new ResizeObserver(() => {
      detailChart?.resize();
      syncLatFilterMask();
    });
  }
  nextTick(() => {
    paint(true);
    if (latFilterStripEl.value && resizeObs) resizeObs.observe(latFilterStripEl.value);
    syncLatFilterMask();
  });
  window.addEventListener("resize", onWinResize);
});

onBeforeUnmount(() => {
  window.removeEventListener("resize", onWinResize);
  if (resizeObs) {
    resizeObs.disconnect();
    resizeObs = null;
  }
  if (detailChart) {
    detailChart.dispose();
    detailChart = null;
  }
});
</script>

<template>
  <section class="section-page">
    <div class="st-panel">
      <div class="st-panel-head">
        <div class="st-panel-title">
          <span>{{ latCtx.title }}</span>
          <span v-if="!store.isGuest" class="ka-badge mono">{{ peakBadge }}</span>
        </div>
        <div class="st-legend">
          <button
            v-for="sp in latCtx.specs"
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

      <div style="padding:8px 16px;border-bottom:1px solid var(--st-border);background:var(--st-table-head);display:flex;align-items:center;min-width:0">
        <div class="ka-filter-wrap">
          <div
            ref="latFilterStripEl"
            class="ka-filter-strip is-hscroll"
            :class="{ 'mask-left': latFilterMask.left, 'mask-right': latFilterMask.right }"
            role="tablist"
            @wheel="onHScrollWheel"
            @scroll="syncLatFilterMask"
          >
            <button type="button" class="ka-filter-chip" :class="{ active: store.latGroup === 'multi' }" @click="selectLatChip('multi', $event)">{{ t("latency.multiTab") }}</button>
            <button v-if="!store.isGuest" type="button" class="ka-filter-chip" :class="{ active: store.latGroup === 'peak' }" @click="selectLatChip('peak', $event)">{{ t("latency.peakTab") }}</button>
            <button
              v-for="item in latCatalogChips"
              :key="item.def.id"
              type="button"
              class="ka-filter-chip"
              :class="{ active: store.latGroup === item.def.id }"
              @click="selectLatChip(item.def.id, $event)"
            >
              <span class="chip-dot" :style="{ background: groupCurveColor(item.idx) }"></span>
              <span>{{ item.def.label }}</span>
            </button>
          </div>
        </div>
      </div>

      <div class="st-panel-body">
        <div class="chart-stage tall">
          <div ref="detailChartEl" class="echart-host"></div>
        </div>
      </div>
    </div>

    <div v-if="!allCatalog.length" class="st-panel" style="padding:34px 18px;text-align:center;color:var(--st-text-3);font-size:12.5px">
      {{ t("latency.emptyBench") }}
    </div>
    <div v-else class="bench-grid">
      <div
        v-for="(def, idx) in allCatalog"
        :key="def.id"
        class="bench-card"
        :style="{ cursor: 'pointer', borderColor: store.latGroup === def.id ? 'var(--st-border-focus)' : '' }"
        @click="store.latGroup = def.id"
      >
        <template v-for="bs in [benchStat(def)]" :key="def.id + '_bs'">
          <div style="display:flex;align-items:center;justify-content:space-between;gap:8px">
            <span class="route-title-line">
              <span class="st-leg-dot" :style="{ background: groupCurveColor(idx) }"></span>
              <span class="route-name">{{ def.label }}</span>
            </span>
            <span class="ka-badge mono" :class="bs.rateCls">
              {{ bs.hasValid ? (store.isGuest && Math.abs(bs.r24.validSuccessPct - Math.round(bs.r24.validSuccessPct)) < 0.05 ? Math.round(bs.r24.validSuccessPct) : bs.r24.validSuccessPct.toFixed(1)) + "%" : t("common.idle") }}
            </span>
          </div>
          <div class="m-route-grid mono" :style="{ gridTemplateColumns: store.isGuest ? 'repeat(2,minmax(0,1fr))' : 'repeat(3,minmax(0,1fr))' }">
            <div><div class="m-kv-l">{{ store.isGuest ? t("zoom.h1Full") : t("zoom.m5") }}</div><div class="m-kv-v">{{ bs.rShort.avgLatencySec > 0 ? bs.rShort.avgLatencySec + "s" : "—" }}</div></div>
            <div><div class="m-kv-l">{{ t("latency.h24Avg") }}</div><div class="m-kv-v">{{ bs.r24.avgLatencySec > 0 ? bs.r24.avgLatencySec + "s" : "—" }}</div></div>
            <div v-if="!store.isGuest"><div class="m-kv-l">{{ t("latency.h24Ok") }}</div><div class="m-kv-v">{{ fmtNum(bs.r24.ok2xx || 0) }}</div></div>
          </div>
        </template>
      </div>
    </div>
  </section>
</template>
