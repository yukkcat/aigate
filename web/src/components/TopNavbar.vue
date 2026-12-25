<script setup>
import { ref, computed, onMounted, onBeforeUnmount } from "vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import { store, BRAND_TITLE, BOOT_VERSION, BOOT_REPO_URL, buildUrl, toast, toggleTheme, refreshStats, openSettingsPage } from "../state/store";
import { t, locale, LOCALE_LIST, setLocale, getLocaleMeta } from "../i18n";

const langOpen = ref(false);
const langWrapEl = ref(null);
const logoutArmed = ref(false);
let logoutArmTimer = null;
let autoCheckTimer = null;

const ICONS = {
  grid: '<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="14" width="7" height="7" rx="1.5"/><rect x="3" y="14" width="7" height="7" rx="1.5"/></svg>',
  route: '<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><circle cx="6" cy="19" r="2.5"/><circle cx="18" cy="5" r="2.5"/><path d="M8.5 19h5a3.5 3.5 0 0 0 0-7h-3a3.5 3.5 0 0 1 0-7h5"/></svg>',
  layers: '<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><ellipse cx="12" cy="5" rx="9" ry="3"/><path d="M3 5v14c0 1.66 4 3 9 3s9-1.34 9-3V5"/><path d="M3 12c0 1.66 4 3 9 3s9-1.34 9-3"/></svg>',
  chart: '<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M3 3v18h18"/><path d="m19 9-5 5-4-4-3 3"/></svg>',
  activity: '<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><polyline points="22 12 18 12 15 21 9 3 6 12 2 12"/></svg>',
};

const navOptions = computed(() => {
  if (store.isGuest) {
    return [
      { value: "overview", label: t("nav.serviceStatus"), icon: ICONS.grid },
      { value: "latency", label: t("nav.latency"), icon: ICONS.chart },
    ];
  }
  const d = store.data;
  const h24Shrinks = Number(d?.windows?.h24?.sizeShrink || 0);
  const evCnt = h24Shrinks > 0 ? h24Shrinks : "";
  const openCbCnt = Array.isArray(d?.circuitBreakers) ? d.circuitBreakers.length : 0;
  return [
    { value: "overview", label: t("nav.overview"), icon: ICONS.grid },
    { value: "routes", label: t("nav.routes"), icon: ICONS.route, count: openCbCnt > 0 ? openCbCnt : "", countTone: openCbCnt > 0 ? "warn" : "" },
    { value: "latency", label: t("nav.latency"), icon: ICONS.chart },
    { value: "events", label: t("nav.events"), icon: ICONS.activity, count: evCnt },
  ];
});

const policyPill = computed(() => {
  const ctrl = store.data?.controls || {};
  const channels = Array.isArray(store.data?.upstreamTelemetry?.windows?.h1?.channels)
    ? store.data.upstreamTelemetry.windows.h1.channels
    : [];
  const hasRouteFb = channels.length > 0 ? channels.some((ch) => ch.hasFailover) : true;
  const fbOn = Boolean(ctrl.fallbackEnabled) && hasRouteFb;
  const cap = typeof ctrl.fallbackConcurrencyLimit === "number" ? Math.max(0, Math.floor(ctrl.fallbackConcurrencyLimit)) : 60;
  const capShort = cap > 0 ? t("nav.fbLimit", { n: cap }) : t("common.unlimited");
  return {
    on: fbOn,
    tooltip: (fbOn ? t("nav.fbOn", { cap: capShort }) : t("nav.fbOff")) + " - " + t("nav.settings"),
  };
});

const themeTitle = computed(() => t("theme." + (store.themePref || "system")));
const currentLangMeta = computed(() => getLocaleMeta(locale.value));
const updateInfo = computed(() => store.updater.info);
const githubRepoUrl = computed(() => updateInfo.value?.repoUrl || BOOT_REPO_URL);
const currentVerText = computed(() => {
  const v = store.data?.buildId || store.data?.version || BOOT_VERSION || "";
  return v ? `v${String(v).replace(/^v/i, "")}` : "--";
});
const verLabel = computed(() => {
  if (updateInfo.value?.hasUpdate && updateInfo.value?.latestVersion) {
    return `${currentVerText.value} -> v${String(updateInfo.value.latestVersion).replace(/^v/i, "")}`;
  }
  return currentVerText.value;
});
const updateTooltip = computed(() => {
  if (updateInfo.value?.hasUpdate && updateInfo.value?.latestVersion) {
    return t("nav.updateAvailable", {
      latest: `v${String(updateInfo.value.latestVersion).replace(/^v/i, "")}`,
      current: currentVerText.value,
    });
  }
  return t("nav.checkUpdateTip");
});

async function silentCheckUpdate() {
  if (store.updater.loading || store.isGuest) return;
  try {
    const r = await fetch(buildUrl("/ops/check-update"), { cache: "no-store" });
    const d = await r.json().catch(() => null);
    if (d && typeof d === "object") {
      store.updater.info = d;
      try {
        sessionStorage.setItem("aigate_upd_check_ts", String(Date.now()));
        if (d.ok) {
          sessionStorage.setItem("aigate_upd_check_res", JSON.stringify(d));
        } else {
          sessionStorage.removeItem("aigate_upd_check_res");
        }
      } catch (e) {}
    }
  } catch (e) {}
}

function openUpdateCenter() {
  store.modals.updater = true;
}

function pickLocale(code) {
  setLocale(code);
  langOpen.value = false;
}

function onDocClick(ev) {
  if (!langOpen.value) return;
  if (langWrapEl.value && !langWrapEl.value.contains(ev.target)) {
    langOpen.value = false;
  }
}

function onDocKeydown(ev) {
  if (ev.key === "Escape" && langOpen.value) {
    ev.preventDefault();
    ev.stopPropagation();
    langOpen.value = false;
  }
}

onMounted(() => {
  document.addEventListener("click", onDocClick);
  document.addEventListener("keydown", onDocKeydown, true);
  if (!store.isGuest) {
    try {
      const cachedRaw = sessionStorage.getItem("aigate_upd_check_res");
      const cachedTs = Number(sessionStorage.getItem("aigate_upd_check_ts") || 0);
      const cachedObj = cachedRaw ? JSON.parse(cachedRaw) : null;
      const liveVer = String(store.data?.buildId || store.data?.version || BOOT_VERSION || "").replace(/^v/i, "");
      const cachedVer = String(cachedObj?.currentVersion || "").replace(/^v/i, "");
      const verMatches = Boolean(liveVer && cachedVer && liveVer === cachedVer);
      if (cachedObj && verMatches && Date.now() - cachedTs < 30 * 60 * 1000) {
        store.updater.info = cachedObj;
      } else {
        if (cachedRaw && !verMatches) sessionStorage.removeItem("aigate_upd_check_res");
        autoCheckTimer = setTimeout(() => { silentCheckUpdate(); }, 2500);
      }
    } catch (e) {}
  }
});

onBeforeUnmount(() => {
  document.removeEventListener("click", onDocClick);
  document.removeEventListener("keydown", onDocKeydown, true);
  if (autoCheckTimer) clearTimeout(autoCheckTimer);
  if (logoutArmTimer) clearTimeout(logoutArmTimer);
});

function toggleSettingsPage() {
  if (store.modals.settings) {
    store.modals.settings = false;
    return;
  }
  openSettingsPage();
}

function selectPage(pageVal) {
  if (store.page !== pageVal) {
    store.page = pageVal;
    window.scrollTo({ top: 0, behavior: "instant" });
  }
}

async function logout() {
  if (!logoutArmed.value) {
    logoutArmed.value = true;
    toast(t("nav.logoutConfirmToast"), "warn");
    if (logoutArmTimer) clearTimeout(logoutArmTimer);
    logoutArmTimer = setTimeout(() => { logoutArmed.value = false; }, 3200);
    return;
  }
  logoutArmed.value = false;
  try {
    await fetch("/ops/logout", { method: "POST" });
  } catch (e) {}
  location.reload();
}
</script>

<template>
  <header class="ka-navbar" :class="{ 'is-guest-nav': store.isGuest }">
    <div class="ka-navbar-inner">
      <div class="ka-brand">
        <div v-if="store.isGuest || !githubRepoUrl" class="ka-brand-link">
          <svg class="ka-brand-logo" viewBox="0 0 72 72" width="22" height="22" role="img" :aria-label="BRAND_TITLE">
            <path class="ka-logo-big" d="M36.00 3.00 L45.71 23.44 L39.61 36.28 L36.00 28.68 L16.85 69.00 L4.65 69.00 Z" />
            <path class="ka-logo-small" d="M48.59 29.50 L67.35 69.00 L56.75 69.00 L48.59 51.82 L40.43 69.00 L29.83 69.00 Z" />
          </svg>
          <span class="ka-brand-title">{{ BRAND_TITLE }}</span>
        </div>
        <a
          v-else
          class="ka-brand-link"
          :href="githubRepoUrl"
          target="_blank"
          rel="noopener noreferrer"
          :title="t('nav.githubRepo')"
        >
          <svg class="ka-brand-logo" viewBox="0 0 72 72" width="22" height="22" role="img" :aria-label="BRAND_TITLE">
            <path class="ka-logo-big" d="M36.00 3.00 L45.71 23.44 L39.61 36.28 L36.00 28.68 L16.85 69.00 L4.65 69.00 Z" />
            <path class="ka-logo-small" d="M48.59 29.50 L67.35 69.00 L56.75 69.00 L48.59 51.82 L40.43 69.00 L29.83 69.00 Z" />
          </svg>
          <span class="ka-brand-title">{{ BRAND_TITLE }}</span>
        </a>
        <span v-if="store.isGuest" class="ka-badge ok" style="height:22px;padding:0 9px;font-size:11px">
          <span class="tag-dot"></span>{{ t("nav.liveStatus") }}
        </span>
        <button
          v-else
          type="button"
          class="ka-ver-pill ka-ver-btn mono"
          :class="{ 'has-update': Boolean(updateInfo?.hasUpdate) }"
          :title="updateTooltip"
          @click="openUpdateCenter"
        >
          <span v-if="updateInfo?.hasUpdate" class="ka-upd-dot"></span>
          <span>{{ verLabel }}</span>
        </button>
      </div>

      <nav class="ka-nav-center" :aria-label="t('nav.mainAria')">
        <SegmentedTabs v-model="store.page" :options="navOptions" />
      </nav>

      <div class="ka-nav-right">
        <button type="button" class="ka-ghost-icon" :title="t('common.refresh')" @click="refreshStats(true, true)">
          <svg :class="{ spin: store.refreshing }" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16"/><path d="M16 16h5v5"/></svg>
        </button>

        <button type="button" class="ka-ghost-icon" :title="themeTitle" @click="toggleTheme">
          <svg v-if="store.themePref === 'system'" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8"/><path d="M12 17v4"/></svg>
          <svg v-else-if="store.themePref === 'light'" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2"/><path d="M12 20v2"/><path d="m4.93 4.93 1.41 1.41"/><path d="m17.66 17.66 1.41 1.41"/><path d="M2 12h2"/><path d="M20 12h2"/><path d="m6.34 17.66-1.41 1.41"/><path d="m19.07 4.93-1.41 1.41"/></svg>
          <svg v-else width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/></svg>
        </button>

        <div ref="langWrapEl" class="ka-lang-wrap">
          <button
            type="button"
            class="ka-ghost-icon"
            :class="{ 'is-open': langOpen }"
            :title="`${t('lang.switchTip')} (${currentLangMeta.label})`"
            :aria-label="t('lang.switchTip')"
            :aria-expanded="langOpen"
            aria-haspopup="listbox"
            @click.stop="langOpen = !langOpen"
          >
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20"/><path d="M2 12h20"/></svg>
          </button>
          <div v-if="langOpen" class="ka-lang-popover" role="listbox" :aria-label="t('lang.switchTip')">
            <button
              v-for="item in LOCALE_LIST"
              :key="item.code"
              type="button"
              role="option"
              class="ka-sel-opt"
              :class="{ 'is-selected': locale === item.code }"
              :aria-selected="locale === item.code"
              @click="pickLocale(item.code)"
            >
              <span>{{ item.label }}</span>
              <svg v-if="locale === item.code" width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg>
            </button>
          </div>
        </div>

        <template v-if="!store.isGuest">
          <button
            type="button"
            class="ka-keyring-pill"
            :class="{ 'is-active': store.modals.settings }"
            :title="policyPill.tooltip"
            @click="toggleSettingsPage"
          >
            <span class="ka-status-dot" :class="{ muted: !policyPill.on }"></span>
            <span>{{ t("nav.settingsShort") }}</span>
          </button>

          <button
            type="button"
            class="ka-ghost-icon"
            :class="{ 'is-danger-armed': logoutArmed }"
            :title="logoutArmed ? t('nav.logoutConfirmTip') : t('common.logout')"
            @click="logout"
          >
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/><polyline points="16 17 21 12 16 7"/><line x1="21" x2="9" y1="12" y2="12"/></svg>
          </button>
        </template>
      </div>
    </div>
  </header>

  <!-- Mobile Bottom Navigation (Header-Unified Frosted Bar + Capsule SegmentedTabs, <= 820px) -->
  <nav class="ios-tabbar" :class="{ 'is-guest-tabs': store.isGuest }" :aria-label="t('nav.mainAria')">
    <div class="ios-tabbar-inner">
      <SegmentedTabs
        :modelValue="store.page"
        :options="navOptions"
        block
        @update:modelValue="selectPage"
      />
    </div>
  </nav>
</template>
