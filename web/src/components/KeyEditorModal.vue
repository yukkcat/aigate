<script setup>
import { ref, computed, watch } from "vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import CustomSelect from "./CustomSelect.vue";
import { store, toast, postGatewayKeyAction } from "../state/store";
import { t } from "../i18n";

const editId = ref("");
const name = ref("");
const keyMode = ref("auto");
const customKey = ref("");
const maskedKey = ref("");
const hasExistingKey = ref(false);
const enabled = ref(true);
const site = ref("");
const defaultRoute = ref("");
const allRoutesAllowed = ref(true);
const selectedRoutes = ref([]);
const allowedModelsText = ref("");
const maxInflight = ref(0);
const saving = ref(false);
const baseline = ref("");

function snapshotForm() {
  return JSON.stringify({
    name: name.value,
    keyMode: keyMode.value,
    customKey: customKey.value,
    enabled: enabled.value,
    site: site.value,
    defaultRoute: defaultRoute.value,
    allRoutesAllowed: allRoutesAllowed.value,
    selectedRoutes: [...selectedRoutes.value].sort(),
    allowedModelsText: allowedModelsText.value,
    maxInflight: Number(maxInflight.value || 0),
  });
}

const brandSlug = computed(() => store.settings.data?.gatewayAuth?.brandSlug || "aigate");

const keyModeOptions = computed(() => {
  if (editId.value) {
    return [
      { value: "keep", label: t("gwKeys.modeKeepExisting") },
      { value: "auto", label: t("gwKeys.modeRegenerate") },
      { value: "custom", label: t("gwKeys.modeCustomKey") },
    ];
  }
  return [
    { value: "auto", label: t("gwKeys.modeAutoGenerate") },
    { value: "custom", label: t("gwKeys.modeCustomKey") },
  ];
});

const availableRoutes = computed(() => {
  const drafts = Array.isArray(store.settings.draftRoutes) ? store.settings.draftRoutes : [];
  if (drafts.length) return drafts;
  return Array.isArray(store.settings.data?.routes) ? store.settings.data.routes : [];
});

const siteSelectOptions = computed(() => {
  const opts = [{ value: "", label: t("gwKeys.siteAutoDetect") }];
  const mon = Array.isArray(store.settings.data?.monitorSites)
    ? store.settings.data.monitorSites
    : (Array.isArray(store.data?.monitorSites) ? store.data.monitorSites : []);
  const seen = new Set();
  for (const s of mon) {
    if (s && s.id && !seen.has(s.id)) {
      seen.add(s.id);
      opts.push({ value: s.id, label: `${s.name || s.id} (${s.id})` });
    }
  }
  for (const fallbackId of ["dedicated", "api"]) {
    if (!seen.has(fallbackId)) {
      opts.push({ value: fallbackId, label: fallbackId });
    }
  }
  return opts;
});

const defaultRouteOptions = computed(() => {
  const opts = [{ value: "", label: t("gwKeys.defaultRouteAuto") }];
  for (const r of availableRoutes.value) {
    if (!r || !r.prefix) continue;
    if (!allRoutesAllowed.value && selectedRoutes.value.length && !selectedRoutes.value.includes(r.prefix)) {
      continue;
    }
    opts.push({
      value: r.prefix,
      label: r.label ? `${r.label} (${r.prefix})` : r.prefix,
    });
  }
  return opts;
});

watch(
  () => [store.modals.keyEditor, store.settings.editingKey],
  ([isOpen, k]) => {
    if (!isOpen) return;
    saving.value = false;
    if (k && k.id) {
      editId.value = k.id;
      name.value = k.name || "";
      keyMode.value = "keep";
      customKey.value = "";
      maskedKey.value = k.maskedKey || "";
      hasExistingKey.value = Boolean(k.hasKey);
      enabled.value = k.enabled !== false;
      site.value = k.site || "";
      defaultRoute.value = k.defaultRoute || "";
      const ar = Array.isArray(k.allowedRoutes) ? k.allowedRoutes : ["*"];
      if (!ar.length || ar.includes("*")) {
        allRoutesAllowed.value = true;
        selectedRoutes.value = [];
      } else {
        allRoutesAllowed.value = false;
        selectedRoutes.value = [...ar];
      }
      allowedModelsText.value = Array.isArray(k.allowedModels) ? k.allowedModels.join(", ") : "";
      maxInflight.value = Number(k.maxInflight || 0);
    } else {
      editId.value = "";
      name.value = "";
      keyMode.value = "auto";
      customKey.value = "";
      maskedKey.value = "";
      hasExistingKey.value = false;
      enabled.value = true;
      site.value = "";
      defaultRoute.value = "";
      allRoutesAllowed.value = true;
      selectedRoutes.value = [];
      allowedModelsText.value = "";
      maxInflight.value = 0;
    }
    baseline.value = snapshotForm();
  },
  { immediate: true }
);

const isDirty = computed(() => Boolean(baseline.value) && snapshotForm() !== baseline.value);
const hasUnsavedChanges = computed(() =>
  editId.value ? isDirty.value : Boolean(name.value.trim() || customKey.value.trim() || allowedModelsText.value.trim())
);

watch(
  () => [store.modals.keyEditor, hasUnsavedChanges.value],
  ([open, dirty]) => {
    store.modalDirty.keyEditor = Boolean(open && dirty);
  },
  { immediate: true }
);

function toggleRouteSelection(prefix) {
  const idx = selectedRoutes.value.indexOf(prefix);
  if (idx >= 0) {
    selectedRoutes.value.splice(idx, 1);
    if (defaultRoute.value === prefix) defaultRoute.value = "";
  } else {
    selectedRoutes.value.push(prefix);
  }
}

function onBackdropClick() {
  if (hasUnsavedChanges.value) {
    toast(t("common.unsavedBackdropHint"), "warn");
    return;
  }
  store.modals.keyEditor = false;
}

async function submit() {
  const cleanName = name.value.trim();
  if (!cleanName) {
    toast(t("gwKeys.errNameRequired"), "warn");
    return;
  }
  if (keyMode.value === "custom" && customKey.value.trim().length < 12) {
    toast(t("gwKeys.errKeyTooShort"), "warn");
    return;
  }
  if (!allRoutesAllowed.value && selectedRoutes.value.length === 0) {
    toast(t("gwKeys.errRoutesRequired"), "warn");
    return;
  }
  const models = allowedModelsText.value
    .split(/[,\n]/)
    .map((s) => s.trim())
    .filter(Boolean);

  saving.value = true;
  const payload = {
    action: "save",
    generate: keyMode.value === "auto",
    keyEntry: {
      id: editId.value || "",
      name: cleanName,
      key: keyMode.value === "custom" ? customKey.value.trim() : "",
      enabled: Boolean(enabled.value),
      site: site.value,
      defaultRoute: defaultRoute.value,
      allowedRoutes: allRoutesAllowed.value ? ["*"] : selectedRoutes.value,
      allowedModels: models,
      maxInflight: Math.max(0, Math.floor(Number(maxInflight.value) || 0)),
    },
  };
  const ok = await postGatewayKeyAction(
    payload,
    editId.value ? t("gwKeys.savedToast") : t("gwKeys.createdToast")
  );
  saving.value = false;
  if (ok) {
    store.modals.keyEditor = false;
  }
}
</script>

<template>
  <div class="ka-backdrop modal-top" :class="{ open: store.modals.keyEditor }" @click.self="onBackdropClick">
    <section class="ka-modal" role="dialog" aria-modal="true" :aria-label="t('gwKeys.modalAria')">
      <header class="ka-modal-head">
        <div class="ka-modal-head-left">
          <strong class="ka-modal-title">{{ editId ? t("gwKeys.titleEdit") : t("gwKeys.titleAdd") }}</strong>
          <span v-if="editId && isDirty" class="ka-badge warn" style="height:20px;padding:0 8px;font-size:10.5px">
            <span class="tag-dot"></span>{{ t("common.unsavedChanges") }}
          </span>
        </div>
        <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="store.modals.keyEditor = false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
        </button>
      </header>

      <div v-if="store.modals.keyEditor" class="ka-modal-body-scroll">
        <div class="cfg-endpoint-banner">
          {{ t("gwKeys.modalIntro", { prefix: `sk-${brandSlug}-...` }) }}
        </div>

        <div class="ka-switch-group">
          <div class="cfg-card-body">
            <div class="ka-form-grid">
              <div class="ka-field full">
                <label>{{ t("gwKeys.nameLabel") }}</label>
                <input v-model="name" class="ka-input" type="text" :placeholder="t('gwKeys.namePh')" />
              </div>

              <div class="ka-field full">
                <label>
                  {{ t("gwKeys.secretLabel") }}
                  <span v-if="hasExistingKey && maskedKey" class="ka-badge mono" style="margin-left:6px;height:18px;padding:0 6px;font-size:10.5px">{{ maskedKey }}</span>
                </label>
                <SegmentedTabs v-model="keyMode" :options="keyModeOptions" size="sm" block />
                <input
                  v-if="keyMode === 'custom'"
                  v-model="customKey"
                  class="ka-input mono"
                  style="margin-top:8px"
                  type="text"
                  autocomplete="off"
                  :placeholder="`sk-${brandSlug}-...`"
                />
              </div>

              <div class="ka-field">
                <label>{{ t("gwKeys.siteLabel") }}</label>
                <CustomSelect v-model="site" :options="siteSelectOptions" block />
              </div>

              <div class="ka-field">
                <label>{{ t("gwKeys.maxInflightLabel") }}</label>
                <input v-model.number="maxInflight" class="ka-input mono" type="number" min="0" max="10000" placeholder="0" />
              </div>

              <div class="ka-field full">
                <label>{{ t("gwKeys.allowedRoutesLabel") }}</label>
                <div style="display:flex;flex-wrap:wrap;gap:6px;margin-top:2px">
                  <button
                    type="button"
                    class="choice-chip is-compact"
                    :class="{ 'is-on': allRoutesAllowed }"
                    @click="allRoutesAllowed = true"
                  >
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ t("gwKeys.allRoutesStar") }}</span>
                  </button>
                  <button
                    type="button"
                    class="choice-chip is-compact"
                    :class="{ 'is-on': !allRoutesAllowed }"
                    @click="allRoutesAllowed = false"
                  >
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ t("gwKeys.selectedRoutesOnly") }}</span>
                  </button>
                </div>
                <div v-if="!allRoutesAllowed" style="display:flex;flex-wrap:wrap;gap:6px;margin-top:8px">
                  <button
                    v-for="r in availableRoutes"
                    :key="r.prefix"
                    type="button"
                    class="choice-chip is-compact mono"
                    :class="{ 'is-on': selectedRoutes.includes(r.prefix) }"
                    @click="toggleRouteSelection(r.prefix)"
                  >
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ r.label ? `${r.label} (${r.prefix})` : r.prefix }}</span>
                  </button>
                </div>
              </div>

              <div class="ka-field full">
                <label>{{ t("gwKeys.defaultRouteLabel") }}</label>
                <CustomSelect v-model="defaultRoute" :options="defaultRouteOptions" block />
              </div>

              <div class="ka-field full">
                <label>{{ t("gwKeys.allowedModelsLabel") }}</label>
                <input
                  v-model="allowedModelsText"
                  class="ka-input mono"
                  type="text"
                  :placeholder="t('gwKeys.allowedModelsPh')"
                />
              </div>
            </div>
          </div>
        </div>

        <div class="ka-switch-card" style="margin-top:10px">
          <div class="ka-switch-info">
            <strong>{{ t("gwKeys.enableKeyTitle") }}</strong>
            <small>{{ t("gwKeys.enableKeyDesc") }}</small>
          </div>
          <div class="ka-switch-acts">
            <label class="ka-switch">
              <input v-model="enabled" type="checkbox" />
              <span class="ka-slider"></span>
            </label>
          </div>
        </div>
      </div>

      <footer class="ka-modal-foot-bar">
        <div class="ka-modal-foot-actions">
          <button type="button" class="ka-btn" @click="store.modals.keyEditor = false">{{ t("common.cancel") }}</button>
          <button type="button" class="ka-btn primary" :disabled="saving" @click="submit">{{ saving ? t("common.saving") : t("common.save") }}</button>
        </div>
      </footer>
    </section>
  </div>
</template>
