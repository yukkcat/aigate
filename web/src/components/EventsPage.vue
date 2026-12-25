<script setup>
import { computed } from "vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import { store, resolveSiteLabel } from "../state/store";
import { eventBadgeMeta, fmtNum } from "../utils/format";
import { t } from "../i18n";

const shrinks = computed(() => Array.isArray(store.data?.shrinkRecords) ? store.data.shrinkRecords : []);
const rawEvents = computed(() => Array.isArray(store.data?.recentEvents) ? store.data.recentEvents : []);

const filterOptions = computed(() => [
  { value: "all", label: t("events.all") },
  { value: "shrink", label: t("events.shrink"), count: shrinks.value.length || "" },
  { value: "alert", label: t("events.alert") },
  { value: "policy", label: t("events.policy") },
]);

const filteredEvents = computed(() => {
  return rawEvents.value.filter((ev) => {
    if (store.eventFilter === "alert") {
      return ["route_error", "feishu_recovery", "fallback_rescued", "fallback_safety", "fallback_failed", "fallback_cap", "fallback_cap_skipped", "content_blocked", "circuit_open", "circuit_recovered"].includes(ev.kind);
    }
    if (store.eventFilter === "policy") return ev.kind === "ops_control";
    return true;
  });
});

const h24ShrinkCnt = computed(() => store.data?.windows?.h24?.sizeShrink || shrinks.value.length || 0);
const feishuMeta = computed(() => {
  const fs = store.data?.feishu || {};
  return t("events.feishuBadge", { n: fmtNum(fs.totalSent || 0) }) + (fs.lastSentAt ? ` / ${fs.lastSentAt.slice(11)}` : "");
});
</script>

<template>
  <section class="section-page">
    <div class="dt-toolbar">
      <SegmentedTabs v-model="store.eventFilter" :options="filterOptions" size="sm" />
      <div class="dt-toolbar-right ev-toolbar-badges">
        <span class="ka-badge mono">{{ t("events.h24ShrinkBadge", { n: fmtNum(h24ShrinkCnt) }) }}</span>
        <span class="ka-badge mono">{{ feishuMeta }}</span>
      </div>
    </div>

    <!-- Shrink Records Table -->
    <div v-if="store.eventFilter === 'shrink'" class="dt-container">
      <div class="dt-scroll desktop-table-wrap">
        <table class="dt-table">
          <thead>
            <tr>
              <th style="width:18%">{{ t("events.colTime") }}</th>
              <th style="width:18%">{{ t("events.colSiteRoute") }}</th>
              <th style="width:24%">{{ t("events.colModel") }}</th>
              <th style="width:18%">{{ t("events.colShrink") }}</th>
              <th style="width:22%;text-align:right">{{ t("events.colAction") }}</th>
            </tr>
          </thead>
          <tbody>
            <tr v-if="!shrinks.length">
              <td colspan="5" style="padding:44px 20px;text-align:center;color:var(--st-text-3)">
                {{ t("events.emptyShrinks") }}
              </td>
            </tr>
            <tr v-for="(sr, idx) in shrinks" :key="idx">
              <td class="mono" style="color:var(--st-text-3)">{{ sr.time || "" }}</td>
              <td>{{ (sr.siteLabel || resolveSiteLabel(sr.site)) + " / " + (sr.routeLabel || "Image") }}</td>
              <td class="mono"><strong>{{ sr.model || "" }}</strong></td>
              <td class="mono"><span class="ka-badge danger">{{ sr.expectedTier || "2K" }} -> {{ sr.actualDims || "" }}</span></td>
              <td style="text-align:right">
                <span style="margin-right:8px;color:var(--st-text-2)">{{ sr.upstream || "Primary" }}</span>
                <span v-if="sr.intercepted" class="ka-badge ok"><span class="tag-dot"></span>{{ t("events.intercepted") }}</span>
                <span v-else class="ka-badge warn"><span class="tag-dot"></span>{{ t("events.silent") }}</span>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <div class="m-route-list">
        <div v-if="!shrinks.length" style="padding:34px 16px;text-align:center;color:var(--st-text-3)">
          {{ t("events.emptyShrinks") }}
        </div>
        <div v-for="(sr, idx) in shrinks" :key="'ms_' + idx" class="m-route-card">
          <div class="m-route-top">
            <span class="ka-badge danger mono">{{ sr.expectedTier || "2K" }} -> {{ sr.actualDims || "" }}</span>
            <span class="mono" style="font-size:11px;color:var(--st-text-3)">{{ (sr.time || "").slice(5) }}</span>
          </div>
          <div class="mono" style="font-size:12.5px;font-weight:620">{{ sr.model || "" }}</div>
          <div style="font-size:11.5px;color:var(--st-text-3)">
            {{ (sr.siteLabel || "") + " / " + (sr.routeLabel || "") + " | " + (sr.intercepted ? t("events.intercepted") : t("events.silent")) }}
          </div>
        </div>
      </div>
    </div>

    <!-- General Audit Events Table -->
    <div v-else class="dt-container">
      <div class="dt-scroll desktop-table-wrap">
        <table class="dt-table">
          <thead>
            <tr>
              <th style="width:180px">{{ t("events.colTime") }}</th>
              <th style="width:130px">{{ t("events.colType") }}</th>
              <th>{{ t("events.colDetail") }}</th>
            </tr>
          </thead>
          <tbody>
            <tr v-if="!filteredEvents.length">
              <td colspan="3" style="padding:48px;text-align:center;color:var(--st-text-3)">{{ t("events.emptyEvents") }}</td>
            </tr>
            <tr v-for="(ev, idx) in filteredEvents" :key="idx">
              <td class="mono" style="color:var(--st-text-3)">{{ ev.time || "" }}</td>
              <td>
                <span class="ka-badge" :class="eventBadgeMeta(ev.kind).cls">
                  <span class="tag-dot"></span>{{ eventBadgeMeta(ev.kind).text }}
                </span>
              </td>
              <td style="white-space:normal;line-height:1.5">{{ ev.summary || "" }}</td>
            </tr>
          </tbody>
        </table>
      </div>
      <div class="m-route-list">
        <div v-if="!filteredEvents.length" style="padding:36px 16px;text-align:center;color:var(--st-text-3)">{{ t("events.emptyEvents") }}</div>
        <div v-for="(ev, idx) in filteredEvents" :key="'me_' + idx" class="m-route-card">
          <div class="m-route-top">
            <span class="ka-badge" :class="eventBadgeMeta(ev.kind).cls"><span class="tag-dot"></span>{{ eventBadgeMeta(ev.kind).text }}</span>
            <span class="mono" style="font-size:11px;color:var(--st-text-3)">{{ (ev.time || "").slice(5) }}</span>
          </div>
          <div style="font-size:12.5px;line-height:1.45;color:var(--st-text-2)">{{ ev.summary || "" }}</div>
        </div>
      </div>
    </div>
  </section>
</template>
