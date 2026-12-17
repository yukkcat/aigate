<script setup>
import { ref, computed, watch } from "vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import { store, toast, postSettingsSection } from "../state/store";
import { t } from "../i18n";

const editId = ref("");
const siteProvider = ref("new-api");
const siteName = ref("");
const siteUid = ref("1");
const siteOrigin = ref("");
const siteToken = ref("");
const hasExistingToken = ref(false);
const saving = ref(false);

const providerOptions = [
  { value: "new-api", label: "New-API" },
  { value: "sub2api", label: "Sub2API" },
];
const isSub2Api = computed(() => siteProvider.value === "sub2api");

watch(() => [store.modals.siteEditor, store.settings.editingSite], ([isOpen, s]) => {
  if (!isOpen) return;
  saving.value = false;
  if (s) {
    editId.value = s.id || "";
    siteProvider.value = s.provider === "sub2api" ? "sub2api" : "new-api";
    siteName.value = s.name || "";
    siteUid.value = s.userId || "1";
    siteOrigin.value = s.origin || "";
    siteToken.value = "";
    hasExistingToken.value = Boolean(s.hasAccessToken);
  } else {
    editId.value = "";
    siteProvider.value = "new-api";
    siteName.value = "";
    siteUid.value = "1";
    siteOrigin.value = "";
    siteToken.value = "";
    hasExistingToken.value = false;
  }
}, { immediate: true });

async function submit() {
  const name = siteName.value.trim();
  const origin = siteOrigin.value.trim();
  const uid = siteUid.value.trim() || "1";
  const tok = siteToken.value.trim();
  const prov = siteProvider.value === "sub2api" ? "sub2api" : "new-api";
  if (!name) {
    toast(t("siteModal.errNameRequired"), "warn");
    return;
  }
  if (!origin) {
    toast(t("siteModal.errOriginRequired"), "warn");
    return;
  }
  saving.value = true;
  const payload = editId.value
    ? { section: "sources", siteAction: "update", siteId: editId.value, siteProvider: prov, siteName: name, siteOrigin: origin, siteUserId: uid, siteAccessToken: tok }
    : { section: "sources", siteAction: "add", siteProvider: prov, siteName: name, siteOrigin: origin, siteUserId: uid, siteAccessToken: tok };
  const ok = await postSettingsSection(payload, t("common.saved"));
  saving.value = false;
  if (ok) {
    store.modals.siteEditor = false;
  }
}
</script>

<template>
  <div class="ka-backdrop modal-top" :class="{ open: store.modals.siteEditor }" @click.self="store.modals.siteEditor = false">
    <section class="ka-modal" role="dialog" aria-modal="true" :aria-label="t('siteModal.ariaLabel')">
      <header class="ka-modal-head">
        <strong style="font-size:15px;letter-spacing:-0.015em">{{ editId ? t("siteModal.titleEdit") : t("siteModal.titleAdd") }}</strong>
        <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="store.modals.siteEditor = false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
        </button>
      </header>
      <div v-if="store.modals.siteEditor" class="ka-modal-body-scroll">
        <div class="ka-field">
          <label>{{ t("siteModal.providerLabel") }}</label>
          <SegmentedTabs v-model="siteProvider" :options="providerOptions" size="sm" block />
        </div>
        <div v-if="isSub2Api" style="font-size:12px;color:var(--st-text-3);line-height:1.5">
          {{ t("siteModal.sub2IntroPrefix") }} <code class="mono">usage.read</code>, <code class="mono">groups.read</code>, <code class="mono">ops.read</code> &amp; <code class="mono">ops.errors.read</code>{{ t("siteModal.sub2IntroSuffix") }}
        </div>
        <div v-else style="font-size:12px;color:var(--st-text-3);line-height:1.5">
          {{ t("siteModal.introPrefix") }} <code class="mono">log:read</code> &amp; <code class="mono">group:read</code>{{ t("siteModal.introSuffix") }}
        </div>
        <div class="ka-form-grid">
          <div class="ka-field" :class="{ full: isSub2Api }">
            <label>{{ t("siteModal.nameLabel") }}</label>
            <input v-model="siteName" class="ka-input" type="text" :placeholder="t('siteModal.namePh')" />
          </div>
          <div v-if="!isSub2Api" class="ka-field">
            <label>{{ t("siteModal.uidLabel") }}</label>
            <input v-model="siteUid" class="ka-input mono" type="text" placeholder="1" />
          </div>
          <div class="ka-field full">
            <label>{{ t("siteModal.originLabel") }}</label>
            <input v-model="siteOrigin" class="ka-input mono" type="text" :placeholder="isSub2Api ? t('siteModal.sub2OriginPh') : t('siteModal.originPh')" />
          </div>
          <div class="ka-field full">
            <label>{{ isSub2Api ? t("siteModal.sub2TokenLabel") : t("siteModal.tokenLabel") }}</label>
            <input
              v-model="siteToken"
              class="ka-input mono"
              type="password"
              autocomplete="new-password"
              :placeholder="hasExistingToken ? t('settings.feishuWebhookConfigured') : (isSub2Api ? t('siteModal.sub2TokenPh') : t('siteModal.tokenPh'))"
            />
          </div>
        </div>
      </div>
      <footer class="ka-modal-foot-bar">
        <div class="ka-modal-foot-actions">
          <button type="button" class="ka-btn" @click="store.modals.siteEditor = false">{{ t("common.cancel") }}</button>
          <button type="button" class="ka-btn primary" :disabled="saving" @click="submit">{{ saving ? t("common.saving") : t("common.save") }}</button>
        </div>
      </footer>
    </section>
  </div>
</template>
