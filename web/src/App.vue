<script setup>
import { computed, watch, onMounted, onBeforeUnmount } from "vue";
import TopNavbar from "./components/TopNavbar.vue";
import SegmentedTabs from "./components/SegmentedTabs.vue";
import OverviewPage from "./components/OverviewPage.vue";
import RoutesPage from "./components/RoutesPage.vue";
import LatencyPage from "./components/LatencyPage.vue";
import EventsPage from "./components/EventsPage.vue";
import SettingsModal from "./components/SettingsModal.vue";
import ChannelEditorModal from "./components/ChannelEditorModal.vue";
import RuleEditorModal from "./components/RuleEditorModal.vue";
import SiteEditorModal from "./components/SiteEditorModal.vue";
import PoolEditorModal from "./components/PoolEditorModal.vue";
import PoolSpecModal from "./components/PoolSpecModal.vue";
import KeyEditorModal from "./components/KeyEditorModal.vue";
import UpdateModal from "./components/UpdateModal.vue";
import { store, toast, IS_GUEST_PAGE, getActiveSeriesSlice, refreshStats, switchSite, openSettingsForSiteToken, dismissToast } from "./state/store";
import { t } from "./i18n";

const zoomOptions = computed(() => {
  if (store.isGuest) {
    return [
      { value: 360, label: t("zoom.h6") },
      { value: 1440, label: t("zoom.h24") },
    ];
  }
  return [
    { value: 60, label: t("zoom.h1") },
    { value: 360, label: t("zoom.h6") },
    { value: 1440, label: t("zoom.h24") },
  ];
});

watch(
  () => [store.isGuest, store.zoomMins],
  ([guest, mins]) => {
    if (guest && mins < 360) {
      store.zoomMins = 1440;
    }
  },
  { immediate: true }
);

const siteOptions = computed(() => {
  const sites = Array.isArray(store.data?.monitorSites) ? store.data.monitorSites : [];
  const badges = store.data?.siteBadges || {};
  const opts = [];
  if (sites.length === 0 || sites.length >= 2) {
    opts.push({
      value: "all",
      label: t("common.allSites"),
      count: store.isGuest ? "" : (badges.all ? badges.all.activeGen : 0),
    });
  }
  for (const s of sites) {
    opts.push({
      value: s.id,
      label: s.name || s.id,
      count: store.isGuest ? "" : (badges[s.id] ? badges[s.id].activeGen : 0),
    });
  }
  return opts;
});

function onSiteChange(nextSite) {
  switchSite(nextSite);
}

const rangeLabel = computed(() => {
  const slice = getActiveSeriesSlice();
  if (slice.length > 0) {
    return t("zoom.rangeTo", { start: slice[0].fullTime, end: slice[slice.length - 1].time });
  }
  return store.zoomMins === 60 ? t("zoom.h1Full") : (store.zoomMins === 360 ? t("zoom.h6Full") : t("zoom.h24Full"));
});

const disconnectedNotice = computed(() => {
  if (store.isGuest) return null;
  if (store.page === "routes" || store.page === "events") return null;
  const monList = Array.isArray(store.data?.monitorSites) ? store.data.monitorSites : [];
  const list = store.site === "all"
    ? monList.filter((s) => !s.connected)
    : monList.filter((s) => s.id === store.site && !s.connected);
  if (!list.length) return null;
  return {
    target: list[0],
    names: list.map((s) => s.name || s.id).join(", "),
    reason: list[0].lastError || t("banner.missingToken"),
  };
});

let escArmedKey = "";
let escArmTimer = null;

function tryCloseModalByEsc(key) {
  if (store.modalDirty[key]) {
    if (escArmedKey !== key) {
      escArmedKey = key;
      toast(t("common.escDirtyHint"), "warn");
      if (escArmTimer) clearTimeout(escArmTimer);
      escArmTimer = setTimeout(() => { escArmedKey = ""; }, 2600);
      return;
    }
    escArmedKey = "";
    if (escArmTimer) clearTimeout(escArmTimer);
  }
  store.modals[key] = false;
}

function onKeydown(e) {
  if (e.key === "Escape" && !e.defaultPrevented) {
    // Follow exact visual z-index stack: modal-top-3 -> modal-top-2 -> modal-top -> base
    const order = ["poolSpec", "ruleEditor", "poolEditor", "keyEditor", "channelEditor", "siteEditor", "updater", "settings"];
    for (const key of order) {
      if (store.modals[key]) {
        tryCloseModalByEsc(key);
        return;
      }
    }
  }
}

function onVisChange() {
  if (!document.hidden && !anyModalOpen.value) refreshStats(false, false);
}

const anyModalOpen = computed(() =>
  Boolean(
    store.modals.settings ||
      store.modals.updater ||
      store.modals.channelEditor ||
      store.modals.ruleEditor ||
      store.modals.siteEditor ||
      store.modals.poolEditor ||
      store.modals.keyEditor ||
      store.modals.poolSpec
  )
);

watch(anyModalOpen, (locked) => {
  document.documentElement.classList.toggle("modal-lock", locked);
});

let pollTimer = null;
onMounted(() => {
  refreshStats(true, true);
  pollTimer = setInterval(() => {
    if (!document.hidden && !anyModalOpen.value) refreshStats(false, false);
  }, IS_GUEST_PAGE ? 10000 : 6000);
  document.addEventListener("keydown", onKeydown);
  document.addEventListener("visibilitychange", onVisChange);
});

onBeforeUnmount(() => {
  document.documentElement.classList.remove("modal-lock");
  if (pollTimer) clearInterval(pollTimer);
  document.removeEventListener("keydown", onKeydown);
  document.removeEventListener("visibilitychange", onVisChange);
});
</script>

<template>
  <div class="ka-app" :class="{ 'is-guest': store.isGuest }">
    <TopNavbar />

    <main class="ka-main">
      <div v-if="store.page === 'overview' || store.page === 'latency' || store.page === 'events'" class="top-context-bar">
        <div class="top-context-left">
          <SegmentedTabs :modelValue="store.site" :options="siteOptions" size="sm" @update:modelValue="onSiteChange" />
        </div>
        <div v-if="store.page === 'overview' || store.page === 'latency'" class="top-context-right">
          <span class="range-plain-label mono">{{ rangeLabel }}</span>
          <SegmentedTabs v-model="store.zoomMins" :options="zoomOptions" size="xs" />
        </div>
      </div>

      <div v-if="disconnectedNotice" class="site-token-banner">
        <div style="display:flex;align-items:center;gap:8px;min-width:0;flex-wrap:wrap">
          <span class="ka-status-dot warn"></span>
          <span><strong>{{ disconnectedNotice.names }}</strong> {{ t("banner.disconnected", { reason: disconnectedNotice.reason }) }}</span>
        </div>
        <button type="button" class="ka-btn sm" @click="openSettingsForSiteToken(disconnectedNotice.target.id)">{{ t("banner.configToken") }}</button>
      </div>

      <div v-if="!store.data" class="ka-skel-wrap" aria-busy="true">
        <template v-if="store.isGuest">
          <div class="guest-status-bar" style="height:54px">
            <div class="ka-skel-line" style="width:42%"></div>
            <div class="ka-skel-line" style="width:16%"></div>
          </div>
          <div class="ov-grid guest-3">
            <div v-for="i in 3" :key="'sk_gkpi_' + i" class="ov-card" style="height:106px">
              <div class="ka-skel-line" style="width:46%"></div>
              <div class="ka-skel-val"></div>
              <div class="ka-skel-line" style="width:74%;height:9px"></div>
            </div>
          </div>
          <div class="st-panel" style="padding:14px"><div class="ka-skel-chart"></div></div>
          <div class="st-panel" style="padding:18px;display:flex;flex-direction:column;gap:12px">
            <div v-for="r in 5" :key="'sk_grow_' + r" class="ka-skel-line" style="width:100%;height:18px"></div>
          </div>
        </template>
        <template v-else>
          <div class="ov-grid">
            <div v-for="i in 4" :key="'sk_kpi_' + i" class="ov-card" style="height:108px">
              <div class="ka-skel-line" style="width:42%"></div>
              <div class="ka-skel-val"></div>
              <div class="ka-skel-line" style="width:68%;height:9px"></div>
            </div>
          </div>
          <div class="charts-grid">
            <div class="st-panel" style="padding:14px"><div class="ka-skel-chart"></div></div>
            <div class="st-panel" style="padding:14px"><div class="ka-skel-chart"></div></div>
          </div>
          <div class="st-panel" style="padding:18px;display:flex;flex-direction:column;gap:12px">
            <div v-for="r in 4" :key="'sk_row_' + r" class="ka-skel-line" style="width:100%;height:18px"></div>
          </div>
        </template>
      </div>
      <template v-else>
        <OverviewPage v-if="store.page === 'overview'" />
        <RoutesPage v-else-if="store.page === 'routes'" />
        <LatencyPage v-else-if="store.page === 'latency'" />
        <EventsPage v-else-if="store.page === 'events'" />
      </template>
    </main>

    <template v-if="!store.isGuest">
      <SettingsModal />
      <ChannelEditorModal />
      <RuleEditorModal />
      <SiteEditorModal />
      <PoolEditorModal />
      <PoolSpecModal />
      <KeyEditorModal />
      <UpdateModal />
    </template>

    <div class="toast-stack" aria-live="polite">
      <div
        v-for="item in store.toasts"
        :key="item.id"
        class="toast-card"
        :class="item.kind === 'danger' ? 'is-danger' : (item.kind === 'warn' ? 'is-warn' : '')"
        :title="t('common.dismissTip')"
        @click="dismissToast(item.id)"
      >
        <span class="ka-status-dot" :class="item.kind === 'danger' ? 'danger' : (item.kind === 'warn' ? 'warn' : '')"></span>
        <span>{{ item.msg }}</span>
      </div>
    </div>
  </div>
</template>
