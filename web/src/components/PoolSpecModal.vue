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
        <strong style="font-size:15px;letter-spacing:-0.015em">{{ t("poolSpec.title") }}</strong>
        <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="store.modals.poolSpec = false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
        </button>
      </header>
      <div class="ka-modal-scroll">
        <div style="font-size:12.5px;color:var(--st-text-2);line-height:1.6">
          1. <strong>{{ t("poolSpec.point1Title") }}</strong>: {{ t("poolSpec.point1Desc") }}<br />
          2. <strong>{{ t("poolSpec.point2Title") }}</strong>: {{ t("poolSpec.point2Desc") }}
        </div>
        <pre class="ka-code-pre mono">{{ store.settings.poolSpecText }}</pre>
        <div class="ka-modal-foot between">
          <button type="button" class="ka-btn" @click="copySpec">{{ t("poolSpec.copyBtn") }}</button>
          <button type="button" class="ka-btn primary" @click="store.modals.poolSpec = false">{{ t("common.close") }}</button>
        </div>
      </div>
    </section>
  </div>
</template>
