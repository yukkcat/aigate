<script setup>
import { ref, computed, watch } from "vue";
import CustomSelect from "./CustomSelect.vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import { store, buildUrl, toast, postPoolAction } from "../state/store";
import { fmtNum } from "../utils/format";
import { t } from "../i18n";

const isEdit = ref(false);
const editId = ref("");
const poolName = ref("");
const poolSite = ref("shared");
const poolProvider = ref("new-api");
const poolDisplay = ref("");
const poolOrigin = ref("");
const poolKey = ref("");
const apiUserId = ref("");
const poolPriority = ref(100);
const lowBalanceUsd = ref(10);
const allowedModelsText = ref("");
const modelMapText = ref("");
const relayOrigin = ref("");
const relayKey = ref("");
const hasExistingAuthKey = ref(false);
const hasExistingRelayKey = ref(false);
const showRelayFields = ref(false);
const showCustomAdv = ref(false);
const submitting = ref(false);
const poolEnabled = ref(true);
const confirmDeleteArmed = ref(false);

// Unified Account Pool Custom Mapping: Auto-detect vs Custom Mapping ([Visual | JSON] + Live Preview)
const useCustomMapping = ref(false);
const mappingEditorMode = ref("visual");
const mappingJsonText = ref("");
const mappingJsonError = ref("");

const customAuthHeader = ref("");
const customExtraHeadersText = ref("");
const customHealthyPath = ref("");
const customAvailSlotsPath = ref("");
const customBadgePath = ref("");
const customBadgeText = ref("");
const customProgressLabel = ref("");
const customProgressTotalPath = ref("");
const customProgressSegsText = ref("");
const customRowsPath = ref("");
const customRowTitlePath = ref("");
const customRowRightPath = ref("");
const customFooterLeft = ref("");
const customMetrics = ref([]);

// Live Probe & Preview state
const previewing = ref(false);
const previewRes = ref(null);
const showRawJson = ref(false);

const mappingModeOpts = computed(() => [
  { value: "visual", label: t("poolModal.modeVisual") },
  { value: "json", label: t("poolModal.modeJson") },
]);

const toneOpts = computed(() => [
  { value: "", label: t("poolModal.toneDefault"), dot: "var(--st-text-3)" },
  { value: "ok", label: t("poolModal.toneOk"), dot: "var(--st-ok)" },
  { value: "warn", label: t("poolModal.toneWarn"), dot: "var(--st-warn)" },
  { value: "danger", label: t("poolModal.toneDanger"), dot: "var(--st-danger)" },
  { value: "info", label: t("poolModal.toneInfo"), dot: "var(--st-info)" },
  { value: "purple", label: t("poolModal.tonePurple"), dot: "var(--st-purple)" },
]);

const mappingPresets = computed(() => {
  const list = store.settings.data?.poolMappingPresets;
  return Array.isArray(list) ? list : [];
});

function toneColorVar(tone) {
  switch (tone) {
    case "ok": return "var(--st-ok)";
    case "warn": return "var(--st-warn)";
    case "danger": return "var(--st-danger)";
    case "info": return "var(--st-info, #60a5fa)";
    case "purple": return "var(--st-purple)";
    default: return "var(--st-text)";
  }
}

function makeMetricRow(m = {}) {
  return {
    _k: "m_" + Math.random().toString(36).slice(2, 8),
    label: String(m.label || ""),
    path: String(m.path || ""),
    subPath: String(m.subPath || ""),
    subText: String(m.subText || ""),
    prefix: String(m.prefix || ""),
    suffix: String(m.suffix || ""),
    scale: m.scale != null && m.scale !== "" ? String(m.scale) : "",
    decimals: m.decimals != null && m.decimals !== "" ? String(m.decimals) : "",
    tone: String(m.tone || ""),
  };
}

function addCustomMetric() {
  customMetrics.value.push(makeMetricRow());
}

function removeCustomMetric(idx) {
  customMetrics.value.splice(idx, 1);
}

function serializeExtraHeaders(obj) {
  if (!obj || typeof obj !== "object") return "";
  return Object.entries(obj).map(([k, v]) => `${k}=${v}`).join(", ");
}

function parseExtraHeaders(raw) {
  const out = {};
  for (const seg of String(raw || "").split(/[,;\n，；]+/)) {
    const tSeg = seg.trim();
    if (!tSeg) continue;
    const m = tSeg.match(/^([^:=]+)\s*[:=]\s*(.+)$/);
    if (m && m[1].trim() && m[2].trim()) out[m[1].trim()] = m[2].trim();
  }
  return out;
}

function serializeSegs(segs) {
  if (!Array.isArray(segs)) return "";
  return segs.map((s) => `${s.label || ""}:${s.path || ""}:${s.tone || "ok"}`).join(", ");
}

function parseSegs(raw) {
  const out = [];
  for (const seg of String(raw || "").split(/[,;\n，；]+/)) {
    const tSeg = seg.trim();
    if (!tSeg) continue;
    const parts = tSeg.split(":").map((x) => x.trim());
    if (parts.length >= 2 && parts[0] && parts[1]) {
      out.push({ label: parts[0], path: parts[1], tone: parts[2] || "ok" });
    }
  }
  return out;
}

function buildMappingFromVisual() {
  return {
    authHeader: customAuthHeader.value.trim(),
    extraHeaders: parseExtraHeaders(customExtraHeadersText.value),
    healthyPath: customHealthyPath.value.trim(),
    availableSlotsPath: customAvailSlotsPath.value.trim(),
    badgePath: customBadgePath.value.trim(),
    badgeText: customBadgeText.value.trim(),
    progressLabel: customProgressLabel.value.trim(),
    progressTotalPath: customProgressTotalPath.value.trim(),
    progressSegments: parseSegs(customProgressSegsText.value),
    metrics: customMetrics.value
      .filter((m) => m.label.trim() && m.path.trim())
      .map((m) => {
        const sc = m.scale !== "" && Number.isFinite(Number(m.scale)) ? Number(m.scale) : null;
        const dec = m.decimals !== "" && Number.isFinite(Number(m.decimals))
          ? Math.max(0, Math.min(6, Math.floor(Number(m.decimals))))
          : null;
        return {
          label: m.label.trim(),
          path: m.path.trim(),
          subPath: m.subPath.trim(),
          subText: m.subText.trim(),
          prefix: m.prefix,
          suffix: m.suffix,
          scale: sc,
          decimals: dec,
          tone: m.tone || "",
        };
      }),
    rowsPath: customRowsPath.value.trim(),
    rowTitlePath: customRowTitlePath.value.trim(),
    rowRightPath: customRowRightPath.value.trim(),
    footerLeft: customFooterLeft.value.trim(),
  };
}

function loadMappingIntoVisual(cm = {}) {
  customAuthHeader.value = cm.authHeader || "";
  customExtraHeadersText.value = serializeExtraHeaders(cm.extraHeaders);
  customHealthyPath.value = cm.healthyPath || "";
  customAvailSlotsPath.value = cm.availableSlotsPath || "";
  customBadgePath.value = cm.badgePath || "";
  customBadgeText.value = cm.badgeText || "";
  customProgressLabel.value = cm.progressLabel || "";
  customProgressTotalPath.value = cm.progressTotalPath || "";
  customProgressSegsText.value = serializeSegs(cm.progressSegments);
  customRowsPath.value = cm.rowsPath || "";
  customRowTitlePath.value = cm.rowTitlePath || "";
  customRowRightPath.value = cm.rowRightPath || "";
  customFooterLeft.value = cm.footerLeft || "";
  customMetrics.value = Array.isArray(cm.metrics) && cm.metrics.length
    ? cm.metrics.map((m) => makeMetricRow(m))
    : [makeMetricRow({ label: t("poolModal.defaultMetricLabel"), path: "data.active", tone: "ok" })];
  showCustomAdv.value = Boolean(
    cm.authHeader || customExtraHeadersText.value || cm.healthyPath || cm.availableSlotsPath
    || customProgressSegsText.value || cm.rowsPath
  );
}

function syncVisualToJsonText() {
  mappingJsonError.value = "";
  mappingJsonText.value = JSON.stringify(buildMappingFromVisual(), null, 2);
}

function syncJsonTextToVisual() {
  const raw = mappingJsonText.value.trim();
  if (!raw) {
    mappingJsonError.value = "";
    return true;
  }
  try {
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      mappingJsonError.value = t("poolModal.errJsonTopObj");
      return false;
    }
    mappingJsonError.value = "";
    loadMappingIntoVisual(parsed);
    return true;
  } catch (err) {
    mappingJsonError.value = t("poolModal.errJsonSyntax", { err: err.message });
    return false;
  }
}

watch(mappingEditorMode, (next, prev) => {
  if (next === "json" && prev === "visual") {
    syncVisualToJsonText();
  } else if (next === "visual" && prev === "json") {
    syncJsonTextToVisual();
  }
});

function formatJsonNow() {
  if (syncJsonTextToVisual()) {
    syncVisualToJsonText();
    toast(t("poolModal.jsonFormattedToast"));
  }
}

function applyCustomPreset(presetObj) {
  if (presetObj && presetObj.mapping) {
    loadMappingIntoVisual(presetObj.mapping);
    syncVisualToJsonText();
  }
}

const siteOpts = computed(() => {
  const sites = store.settings.data?.monitorSites || store.data?.monitorSites || [];
  const list = sites.map((s) => ({ value: s.id, label: s.name || s.id }));
  if (!list.length) list.push({ value: "dedicated", label: t("poolModal.defaultPrimarySite") });
  list.push({ value: "shared", label: t("common.sharedSites") });
  return list;
});

const providerOpts = computed(() => [
  { value: "new-api", label: t("poolModal.provNewApi") },
  { value: "sub2api", label: t("poolModal.provSub2Api") },
  { value: "relay-only", label: t("poolModal.provRelayOnly") },
  { value: "pool", label: t("poolModal.provSelfPool") },
]);

const isRelayOnly = computed(() => poolProvider.value === "relay-only");
const isBalanceProvider = computed(() => poolProvider.value === "new-api" || poolProvider.value === "sub2api");
const isRelayUpstream = computed(() => isRelayOnly.value || isBalanceProvider.value);
const isUnifiedPool = computed(() => poolProvider.value === "pool");

function normalizeUiProvider(raw) {
  if (raw === "new-api" || raw === "sub2api" || raw === "relay-only") return raw;
  return "pool";
}

function hasSavedCustomMapping(cm) {
  if (!cm || typeof cm !== "object") return false;
  return (Array.isArray(cm.metrics) && cm.metrics.length > 0)
    || (Array.isArray(cm.progressSegments) && cm.progressSegments.length > 0)
    || Boolean(cm.rowsPath && cm.rowsPath.trim());
}

watch(
  () => [store.modals.poolEditor, store.settings.editingPool],
  ([open, p]) => {
    if (!open) return;
    submitting.value = false;
    previewing.value = false;
    previewRes.value = null;
    showRawJson.value = false;
    mappingEditorMode.value = "visual";
    mappingJsonError.value = "";
    if (p && p.id) {
      isEdit.value = true;
      editId.value = p.id;
      poolEnabled.value = p.enabled !== false;
      confirmDeleteArmed.value = false;
      poolName.value = p.name || "";
      poolSite.value = p.site || "shared";
      poolProvider.value = normalizeUiProvider(p.provider);
      poolDisplay.value = p.originDisplay || "";
      poolOrigin.value = p.origin || "";
      poolKey.value = "";
      apiUserId.value = p.apiUserId || "";
      poolPriority.value = Number.isFinite(Number(p.priority)) ? Number(p.priority) : 100;
      lowBalanceUsd.value = Number.isFinite(Number(p.lowBalanceUsd)) ? Number(p.lowBalanceUsd) : 0;
      allowedModelsText.value = Array.isArray(p.allowedModels) ? p.allowedModels.join(", ") : "";
      modelMapText.value = p.modelMap && typeof p.modelMap === "object"
        ? Object.entries(p.modelMap).map(([k, v]) => `${k}=${v}`).join(", ")
        : "";
      relayOrigin.value = p.relayOrigin || "";
      relayKey.value = "";
      hasExistingAuthKey.value = Boolean(p.hasAuthKey);
      hasExistingRelayKey.value = Boolean(p.hasRelayKey);
      showRelayFields.value = Boolean(p.relayOrigin || p.hasRelayKey);
      const cm = p.customMapping || {};
      useCustomMapping.value = hasSavedCustomMapping(cm) || p.provider === "custom-json";
      loadMappingIntoVisual(cm);
      syncVisualToJsonText();
    } else {
      isEdit.value = false;
      editId.value = "";
      poolEnabled.value = true;
      confirmDeleteArmed.value = false;
      poolName.value = (p && p.name) || "";
      poolSite.value = (p && p.site) || siteOpts.value[0]?.value || "shared";
      poolProvider.value = p && p.provider ? normalizeUiProvider(p.provider) : "new-api";
      poolDisplay.value = (p && p.originDisplay) || "";
      poolOrigin.value = (p && p.origin) || "";
      poolKey.value = "";
      apiUserId.value = (p && p.apiUserId) || "";
      poolPriority.value = (p && Number.isFinite(Number(p.priority))) ? Number(p.priority) : 100;
      lowBalanceUsd.value = (p && Number.isFinite(Number(p.lowBalanceUsd))) ? Number(p.lowBalanceUsd) : 10;
      allowedModelsText.value = "";
      modelMapText.value = "";
      relayOrigin.value = "";
      relayKey.value = "";
      hasExistingAuthKey.value = false;
      hasExistingRelayKey.value = false;
      showRelayFields.value = false;
      useCustomMapping.value = false;
      loadMappingIntoVisual({});
      syncVisualToJsonText();
    }
  },
  { immediate: true }
);

function resolveEffectiveCustomMapping() {
  if (!isUnifiedPool.value || !useCustomMapping.value) return null;
  if (mappingEditorMode.value === "json") {
    if (!syncJsonTextToVisual()) return undefined;
  }
  return buildMappingFromVisual();
}

async function openPoolSpecFromModal() {
  store.modals.poolSpec = true;
  if (!store.settings.poolSpecText) {
    try {
      const r = await fetch(buildUrl("/ops/pools"), { cache: "no-store" });
      if (r.ok) {
        const d = await r.json();
        if (d?.schemaExample) {
          store.settings.poolSpecText = JSON.stringify(d.schemaExample, null, 2);
        }
      }
    } catch (e) {}
  }
}

async function runPreviewProbe() {
  const cm = resolveEffectiveCustomMapping();
  if (cm === undefined) {
    toast(mappingJsonError.value || t("poolModal.errFixJsonFirst"), "warn");
    return;
  }
  const origin = poolOrigin.value.trim();
  if (!isEdit.value && !origin) {
    toast(t("poolModal.errOriginForProbe"), "warn");
    return;
  }
  previewing.value = true;
  previewRes.value = null;
  try {
    const r = await fetch(buildUrl("/ops/pools"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        action: "preview",
        id: isEdit.value ? editId.value : "",
        name: poolName.value.trim() || t("poolModal.previewDefaultName"),
        provider: poolProvider.value,
        origin,
        authKey: poolKey.value.trim(),
        apiUserId: poolProvider.value === "new-api" ? apiUserId.value.trim() : "",
        customMapping: cm,
      }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok) {
      previewRes.value = { ok: false, error: d.error || `HTTP ${r.status}` };
    } else {
      previewRes.value = d;
    }
  } catch (err) {
    previewRes.value = { ok: false, error: err.message };
  } finally {
    previewing.value = false;
  }
}

const previewDisplayProgress = computed(() => {
  const prog = previewRes.value?.snapshot?.display?.progress;
  if (!prog || !Array.isArray(prog.segments) || !prog.segments.length) return null;
  const sumV = prog.segments.reduce((acc, s) => acc + Math.max(0, Number(s.value || 0)), 0);
  const totalV = Math.max(1, Number(prog.total || 0), sumV);
  return {
    label: prog.label || "",
    total: Number(prog.total || sumV),
    summary: prog.summary || prog.segments.map((s) => `${s.label} ${fmtNum(s.value)}`).join(" / "),
    segments: prog.segments.map((s) => ({
      label: s.label,
      value: Number(s.value || 0),
      pct: Math.max(0, Math.min(100, (Math.max(0, Number(s.value || 0)) / totalV) * 100)),
      color: toneColorVar(s.tone || "ok"),
    })),
  };
});

async function submit() {
  const name = poolName.value.trim();
  const origin = poolOrigin.value.trim();
  if (!name) {
    toast(t("poolModal.errNameRequired"), "warn");
    return;
  }
  if (!isEdit.value && !origin) {
    toast(t("poolModal.errOriginRequired"), "warn");
    return;
  }
  const customMapping = resolveEffectiveCustomMapping();
  if (customMapping === undefined) {
    toast(mappingJsonError.value || t("poolModal.errFixJsonFirst"), "warn");
    return;
  }

  const priNum = Math.max(1, Math.min(9999, Math.floor(Number(poolPriority.value) || 100)));
  const allowedModels = allowedModelsText.value
    .split(/[,;\n，；]+/)
    .map((s) => s.trim())
    .filter(Boolean);
  const modelMap = {};
  for (const seg of modelMapText.value.split(/[,;\n，；]+/)) {
    const trimmed = seg.trim();
    if (!trimmed) continue;
    const m = trimmed.match(/^(.+?)\s*(?:->|=|:)\s*(.+)$/);
    if (m && m[1].trim() && m[2].trim()) {
      modelMap[m[1].trim()] = m[2].trim();
    }
  }

  submitting.value = true;
  const payload = {
    action: isEdit.value ? "update" : "add",
    ...(isEdit.value ? { id: editId.value } : {}),
    name,
    site: poolSite.value,
    provider: poolProvider.value,
    origin,
    originDisplay: poolDisplay.value.trim(),
    authKey: poolKey.value.trim(),
    apiUserId: poolProvider.value === "new-api" ? apiUserId.value.trim() : "",
    priority: priNum,
    lowBalanceUsd: isBalanceProvider.value ? Math.max(0, Number(lowBalanceUsd.value) || 0) : 0,
    allowedModels,
    modelMap,
    customMapping,
    relayOrigin: isRelayUpstream.value ? "" : relayOrigin.value.trim(),
    relayKey: (isRelayUpstream.value && poolProvider.value !== "new-api") ? "" : relayKey.value.trim(),
  };

  const ok = await postPoolAction(payload, isEdit.value ? t("poolModal.savedToast") : t("poolModal.addedToast"));
  submitting.value = false;
  if (ok) {
    store.modals.poolEditor = false;
  }
}

async function toggleEnabledNow(ev) {
  if (!isEdit.value || !editId.value) return;
  const nextVal = Boolean(ev.target.checked);
  poolEnabled.value = nextVal;
  await postPoolAction({ action: "toggle", id: editId.value, enabled: nextVal }, nextVal ? t("poolModal.enabledToast") : t("poolModal.disabledToast"));
}

async function clickDeleteNode() {
  if (!isEdit.value || !editId.value) return;
  if (!confirmDeleteArmed.value) {
    confirmDeleteArmed.value = true;
    setTimeout(() => { confirmDeleteArmed.value = false; }, 3500);
    return;
  }
  confirmDeleteArmed.value = false;
  submitting.value = true;
  const ok = await postPoolAction({ action: "delete", id: editId.value }, t("poolModal.deletedToast"));
  submitting.value = false;
  if (ok) {
    store.modals.poolEditor = false;
  }
}
</script>

<template>
  <div class="ka-backdrop modal-top-2" :class="{ open: store.modals.poolEditor }" @click.self="store.modals.poolEditor = false">
    <section class="ka-modal editor-wide" role="dialog" aria-modal="true" :aria-label="t('poolModal.ariaLabel')">
      <header class="ka-modal-head">
        <strong style="font-size:15px;letter-spacing:-0.015em">{{ isEdit ? t("poolModal.titleEdit") : t("poolModal.titleAdd") }}</strong>
        <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="store.modals.poolEditor = false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
        </button>
      </header>

      <div v-if="store.modals.poolEditor" class="ka-modal-body-scroll">
        <div class="pool-editor-hint-row">
          <div style="font-size:12px;color:var(--st-text-3);line-height:1.5;flex:1;min-width:0">
            <template v-if="poolProvider === 'new-api'">{{ t("poolModal.hintNewApi") }}</template>
            <template v-else-if="poolProvider === 'sub2api'">{{ t("poolModal.hintSub2Api") }}</template>
            <template v-else-if="poolProvider === 'relay-only'">{{ t("poolModal.hintRelayOnly") }}</template>
            <template v-else>{{ t("poolModal.hintSelfPool") }}</template>
          </div>
          <button v-if="isUnifiedPool" type="button" class="ka-btn xs" @click="openPoolSpecFromModal">{{ t("poolModal.viewSpecBtn") }}</button>
        </div>

        <div class="ka-form-grid">
          <div class="ka-field">
            <label>{{ t("poolModal.nameLabel") }}</label>
            <input v-model="poolName" class="ka-input" type="text" :placeholder="t('poolModal.namePh')" />
          </div>
          <div class="ka-field">
            <label>{{ t("poolModal.siteLabel") }}</label>
            <CustomSelect v-model="poolSite" :options="siteOpts" />
          </div>
          <div class="ka-field">
            <label>{{ t("poolModal.providerLabel") }}</label>
            <CustomSelect v-model="poolProvider" :options="providerOpts" />
          </div>
          <div class="ka-field">
            <label>{{ t("poolModal.displayNameLabel") }}</label>
            <input v-model="poolDisplay" class="ka-input" type="text" :placeholder="t('poolModal.displayNamePh')" />
          </div>
          <div class="ka-field full">
            <label>{{ isRelayUpstream ? t("poolModal.apiOriginLabel") : t("poolModal.statusOriginLabel") }}</label>
            <input
              v-model="poolOrigin"
              class="ka-input mono"
              type="text"
              :placeholder="isEdit && !poolOrigin ? t('settings.feishuWebhookConfigured') : (isRelayUpstream ? 'https://api.example.com' : 'http://127.0.0.1:3001 / https://pool.example.com/status')"
            />
          </div>
          <div class="ka-field" :class="{ full: poolProvider !== 'new-api' }">
            <label>
              <template v-if="poolProvider === 'new-api'">{{ apiUserId.trim() ? t("poolModal.sysTokenLabel") : t("poolModal.keyOrTokenLabel") }}</template>
              <template v-else-if="isRelayUpstream">{{ t("poolModal.apiKeyLabel") }}</template>
              <template v-else>{{ t("poolModal.statusKeyLabel") }}</template>
            </label>
            <input
              v-model="poolKey"
              class="ka-input mono"
              type="password"
              autocomplete="new-password"
              :placeholder="hasExistingAuthKey ? t('settings.feishuWebhookConfigured') : (poolProvider === 'new-api' ? t('poolModal.keyOrTokenPh') : (isRelayUpstream ? 'sk-...' : t('poolModal.statusKeyPh')))"
            />
          </div>
          <div v-if="poolProvider === 'new-api'" class="ka-field">
            <label>{{ t("poolModal.userIdLabel") }}</label>
            <input
              v-model="apiUserId"
              class="ka-input mono"
              type="text"
              :placeholder="t('poolModal.userIdPh')"
            />
          </div>
          <div v-if="poolProvider === 'new-api' && apiUserId.trim()" class="ka-field full">
            <label>{{ t("poolModal.bizRelayKeyLabel") }}</label>
            <input
              v-model="relayKey"
              class="ka-input mono"
              type="password"
              autocomplete="new-password"
              :placeholder="hasExistingRelayKey ? t('settings.feishuWebhookConfigured') : t('poolModal.bizRelayKeyPh')"
            />
          </div>
          <div v-if="isBalanceProvider" class="ka-field">
            <label>{{ t("poolModal.lowBalLabel") }}</label>
            <input v-model.number="lowBalanceUsd" class="ka-input mono" type="number" min="0" step="1" placeholder="10" />
          </div>
          <div class="ka-field">
            <label>{{ t("poolModal.priorityLabel") }}</label>
            <input v-model.number="poolPriority" class="ka-input mono" type="number" min="1" max="9999" placeholder="100" />
          </div>
          <div class="ka-field" :class="{ full: isBalanceProvider }">
            <label>{{ t("poolModal.allowedModelsLabel") }}</label>
            <input
              v-model="allowedModelsText"
              class="ka-input mono"
              type="text"
              :placeholder="t('poolModal.allowedModelsPh')"
            />
          </div>
          <div class="ka-field full">
            <label>{{ t("poolModal.modelMapLabel") }}</label>
            <input
              v-model="modelMapText"
              class="ka-input mono"
              type="text"
              :placeholder="t('poolModal.modelMapPh')"
            />
          </div>
        </div>

        <!-- Unified Self-Hosted Pool: Optional Custom Mapping ([Visual | JSON]) + Live Probe Preview -->
        <div v-if="isUnifiedPool" class="ka-switch-group">
          <div class="ka-switch-card" style="padding:10px 12px">
            <div class="ka-switch-info">
              <strong>{{ t("poolModal.customMapTitle") }}</strong>
              <small>{{ t("poolModal.customMapDesc") }}</small>
            </div>
            <div class="ka-switch-acts">
              <button type="button" class="ka-btn xs" :disabled="previewing" @click.stop="runPreviewProbe">
                {{ previewing ? t("poolModal.probingBtn") : t("poolModal.probeBtn") }}
              </button>
              <input v-model="useCustomMapping" type="checkbox" class="ka-toggle" />
            </div>
          </div>

          <div v-if="useCustomMapping" class="fb-models-drawer" style="gap:10px">
            <div class="fb-chain-topbar">
              <SegmentedTabs v-model="mappingEditorMode" :options="mappingModeOpts" size="xs" />
              <div v-if="mappingPresets.length" class="cm-preset-bar">
                <button
                  v-for="pr in mappingPresets"
                  :key="pr.id"
                  type="button"
                  class="ka-btn xs"
                  @click="applyCustomPreset(pr)"
                >
                  {{ pr.labelKey ? t(pr.labelKey) : (pr.label || pr.id) }}
                </button>
              </div>
            </div>

            <!-- Mode A: Clean 2-Row Visual Metric Cards -->
            <template v-if="mappingEditorMode === 'visual'">
              <div style="display:flex;flex-direction:column;gap:8px">
                <div v-for="(mr, mi) in customMetrics" :key="mr._k" class="cm-metric-card">
                  <div class="cm-metric-top">
                    <input v-model="mr.label" class="ka-input" type="text" :placeholder="t('poolModal.metricLabelPh')" />
                    <input v-model="mr.path" class="ka-input mono" type="text" :placeholder="t('poolModal.metricPathPh')" />
                    <CustomSelect v-model="mr.tone" :options="toneOpts" :minWidth="144" />
                    <button type="button" class="ka-btn danger cm-del-btn" :title="t('common.remove')" @click="removeCustomMetric(mi)">×</button>
                  </div>
                  <div class="cm-metric-sub">
                    <input v-model="mr.prefix" class="ka-input mono" type="text" :placeholder="t('poolModal.metricPrefixPh')" />
                    <input v-model="mr.suffix" class="ka-input mono" type="text" :placeholder="t('poolModal.metricSuffixPh')" />
                    <input v-model="mr.scale" class="ka-input mono" type="text" :placeholder="t('poolModal.metricScalePh')" />
                  </div>
                </div>
                <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap">
                  <button type="button" class="ka-btn xs" @click="addCustomMetric">{{ t("poolModal.addMetricBtn") }}</button>
                  <button type="button" class="ka-btn xs" @click="showCustomAdv = !showCustomAdv">
                    {{ showCustomAdv ? t("poolModal.hideMapAdvBtn") : t("poolModal.showMapAdvBtn") }}
                  </button>
                </div>
              </div>

              <div v-if="showCustomAdv" class="ka-form-grid" style="gap:8px;padding-top:8px;border-top:1px dashed var(--st-border)">
                <div class="ka-field">
                  <label>{{ t("poolModal.authHeaderLabel") }}</label>
                  <input v-model="customAuthHeader" class="ka-input mono" type="text" placeholder="Authorization / X-API-Key" />
                </div>
                <div class="ka-field">
                  <label>{{ t("poolModal.extraHeadersLabel") }}</label>
                  <input v-model="customExtraHeadersText" class="ka-input mono" type="text" placeholder="X-Pool-Token=xxx" />
                </div>
                <div class="ka-field">
                  <label>{{ t("poolModal.healthyPathLabel") }}</label>
                  <input v-model="customHealthyPath" class="ka-input mono" type="text" placeholder="success / ok" />
                </div>
                <div class="ka-field">
                  <label>{{ t("poolModal.slotsPathLabel") }}</label>
                  <input v-model="customAvailSlotsPath" class="ka-input mono" type="text" placeholder="concurrency.available_slots" />
                </div>
                <div class="ka-field">
                  <label>{{ t("poolModal.badgeTextLabel") }}</label>
                  <input v-model="customBadgeText" class="ka-input" type="text" :placeholder="t('poolModal.badgeTextPh')" />
                </div>
                <div class="ka-field">
                  <label>{{ t("poolModal.footerLabel") }}</label>
                  <input v-model="customFooterLeft" class="ka-input" type="text" :placeholder="t('poolModal.footerPh')" />
                </div>
                <div class="ka-field">
                  <label>{{ t("poolModal.progressTitleTotalLabel") }}</label>
                  <div style="display:grid;grid-template-columns:1fr 1fr;gap:6px">
                    <input v-model="customProgressLabel" class="ka-input" type="text" :placeholder="t('poolModal.progressLabelPh')" />
                    <input v-model="customProgressTotalPath" class="ka-input mono" type="text" placeholder="total" />
                  </div>
                </div>
                <div class="ka-field">
                  <label>{{ t("poolModal.progressSegsLabel") }}</label>
                  <input v-model="customProgressSegsText" class="ka-input mono" type="text" placeholder="Active:active:ok, Cooling:cooling:warn" />
                </div>
                <div class="ka-field full">
                  <label>{{ t("poolModal.rowsMapLabel") }}</label>
                  <div style="display:grid;grid-template-columns:1fr 1fr 1fr;gap:6px">
                    <input v-model="customRowsPath" class="ka-input mono" type="text" placeholder="pools" />
                    <input v-model="customRowTitlePath" class="ka-input mono" type="text" placeholder="name" />
                    <input v-model="customRowRightPath" class="ka-input mono" type="text" placeholder="status" />
                  </div>
                </div>
              </div>
            </template>

            <!-- Mode B: Direct JSON Editor (2-Way Synced with Visual Form) -->
            <template v-else>
              <div style="display:flex;flex-direction:column;gap:6px">
                <textarea
                  v-model="mappingJsonText"
                  class="ka-input mono"
                  rows="10"
                  spellcheck="false"
                  placeholder='{"badgeText":"Online","metrics":[{"label":"Active","path":"accounts.active","tone":"ok"}]}'
                  @blur="syncJsonTextToVisual"
                ></textarea>
                <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap">
                  <span v-if="mappingJsonError" class="ka-badge danger wrap">{{ mappingJsonError }}</span>
                  <span v-else style="font-size:11px;color:var(--st-text-3)">{{ t("poolModal.jsonSyncHint") }}</span>
                  <button type="button" class="ka-btn xs" @click="formatJsonNow">{{ t("poolModal.formatJsonBtn") }}</button>
                </div>
              </div>
            </template>
          </div>

          <!-- Inline Live Probe & Rendered Card Preview -->
          <div v-if="previewRes" class="fb-models-drawer pool-preview-box">
            <div class="fb-models-head">
              <span style="display:inline-flex;align-items:center;gap:6px">
                <span class="ka-badge" :class="previewRes.ok ? 'ok' : 'danger'">
                  <span class="tag-dot"></span>{{ previewRes.ok ? t("poolModal.probeOk") : t("poolModal.probeFail") }}
                </span>
                <span v-if="previewRes.snapshot?.probeMs" class="mono" style="font-size:11px;color:var(--st-text-3)">
                  {{ previewRes.snapshot.probeMs }}ms
                </span>
              </span>
              <button v-if="previewRes.rawPreview" type="button" class="ka-btn xs" @click="showRawJson = !showRawJson">
                {{ showRawJson ? t("poolModal.hideRawJson") : t("poolModal.showRawJson") }}
              </button>
            </div>
            <div v-if="!previewRes.ok" style="font-size:11.5px;color:var(--st-danger)">
              {{ previewRes.error || t("poolModal.probeUnreachable") }}
            </div>
            <template v-else-if="previewRes.snapshot?.display">
              <div v-if="previewDisplayProgress" class="up-hero-block">
                <div class="up-hero-row mono">
                  <span class="up-hero-label">{{ previewDisplayProgress.label }} <strong v-if="previewDisplayProgress.total > 0">{{ fmtNum(previewDisplayProgress.total) }}</strong></span>
                  <span class="up-hero-meta">{{ previewDisplayProgress.summary }}</span>
                </div>
                <div class="up-stack-mini">
                  <div
                    v-for="(seg, si) in previewDisplayProgress.segments"
                    :key="si"
                    class="up-stack-seg"
                    :style="{ width: seg.pct.toFixed(1) + '%', background: seg.color }"
                  ></div>
                </div>
              </div>
              <div v-if="previewRes.snapshot.display.metrics?.length" class="up-kv-strip mono" :class="{ 'is-2col': previewRes.snapshot.display.metrics.length === 2 }">
                <div v-for="(m, mi) in previewRes.snapshot.display.metrics.slice(0, 3)" :key="mi" class="up-kv-tile">
                  <span class="up-kv-lbl">{{ m.label }}</span>
                  <strong class="up-kv-val" :style="{ color: toneColorVar(m.tone) }">{{ m.value }}</strong>
                  <span v-if="m.sub" class="up-kv-sub">{{ m.sub }}</span>
                </div>
              </div>
            </template>
            <div v-else style="font-size:11.5px;color:var(--st-text-2)">
              {{ t("poolModal.probeNoStandardFields") }}
            </div>
            <pre v-if="showRawJson && previewRes.rawPreview" class="ka-code-pre mono" style="max-height:180px">{{ previewRes.rawPreview }}</pre>
          </div>
        </div>

        <div v-if="!isRelayUpstream || showRelayFields">
          <button type="button" class="ka-btn xs" @click="showRelayFields = !showRelayFields">
            {{ showRelayFields ? t("poolModal.hideRelayBtn") : t("poolModal.showRelayBtn") }}
          </button>
        </div>

        <div v-if="!isRelayUpstream && showRelayFields" class="ka-form-grid">
          <div class="ka-field full">
            <label>{{ t("poolModal.relayOriginLabel") }}</label>
            <input v-model="relayOrigin" class="ka-input mono" type="text" placeholder="http://127.0.0.1:3001" />
          </div>
          <div class="ka-field full">
            <label>{{ t("poolModal.relayKeyLabel") }}</label>
            <input
              v-model="relayKey"
              class="ka-input mono"
              type="password"
              autocomplete="new-password"
              :placeholder="hasExistingRelayKey ? t('settings.feishuWebhookConfigured') : 'sk-...'"
            />
          </div>
        </div>

        <label v-if="isEdit" class="ka-switch-card" style="padding:10px 12px">
          <div class="ka-switch-info">
            <strong>{{ t("poolModal.enableNodeTitle") }}</strong>
            <small>{{ t("poolModal.enableNodeDesc") }}</small>
          </div>
          <input type="checkbox" class="ka-toggle" :checked="poolEnabled" @change="toggleEnabledNow" />
        </label>
      </div>

      <footer class="ka-modal-foot-bar">
        <button v-if="isEdit" type="button" class="ka-btn danger" :disabled="submitting" @click="clickDeleteNode">
          {{ confirmDeleteArmed ? t("channelModal.confirmDeleteBtn") : t("poolModal.deleteNodeBtn") }}
        </button>
        <div class="ka-modal-foot-actions">
          <button type="button" class="ka-btn" @click="store.modals.poolEditor = false">{{ t("common.cancel") }}</button>
          <button type="button" class="ka-btn primary" :disabled="submitting" @click="submit">{{ t("common.save") }}</button>
        </div>
      </footer>
    </section>
  </div>
</template>
