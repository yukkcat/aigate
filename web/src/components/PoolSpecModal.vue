<script setup>
import { store, toast } from "../state/store";
import { t } from "../i18n";

async function copySpec() {
  try {
    await navigator.clipboard.writeText(store.settings.poolSpecText || "");
    toast(t("poolSpec.copiedToast"));
  } catch (e) {
    toast(t("poolSpec.copyFallbackToast"), "warn");
  }
}
</script>

<template>
  <div class="ka-backdrop modal-top-3" :class="{ open: store.modals.poolSpec }" @click.self="store.modals.poolSpec = false">
    <section class="ka-modal wide" role="dialog" aria-modal="true" :aria-label="t('poolSpec.ariaLabel')">
      <header class="ka-modal-head">
        <div class="ka-modal-head-left">
          <strong class="ka-modal-title">{{ t("poolSpec.title") }}</strong>
        </div>
        <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="store.modals.poolSpec = false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
        </button>
      </header>
      <div class="ka-modal-body-scroll">
        <div class="cfg-endpoint-banner" style="flex-direction:column;align-items:flex-start;gap:4px">
          <span>1. <strong>{{ t("poolSpec.point1Title") }}</strong>: {{ t("poolSpec.point1Desc") }}</span>
          <span>2. <strong>{{ t("poolSpec.point2Title") }}</strong>: {{ t("poolSpec.point2Desc") }}</span>
        </div>
        <pre class="ka-code-pre mono">{{ store.settings.poolSpecText }}</pre>
      </div>
      <footer class="ka-modal-foot-bar">
        <button type="button" class="ka-btn" @click="copySpec">{{ t("poolSpec.copyBtn") }}</button>
        <div class="ka-modal-foot-actions">
          <button type="button" class="ka-btn primary" @click="store.modals.poolSpec = false">{{ t("common.close") }}</button>
        </div>
      </footer>
    </section>
  </div>
</template>
