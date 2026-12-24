import * as echarts from "echarts/core";
import { LineChart, BarChart } from "echarts/charts";
import { GridComponent, TooltipComponent } from "echarts/components";
import { CanvasRenderer } from "echarts/renderers";
import { t } from "../i18n";

echarts.use([LineChart, BarChart, GridComponent, TooltipComponent, CanvasRenderer]);

const LAT_VAL_KEYS = ["latGen", "latPri", "latFb", "latMax"];

export function computeSharedBucketSpan(n, plotW, isGuest = false) {
  if (!n) return 1;
  if (isGuest) {
    return n > 400 ? (plotW < 420 ? 45 : 30) : 15;
  }
  if (n > 400) {
    return plotW < 360 ? 20 : (plotW >= 680 ? 10 : 15);
  }
  if (n > 90) {
    return plotW < 360 ? 6 : 4;
  }
  return 1;
}

function buildVisualBuckets(series, plotW, dynIds, focusGid, isGuest = false, forceSpan = 0) {
  const n = series.length;
  if (!n) return { span: 1, buckets: [] };
  const span = forceSpan > 0 ? forceSpan : computeSharedBucketSpan(n, plotW, isGuest);

  const groupIds = dynIds || [];
  const bCount = Math.ceil(n / span);
  const buckets = new Array(bCount);
  for (let b = 0; b < bCount; b++) {
    const s0 = b * span;
    const s1 = Math.min(n, s0 + span);
    const centerIdx = bCount <= 1 ? 0 : (b === 0 ? 0 : (b === bCount - 1 ? n - 1 : (s0 + s1 - 1) / 2));
    let total = 0, ok = 0, rescued = 0, s400 = 0, s451 = 0, err = 0;
    let minRate = 101, rateSum = 0, rateCnt = 0;
    for (let i = s0; i < s1; i++) {
      const pt = series[i];
      if (focusGid) {
        total += pt["g_tot_" + focusGid] || 0;
        ok += pt["g_ok_" + focusGid] || 0;
        err += pt["g_err_" + focusGid] || 0;
        const gr = pt["g_rate_" + focusGid];
        if (gr !== undefined && gr >= 0) {
          rateSum += gr;
          rateCnt += 1;
          if (gr < minRate) minRate = gr;
        }
      } else {
        total += pt.total || 0;
        ok += pt.ok || 0;
        rescued += pt.rescued || 0;
        s400 += pt.s400 || 0;
        s451 += pt.s451 || 0;
        err += pt.err || 0;
        if (pt.rate >= 0) {
          rateSum += pt.rate;
          rateCnt += 1;
          if (pt.rate < minRate) minRate = pt.rate;
        }
      }
    }
    const valid = ok + err;
    const rate = valid > 0
      ? Number(((ok / valid) * 100).toFixed(1))
      : (rateCnt > 0 ? Number((rateSum / rateCnt).toFixed(1)) : -1);
    const bk = {
      s0, s1, centerIdx,
      time: series[Math.min(n - 1, Math.round(centerIdx))].time,
      fullTime: series[Math.min(n - 1, Math.round(centerIdx))].fullTime,
      total, ok, rescued, s400, s451, err, rate,
      minRate: minRate <= 100 ? minRate : rate,
    };
    for (let k = 0; k < LAT_VAL_KEYS.length; k++) {
      const key = LAT_VAL_KEYS[k];
      if (key === "latMax") {
        let mx = 0;
        for (let i = s0; i < s1; i++) {
          if (series[i].latMax > mx) mx = series[i].latMax;
        }
        bk.latMax = mx;
      } else {
        let wSum = 0, wCnt = 0;
        for (let i = s0; i < s1; i++) {
          const v = series[i][key];
          if (v > 0) {
            const w = Math.max(1, series[i].ok || 1);
            wSum += v * w;
            wCnt += w;
          }
        }
        bk[key] = wCnt > 0 ? Number((wSum / wCnt).toFixed(1)) : 0;
      }
    }
    for (let g = 0; g < groupIds.length; g++) {
      const gid = groupIds[g];
      const lKey = "g_lat_" + gid;
      const mKey = "g_max_" + gid;
      const okKey = "g_ok_" + gid;
      let wSum = 0, wCnt = 0, mx = 0;
      for (let i = s0; i < s1; i++) {
        const v = series[i][lKey] || 0;
        if (v > 0) {
          const w = Math.max(1, series[i][okKey] || 1);
          wSum += v * w;
          wCnt += w;
        }
        const mv = series[i][mKey] || 0;
        if (mv > mx) mx = mv;
      }
      bk[lKey] = wCnt > 0 ? Number((wSum / wCnt).toFixed(1)) : 0;
      bk[mKey] = mx;
    }
    buckets[b] = bk;
  }
  return { span, buckets };
}

function escHtml(s) {
  return String(s ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function getThemePalette(isLight) {
  return isLight
    ? {
        axisLabel: "#71717a",
        gridLine: "rgba(15, 23, 42, 0.075)",
        axisPointer: "rgba(15, 23, 42, 0.22)",
        rateLine: "#059669",
        tipBg: "rgba(255, 255, 255, 0.96)",
        tipBorder: "rgba(15, 23, 42, 0.12)",
        tipShadow: "0 10px 28px rgba(15, 23, 42, 0.12)",
        tipText: "#09090b",
        tipMuted: "#71717a",
        tipSub: "#3f3f46",
        okBg: "rgba(5, 150, 105, 0.12)",
        okFg: "#047857",
        warnBg: "rgba(217, 119, 6, 0.14)",
        warnFg: "#b45309",
        dangerBg: "rgba(220, 38, 38, 0.12)",
        dangerFg: "#b91c1c",
        idleBg: "rgba(15, 23, 42, 0.06)",
        idleFg: "#71717a",
        bar2xx: "#3b82f6",
        barRescued: "#f59e0b",
        barErr: "#ef4444",
      }
    : {
        axisLabel: "#71717a",
        gridLine: "rgba(255, 255, 255, 0.06)",
        axisPointer: "rgba(255, 255, 255, 0.24)",
        rateLine: "#34d399",
        tipBg: "rgba(20, 21, 26, 0.95)",
        tipBorder: "rgba(255, 255, 255, 0.13)",
        tipShadow: "0 14px 36px rgba(0, 0, 0, 0.55)",
        tipText: "#f4f4f5",
        tipMuted: "#8e8e98",
        tipSub: "#d4d4d8",
        okBg: "rgba(52, 211, 153, 0.14)",
        okFg: "#34d399",
        warnBg: "rgba(251, 191, 36, 0.14)",
        warnFg: "#fbbf24",
        dangerBg: "rgba(248, 113, 113, 0.15)",
        dangerFg: "#f87171",
        idleBg: "rgba(255, 255, 255, 0.08)",
        idleFg: "#a1a1aa",
        bar2xx: "#60a5fa",
        barRescued: "#fbbf24",
        barErr: "#f87171",
      };
}

function makeHexRgba(hex, alpha) {
  const c = String(hex || "#60a5fa").replace("#", "");
  if (c.length !== 6) return `rgba(96, 165, 250, ${alpha})`;
  const r = parseInt(c.slice(0, 2), 16);
  const g = parseInt(c.slice(2, 4), 16);
  const b = parseInt(c.slice(4, 6), 16);
  return `rgba(${r}, ${g}, ${b}, ${alpha})`;
}

export function createEChart(el) {
  if (!el) return null;
  const existing = echarts.getInstanceByDom(el);
  if (existing) return existing;
  return echarts.init(el, null, { renderer: "canvas" });
}

export function connectCharts(groupName, charts) {
  if (!groupName || !Array.isArray(charts) || charts.length < 2) return;
  for (const ch of charts) {
    if (ch) ch.group = groupName;
  }
  echarts.connect(groupName);
}

export function disconnectCharts(groupName) {
  if (!groupName) return;
  try {
    echarts.disconnect(groupName);
  } catch (_) {}
}

export function renderLatencyEChart(chart, {
  series,
  specs,
  hiddenCurves,
  dynIds,
  focusGid = null,
  allowFullPeak = false,
  isGuest = false,
  isLight = false,
  animate = false,
  forceSpan = 0,
}) {
  if (!chart) return;
  const pal = getThemePalette(isLight);
  const domW = chart.getWidth() || 600;
  const plotW = Math.max(240, domW - 80);

  if (!series || !series.length) {
    chart.clear();
    return;
  }

  const { span, buckets } = buildVisualBuckets(series, plotW, dynIds, focusGid, isGuest, forceSpan);
  const xLabels = buckets.map((b) => b.time);
  const nextAxisKey = `${span}|${xLabels.length}`;
  const axisChanged = chart.__aigateAxisKey !== nextAxisKey;
  if (animate || axisChanged) {
    // Prevent ECharts from horizontally morphing old polyline vertices across different zoom spans (e.g. 6H -> 1H)
    chart.clear();
    chart.__aigateAxisKey = nextAxisKey;
  }

  const visibleSpecs = (specs || []).filter((sp) => !hiddenCurves?.[sp.toggleId || sp.key]);
  let maxLat = 0;
  for (const sp of visibleSpecs) {
    for (const bk of buckets) {
      const v = bk[sp.key] || 0;
      if (v > maxLat) maxLat = v;
    }
  }
  const latCeiling = allowFullPeak
    ? Math.max(40, Math.ceil((maxLat * 1.15) / 10) * 10)
    : Math.max(20, Math.min(180, Math.ceil((Math.max(maxLat, 16) * 1.2) / 5) * 5));

  const chartSeries = [];

  for (const sp of visibleSpecs) {
    const data = buckets.map((bk) => {
      const v = bk[sp.key] || 0;
      if (v <= 0) return null;
      return allowFullPeak ? v : Math.min(latCeiling, v);
    });
    const sObj = {
      id: "lat_" + sp.key,
      name: sp.label,
      type: "line",
      yAxisIndex: 0,
      smooth: isGuest ? 0.42 : 0.28,
      connectNulls: true,
      showSymbol: false,
      symbol: "circle",
      symbolSize: 6,
      data,
      lineStyle: {
        width: sp.fill ? 2.1 : 1.75,
        color: sp.color,
      },
      itemStyle: {
        color: sp.color,
        borderColor: isLight ? "#ffffff" : "#111216",
        borderWidth: 1.5,
      },
      emphasis: {
        focus: "none",
        scale: true,
      },
    };
    if (sp.fill) {
      sObj.areaStyle = {
        color: new echarts.graphic.LinearGradient(0, 0, 0, 1, [
          { offset: 0, color: makeHexRgba(sp.color, isLight ? 0.16 : 0.22) },
          { offset: 1, color: makeHexRgba(sp.color, 0.0) },
        ]),
      };
    }
    chartSeries.push(sObj);
  }

  if (!hiddenCurves?.__rate__) {
    const rateData = buckets.map((bk) => (bk.rate >= 0 ? bk.rate : null));
    chartSeries.push({
      id: "rate_line",
      name: t("overview.chartSuccessRate"),
      type: "line",
      yAxisIndex: 1,
      smooth: isGuest ? 0.35 : 0.22,
      connectNulls: true,
      showSymbol: false,
      symbol: "circle",
      symbolSize: 5,
      data: rateData,
      lineStyle: {
        width: 1.45,
        type: [4, 4],
        color: pal.rateLine,
        opacity: 0.85,
      },
      itemStyle: {
        color: pal.rateLine,
        borderColor: isLight ? "#ffffff" : "#111216",
        borderWidth: 1.5,
      },
    });
  }

  const option = {
    animation: animate || axisChanged,
    animationDuration: 360,
    animationEasing: "cubicOut",
    animationDurationUpdate: 0,
    grid: {
      top: 14,
      right: 44,
      bottom: 26,
      left: 44,
      containLabel: false,
    },
    tooltip: {
      trigger: "axis",
      confine: true,
      backgroundColor: pal.tipBg,
      borderColor: pal.tipBorder,
      borderWidth: 1,
      padding: [9, 12],
      extraCssText: `border-radius:12px;backdrop-filter:blur(18px);-webkit-backdrop-filter:blur(18px);box-shadow:${pal.tipShadow};font-family:ui-monospace,SFMono-Regular,Menlo,monospace;min-width:184px;`,
      axisPointer: {
        type: "line",
        lineStyle: {
          color: pal.axisPointer,
          width: 1,
          type: "dashed",
        },
      },
      formatter: (params) => {
        const list = Array.isArray(params) ? params : [params];
        const idx = list[0]?.dataIndex;
        if (idx === undefined || !buckets[idx]) return "";
        const bk = buckets[idx];
        const effRate = bk.rate;
        let badgeBg = pal.idleBg;
        let badgeFg = pal.idleFg;
        let badgeText = t("common.idle");
        if (effRate >= 0) {
          const pctFmt = isGuest
            ? (Math.abs(effRate - Math.round(effRate)) < 0.05 ? String(Math.round(effRate)) : effRate.toFixed(1))
            : effRate.toFixed(1);
          badgeText = t("overview.tipRate", { pct: pctFmt });
          if (effRate >= 95) {
            badgeBg = pal.okBg;
            badgeFg = pal.okFg;
          } else if (effRate >= 80) {
            badgeBg = pal.warnBg;
            badgeFg = pal.warnFg;
          } else {
            badgeBg = pal.dangerBg;
            badgeFg = pal.dangerFg;
          }
        }
        let html = `<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;margin-bottom:6px;padding-bottom:5px;border-bottom:1px solid ${pal.gridLine}">`;
        html += `<span style="font-size:11.5px;font-weight:600;color:${pal.tipText}">${escHtml(bk.fullTime)}</span>`;
        html += `<span style="padding:1px 7px;border-radius:999px;font-size:10.5px;font-weight:600;background:${badgeBg};color:${badgeFg}">${escHtml(badgeText)}</span>`;
        html += `</div>`;

        if (!isGuest && bk.rescued > 0) {
          html += `<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;font-size:11px;line-height:1.7">`;
          html += `<span style="color:${pal.tipMuted};display:inline-flex;align-items:center;gap:5px"><span style="width:6px;height:6px;border-radius:50%;background:#fbbf24;display:inline-block"></span>${escHtml(t("overview.tipRescued"))}</span>`;
          html += `<span style="color:${pal.warnFg};font-weight:600">${bk.rescued}</span>`;
          html += `</div>`;
        }

        for (const sp of visibleSpecs) {
          const v = bk[sp.key] || 0;
          const valStr = v > 0 ? (isGuest ? `${Math.round(v)}s` : `${v.toFixed(1)}s`) : "—";
          html += `<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;font-size:11px;line-height:1.7">`;
          html += `<span style="color:${pal.tipSub};display:inline-flex;align-items:center;gap:5px"><span style="width:6px;height:6px;border-radius:50%;background:${sp.color};display:inline-block"></span>${escHtml(sp.label)}</span>`;
          html += `<span style="color:${pal.tipText};font-weight:600">${valStr}</span>`;
          html += `</div>`;
        }
        return html;
      },
    },
    xAxis: {
      type: "category",
      boundaryGap: false,
      data: xLabels,
      axisLine: { lineStyle: { color: pal.gridLine } },
      axisTick: { show: false },
      axisLabel: {
        color: pal.axisLabel,
        fontSize: 10.5,
        fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
        margin: 8,
        interval: Math.max(0, Math.floor(buckets.length / (plotW < 420 ? 4 : 6)) - 1),
      },
    },
    yAxis: [
      {
        type: "value",
        min: 0,
        max: latCeiling,
        splitNumber: 3,
        splitLine: { lineStyle: { color: pal.gridLine } },
        axisLabel: {
          color: pal.axisLabel,
          fontSize: 10.5,
          fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
          formatter: (v) => `${Math.round(v)}s`,
        },
      },
      {
        type: "value",
        min: 0,
        max: 100,
        splitNumber: 4,
        splitLine: { show: false },
        axisLabel: {
          color: pal.rateLine,
          fontSize: 10,
          fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
          formatter: (v) => `${v}%`,
        },
      },
    ],
    series: chartSeries,
  };

  chart.setOption(option, { notMerge: true, lazyUpdate: false });
}

export function renderVolumeEChart(chart, {
  series,
  dynIds,
  hiddenBars = null,
  isGuest = false,
  isLight = false,
  animate = false,
  forceSpan = 0,
}) {
  if (!chart) return;
  const pal = getThemePalette(isLight);
  const domW = chart.getWidth() || 600;
  const plotW = Math.max(240, domW - 60);

  if (!series || !series.length) {
    chart.clear();
    return;
  }

  const { span, buckets } = buildVisualBuckets(series, plotW, dynIds, null, isGuest, forceSpan);
  const xLabels = buckets.map((b) => b.time);
  const nextAxisKey = `${span}|${xLabels.length}`;
  const axisChanged = chart.__aigateAxisKey !== nextAxisKey;
  if (animate || axisChanged) {
    chart.clear();
    chart.__aigateAxisKey = nextAxisKey;
  }

  const showOk = !hiddenBars?.ok;
  const showRescued = !hiddenBars?.rescued;
  const showErr = !hiddenBars?.err;
  const okData = buckets.map((b) => Math.max(0, (b.ok || 0) - (b.rescued || 0)));
  const rescuedData = buckets.map((b) => b.rescued || 0);
  const errData = buckets.map((b) => b.err || 0);

  const volSeries = [];
  if (showOk) {
    volSeries.push({
      id: "vol_ok",
      name: t("overview.leg2xx"),
      type: "bar",
      stack: "vol",
      barMaxWidth: 10,
      data: okData,
      itemStyle: { color: pal.bar2xx, borderRadius: [2, 2, 0, 0] },
    });
  }
  if (showRescued) {
    volSeries.push({
      id: "vol_rescued",
      name: t("overview.legRescued"),
      type: "bar",
      stack: "vol",
      barMaxWidth: 10,
      data: rescuedData,
      itemStyle: { color: pal.barRescued, borderRadius: [2, 2, 0, 0] },
    });
  }
  if (showErr) {
    volSeries.push({
      id: "vol_err",
      name: t("overview.legErr"),
      type: "bar",
      stack: "vol",
      barMaxWidth: 10,
      data: errData,
      itemStyle: { color: pal.barErr, borderRadius: [2, 2, 0, 0] },
    });
  }
  if (!volSeries.length) {
    volSeries.push({
      id: "vol_empty",
      name: t("overview.leg2xx"),
      type: "bar",
      barMaxWidth: 10,
      data: buckets.map(() => 0),
      itemStyle: { color: "transparent" },
    });
  }

  const option = {
    animation: animate || axisChanged,
    animationDuration: 380,
    animationEasing: "cubicOut",
    animationDurationUpdate: 0,
    grid: {
      top: 14,
      right: 16,
      bottom: 26,
      left: 44,
      containLabel: false,
    },
    tooltip: {
      trigger: "axis",
      confine: true,
      backgroundColor: pal.tipBg,
      borderColor: pal.tipBorder,
      borderWidth: 1,
      padding: [9, 12],
      extraCssText: `border-radius:12px;backdrop-filter:blur(18px);-webkit-backdrop-filter:blur(18px);box-shadow:${pal.tipShadow};font-family:ui-monospace,SFMono-Regular,Menlo,monospace;min-width:184px;`,
      axisPointer: {
        type: "shadow",
        shadowStyle: {
          color: isLight ? "rgba(15, 23, 42, 0.045)" : "rgba(255, 255, 255, 0.045)",
        },
      },
      formatter: (params) => {
        const list = Array.isArray(params) ? params : [params];
        const idx = list[0]?.dataIndex;
        if (idx === undefined || !buckets[idx]) return "";
        const bk = buckets[idx];
        const effRate = bk.rate;
        let badgeBg = pal.idleBg;
        let badgeFg = pal.idleFg;
        let badgeText = t("common.idle");
        if (effRate >= 0) {
          const pctFmt = isGuest
            ? (Math.abs(effRate - Math.round(effRate)) < 0.05 ? String(Math.round(effRate)) : effRate.toFixed(1))
            : effRate.toFixed(1);
          badgeText = t("overview.tipRate", { pct: pctFmt });
          if (effRate >= 95) {
            badgeBg = pal.okBg;
            badgeFg = pal.okFg;
          } else if (effRate >= 80) {
            badgeBg = pal.warnBg;
            badgeFg = pal.warnFg;
          } else {
            badgeBg = pal.dangerBg;
            badgeFg = pal.dangerFg;
          }
        }
        const reqLabel = span > 1 ? t("overview.tipWinReq", { span }) : t("overview.tipMinReq");
        let html = `<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;margin-bottom:6px;padding-bottom:5px;border-bottom:1px solid ${pal.gridLine}">`;
        html += `<span style="font-size:11.5px;font-weight:600;color:${pal.tipText}">${escHtml(bk.fullTime)}</span>`;
        html += `<span style="padding:1px 7px;border-radius:999px;font-size:10.5px;font-weight:600;background:${badgeBg};color:${badgeFg}">${escHtml(badgeText)}</span>`;
        html += `</div>`;
        html += `<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;font-size:11px;line-height:1.7">`;
        html += `<span style="color:${pal.tipMuted}">${escHtml(reqLabel)}</span>`;
        html += `<span style="color:${pal.tipText};font-weight:600">${bk.total}</span>`;
        html += `</div>`;
        html += `<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;font-size:11px;line-height:1.7">`;
        html += `<span style="color:${pal.tipSub};display:inline-flex;align-items:center;gap:5px"><span style="width:7px;height:7px;border-radius:2px;background:${pal.bar2xx};display:inline-block"></span>${escHtml(t("overview.leg2xx"))}</span>`;
        html += `<span style="color:${pal.tipText};font-weight:600">${bk.ok}</span>`;
        html += `</div>`;
        if (bk.rescued > 0) {
          html += `<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;font-size:11px;line-height:1.7">`;
          html += `<span style="color:${pal.tipSub};display:inline-flex;align-items:center;gap:5px"><span style="width:7px;height:7px;border-radius:2px;background:${pal.barRescued};display:inline-block"></span>${escHtml(t("overview.legRescued"))}</span>`;
          html += `<span style="color:${pal.warnFg};font-weight:600">${bk.rescued}</span>`;
          html += `</div>`;
        }
        if (bk.err > 0) {
          html += `<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;font-size:11px;line-height:1.7">`;
          html += `<span style="color:${pal.tipSub};display:inline-flex;align-items:center;gap:5px"><span style="width:7px;height:7px;border-radius:2px;background:${pal.barErr};display:inline-block"></span>${escHtml(t("overview.legErr"))}</span>`;
          html += `<span style="color:${pal.dangerFg};font-weight:600">${bk.err}</span>`;
          html += `</div>`;
        }
        if (bk.latGen > 0) {
          html += `<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;font-size:11px;line-height:1.7">`;
          html += `<span style="color:${pal.tipMuted}">${escHtml(t("overview.chartTotalAvg"))}</span>`;
          html += `<span style="color:${pal.tipText};font-weight:600">${bk.latGen.toFixed(1)}s</span>`;
          html += `</div>`;
        }
        return html;
      },
    },
    xAxis: {
      type: "category",
      data: xLabels,
      axisLine: { lineStyle: { color: pal.gridLine } },
      axisTick: { show: false },
      axisLabel: {
        color: pal.axisLabel,
        fontSize: 10.5,
        fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
        margin: 8,
        interval: Math.max(0, Math.floor(buckets.length / (plotW < 420 ? 4 : 6)) - 1),
      },
    },
    yAxis: {
      type: "value",
      min: 0,
      splitNumber: 3,
      splitLine: { lineStyle: { color: pal.gridLine } },
      axisLabel: {
        color: pal.axisLabel,
        fontSize: 10.5,
        fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
        formatter: (v) => (v >= 1000 ? `${(v / 1000).toFixed(v % 1000 === 0 ? 0 : 1)}k` : `${Math.round(v)}`),
      },
    },
    series: volSeries,
  };

  chart.setOption(option, { notMerge: true, lazyUpdate: false });
}
