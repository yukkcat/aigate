<script setup>
import { ref, computed, watch } from "vue";
import CustomSelect from "./CustomSelect.vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import { store, buildUrl, toast, postPoolAction } from "../state/store";
import { fmtNum } from "../utils/format";
import { hasInvalidKeyChars, sanitizeKeyValue, parseModelMapStr as modelMapTextToObj } from "../utils/form";
import { t } from "../i18n";

const isEdit = ref(false);
const editId = ref("");
const activeTab = ref("connection"); // "connection" | "models" | "advanced"
const poolBaseline = ref("");
const channelArchetype = ref("api"); // "api" | "pool"
const enableBalanceMonitor = ref(false);
const balancePlatform = ref("new-api"); // "new-api" | "sub2api"
const poolName = ref("");
const poolSite = ref("shared");
const poolDisplay = ref("");
const poolOrigin = ref("");
const bizKey = ref("");
const sysToken = ref("");
const apiUserId = ref("");
const existingUsesSysToken = ref(false);
const statusKey = ref("");
const poolMaxInflight = ref(0);
const lowBalanceUsd = ref(10);
const allowedModelsText = ref("");
const relayOrigin = ref("");
const relayKey = ref("");
const hasExistingBizKey = ref(false);
const hasExistingSysToken = ref(false);
const hasExistingStatusKey = ref(false);
const hasExistingRelayKey = ref(false);
const showCustomAdv = ref(false);
const submitting = ref(false);
const poolEnabled = ref(true);
const confirmDeleteArmed = ref(false);

const poolProvider = computed(() => {
  if (channelArchetype.value === "pool") return "pool";
  return enableBalanceMonitor.value ? balancePlatform.value : "relay-only";
});

// Visual 2-column Model Map Editor + Live Fetch Models
const modelMapMode = ref("visual"); // "visual" | "text"
const modelMapRows = ref([]);
const modelMapText = ref("");
const fetchingModels = ref(false);
const fetchedModels = ref([]);
const fetchModelsErr = ref("");
const showFetchedList = ref(false);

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

const bizKeyInvalid = computed(() => hasInvalidKeyChars(bizKey.value));
const sysTokenInvalid = computed(() => hasInvalidKeyChars(sysToken.value));
const statusKeyInvalid = computed(() => hasInvalidKeyChars(statusKey.value));
const relayKeyInvalid = computed(() => hasInvalidKeyChars(relayKey.value));

const archetypeOpts = computed(() => [
  { value: "api", label: t("poolModal.archApi") },
  { value: "pool", label: t("poolModal.archPool") },
]);

const balancePlatformOpts = computed(() => [
  { value: "new-api", label: t("poolModal.balancePlatNewApi") },
  { value: "sub2api", label: t("poolModal.balancePlatSub2Api") },
]);

const modelMapModeOpts = computed(() => [
  { value: "visual", label: t("poolModal.mmModeTable") },
  { value: "text", label: t("poolModal.mmModeText") },
]);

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

function makeModelMapRow(from = "", to = "") {
  return {
    _k: "mm_" + Math.random().toString(36).slice(2, 9),
    from: String(from || ""),
    to: String(to || ""),
  };
}

function modelMapObjToRows(obj) {
  if (!obj || typeof obj !== "object") return [];
  return Object.entries(obj)
    .filter(([k, v]) => String(k || "").trim() && String(v || "").trim())
    .map(([k, v]) => makeModelMapRow(k, v));
}

function modelMapRowsToObj(rows) {
  const out = {};
  for (const r of rows || []) {
    const k = String(r.from || "").trim();
    const v = String(r.to || "").trim();
    if (k && v) out[k] = v;
  }
  return out;
}

function modelMapObjToText(obj) {
  return Object.entries(obj || {})
    .filter(([k, v]) => k && v)
    .map(([k, v]) => `${k} = ${v}`)
    .join("\n");
}

function addModelMapRow(prefillTo = "") {
  modelMapRows.value.push(makeModelMapRow("", prefillTo));
}

function removeModelMapRow(idx) {
  modelMapRows.value.splice(idx, 1);
}

function applyFetchedModelChip(mid) {
  if (modelMapMode.value === "text") {
    const cur = modelMapText.value.trim();
    modelMapText.value = cur ? `${cur}\n${mid} = ${mid}` : `${mid} = ${mid}`;
    return;
  }
  const emptyRow = modelMapRows.value.find((r) => !String(r.to || "").trim());
  if (emptyRow) {
    emptyRow.to = mid;
  } else {
    modelMapRows.value.push(makeModelMapRow(mid, mid));
  }
}

watch(modelMapMode, (next, prev) => {
  if (next === "text" && prev === "visual") {
    modelMapText.value = modelMapObjToText(modelMapRowsToObj(modelMapRows.value));
  } else if (next === "visual" && prev === "text") {
    modelMapRows.value = modelMapObjToRows(modelMapTextToObj(modelMapText.value));
  }
});

const modelMapCount = computed(() => {
  if (modelMapMode.value === "text") {
    return Object.keys(modelMapTextToObj(modelMapText.value)).length;
  }
  return Object.keys(modelMapRowsToObj(modelMapRows.value)).length;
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
  const list = [{ value: "shared", label: t("common.sharedSites") }];
  for (const s of sites) {
    if (s && s.id && s.id !== "shared") {
      list.push({ value: s.id, label: s.name || s.id });
    }
  }
  return list;
});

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
    fetchingModels.value = false;
    fetchedModels.value = [];
    fetchModelsErr.value = "";
    showFetchedList.value = false;
    mappingEditorMode.value = "visual";
    mappingJsonError.value = "";
    modelMapMode.value = "visual";

    if (p && p.id) {
      isEdit.value = true;
      editId.value = p.id;
      poolEnabled.value = p.enabled !== false;
      confirmDeleteArmed.value = false;
      poolName.value = p.name || "";
      poolSite.value = p.site || "shared";
      const uiProv = normalizeUiProvider(p.provider);
      channelArchetype.value = uiProv === "pool" ? "pool" : "api";
      enableBalanceMonitor.value = uiProv === "new-api" || uiProv === "sub2api";
      balancePlatform.value = uiProv === "sub2api" ? "sub2api" : "new-api";
      poolDisplay.value = p.originDisplay || "";
      poolOrigin.value = p.origin || "";
      bizKey.value = "";
      sysToken.value = "";
      statusKey.value = "";
      relayKey.value = "";
      apiUserId.value = String(p.apiUserId || "").trim();

      const usesSys = uiProv === "new-api" && Boolean(apiUserId.value);
      existingUsesSysToken.value = usesSys;
      if (uiProv === "new-api") {
        hasExistingBizKey.value = usesSys ? Boolean(p.hasRelayKey) : Boolean(p.hasAuthKey);
        hasExistingSysToken.value = usesSys ? Boolean(p.hasAuthKey) : false;
        hasExistingStatusKey.value = false;
        hasExistingRelayKey.value = Boolean(p.hasRelayKey);
      } else if (uiProv === "pool") {
        hasExistingBizKey.value = false;
        hasExistingSysToken.value = false;
        hasExistingStatusKey.value = Boolean(p.hasAuthKey);
        hasExistingRelayKey.value = Boolean(p.hasRelayKey);
      } else {
        hasExistingBizKey.value = Boolean(p.hasAuthKey || p.hasRelayKey);
        hasExistingSysToken.value = false;
        hasExistingStatusKey.value = false;
        hasExistingRelayKey.value = Boolean(p.hasRelayKey);
      }

      poolMaxInflight.value = Number.isFinite(Number(p.maxInflight)) && Number(p.maxInflight) > 0 ? Math.min(10000, Math.floor(Number(p.maxInflight))) : 0;
      lowBalanceUsd.value = Number.isFinite(Number(p.lowBalanceUsd)) ? Number(p.lowBalanceUsd) : 0;
      allowedModelsText.value = Array.isArray(p.allowedModels) ? p.allowedModels.join(", ") : "";
      const mmObj = p.modelMap && typeof p.modelMap === "object" ? p.modelMap : {};
      modelMapRows.value = modelMapObjToRows(mmObj);
      modelMapText.value = modelMapObjToText(mmObj);
      relayOrigin.value = p.relayOrigin || "";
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
      poolSite.value = (p && p.site) || "shared";
      const uiProv = p && p.provider ? normalizeUiProvider(p.provider) : "relay-only";
      channelArchetype.value = uiProv === "pool" ? "pool" : "api";
      enableBalanceMonitor.value = uiProv === "new-api" || uiProv === "sub2api";
      balancePlatform.value = uiProv === "sub2api" ? "sub2api" : "new-api";
      poolDisplay.value = (p && p.originDisplay) || "";
      poolOrigin.value = (p && p.origin) || "";
      bizKey.value = "";
      sysToken.value = "";
      statusKey.value = "";
      apiUserId.value = (p && p.apiUserId) || "";
      existingUsesSysToken.value = false;
      poolMaxInflight.value = (p && Number.isFinite(Number(p.maxInflight)) && Number(p.maxInflight) > 0) ? Math.min(10000, Math.floor(Number(p.maxInflight))) : 0;
      lowBalanceUsd.value = (p && Number.isFinite(Number(p.lowBalanceUsd))) ? Number(p.lowBalanceUsd) : 10;
      allowedModelsText.value = "";
      modelMapRows.value = [];
      modelMapText.value = "";
      relayOrigin.value = "";
      relayKey.value = "";
      hasExistingBizKey.value = false;
      hasExistingSysToken.value = false;
      hasExistingStatusKey.value = false;
      hasExistingRelayKey.value = false;
      useCustomMapping.value = false;
      loadMappingIntoVisual({});
      syncVisualToJsonText();
    }
    activeTab.value = "connection";
    poolBaseline.value = snapshotPoolForm();
  },
  { immediate: true }
);

function snapshotPoolForm() {
  return JSON.stringify({
    channelArchetype: channelArchetype.value,
    enableBalanceMonitor: enableBalanceMonitor.value,
    balancePlatform: balancePlatform.value,
    poolName: poolName.value,
    poolSite: poolSite.value,
    poolProvider: poolProvider.value,
    poolDisplay: poolDisplay.value,
    poolOrigin: poolOrigin.value,
    bizKey: bizKey.value,
    sysToken: sysToken.value,
    apiUserId: apiUserId.value,
    statusKey: statusKey.value,
    poolMaxInflight: poolMaxInflight.value,
    lowBalanceUsd: lowBalanceUsd.value,
    allowedModelsText: allowedModelsText.value,
    relayOrigin: relayOrigin.value,
    relayKey: relayKey.value,
    poolEnabled: poolEnabled.value,
    modelMapMode: modelMapMode.value,
    modelMapRows: modelMapRows.value.map((r) => [r.from, r.to]),
    modelMapText: modelMapText.value,
    useCustomMapping: useCustomMapping.value,
    mappingJsonText: mappingJsonText.value,
    customMetrics: customMetrics.value.map((m) => [m.label, m.path, m.tone, m.prefix, m.suffix, m.scale]),
  });
}

const isDirty = computed(() => Boolean(poolBaseline.value) && snapshotPoolForm() !== poolBaseline.value);

const hasNonEmptyNewDraft = computed(() => Boolean(
  poolName.value.trim()
  || poolOrigin.value.trim()
  || bizKey.value.trim()
  || sysToken.value.trim()
  || apiUserId.value.trim()
  || statusKey.value.trim()
  || relayOrigin.value.trim()
  || relayKey.value.trim()
  || allowedModelsText.value.trim()
  || modelMapCount.value > 0
  || Number(poolMaxInflight.value || 0) > 0
  || poolDisplay.value.trim()
  || (isUnifiedPool.value && useCustomMapping.value)
));

const hasUnsavedChanges = computed(() => (isEdit.value ? isDirty.value : hasNonEmptyNewDraft.value));

watch(
  () => [store.modals.poolEditor, hasUnsavedChanges.value],
  ([open, dirty]) => {
    store.modalDirty.poolEditor = Boolean(open && dirty);
  },
  { immediate: true }
);

const poolTabOptions = computed(() => {
  const advCnt = [
    Number(poolMaxInflight.value || 0) > 0,
    Boolean(poolDisplay.value.trim()),
    Boolean(poolSite.value && poolSite.value !== "shared"),
  ].filter(Boolean).length;
  return [
    { value: "connection", label: t("poolModal.tabConnection") },
    { value: "models", label: t("poolModal.tabModels"), count: modelMapCount.value || "" },
    { value: "advanced", label: t("poolModal.tabAdvanced"), count: advCnt || "" },
  ];
});

function onPoolBackdropClick() {
  if (hasUnsavedChanges.value) {
    toast(t("common.unsavedBackdropHint"), "warn");
    return;
  }
  store.modals.poolEditor = false;
}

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

async function fetchUpstreamModelsNow() {
  const origin = (isUnifiedPool.value && relayOrigin.value.trim()) ? relayOrigin.value.trim() : poolOrigin.value.trim();
  if (!isEdit.value && !origin) {
    toast(t("poolModal.errOriginRequired"), "warn");
    return;
  }
  const candidateBiz = isUnifiedPool.value ? relayKey.value.trim() : bizKey.value.trim();
  const hasDualSys = poolProvider.value === "new-api" && (Boolean(sysToken.value.trim()) || Boolean(apiUserId.value.trim()));
  const candidateAuth = isUnifiedPool.value ? statusKey.value.trim() : (hasDualSys ? sysToken.value.trim() : bizKey.value.trim());
  if (hasInvalidKeyChars(candidateBiz) || hasInvalidKeyChars(candidateAuth)) {
    toast(t("poolModal.errKeyInvalid"), "warn");
    return;
  }
  fetchingModels.value = true;
  fetchModelsErr.value = "";
  try {
    const r = await fetch(buildUrl("/ops/pools"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        action: "fetch_models",
        id: isEdit.value ? editId.value : "",
        origin: poolOrigin.value.trim(),
        relayOrigin: isUnifiedPool.value ? relayOrigin.value.trim() : "",
        relayKey: candidateBiz,
        authKey: candidateAuth,
      }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) {
      fetchModelsErr.value = d.error || `HTTP ${r.status}`;
      toast(fetchModelsErr.value, "danger");
    } else {
      fetchedModels.value = Array.isArray(d.models) ? d.models : [];
      showFetchedList.value = fetchedModels.value.length > 0;
      toast(t("poolModal.fetchModelsOkToast", { n: fetchedModels.value.length }));
    }
  } catch (err) {
    fetchModelsErr.value = err.message || t("common.networkError");
    toast(fetchModelsErr.value, "danger");
  } finally {
    fetchingModels.value = false;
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
  if (statusKeyInvalid.value) {
    toast(t("poolModal.errKeyInvalid"), "warn");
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
        authKey: statusKey.value.trim(),
        apiUserId: "",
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
    activeTab.value = "connection";
    toast(t("poolModal.errNameRequired"), "warn");
    return;
  }
  if (!isEdit.value && !origin) {
    activeTab.value = "connection";
    toast(t("poolModal.errOriginRequired"), "warn");
    return;
  }
  const hasSysTokenInput = Boolean(sysToken.value.trim());
  const hasUserIdInput = Boolean(apiUserId.value.trim());
  const wantsSysToken = poolProvider.value === "new-api" && (hasSysTokenInput || hasUserIdInput);

  if (
    (isRelayUpstream.value && bizKeyInvalid.value)
    || (poolProvider.value === "new-api" && sysTokenInvalid.value)
    || (isUnifiedPool.value && (statusKeyInvalid.value || relayKeyInvalid.value))
  ) {
    activeTab.value = "connection";
    toast(t("poolModal.errKeyInvalid"), "warn");
    return;
  }
  if (poolProvider.value === "new-api" && hasSysTokenInput && !hasUserIdInput) {
    activeTab.value = "connection";
    toast(t("poolModal.errUserIdRequired"), "warn");
    return;
  }
  if (poolProvider.value === "new-api" && hasUserIdInput && !hasSysTokenInput && !hasExistingSysToken.value) {
    activeTab.value = "connection";
    toast(t("poolModal.errSysTokenRequired"), "warn");
    return;
  }
  const customMapping = resolveEffectiveCustomMapping();
  if (customMapping === undefined) {
    activeTab.value = "connection";
    toast(mappingJsonError.value || t("poolModal.errFixJsonFirst"), "warn");
    return;
  }

  const maxInfNum = Math.max(0, Math.min(10000, Math.floor(Number(poolMaxInflight.value) || 0)));
  const allowedModels = allowedModelsText.value
    .split(/[,;\n，；]+/)
    .map((s) => s.trim())
    .filter(Boolean);
  const modelMap = modelMapMode.value === "text"
    ? modelMapTextToObj(modelMapText.value)
    : modelMapRowsToObj(modelMapRows.value);

  let outAuthKey = "";
  let outRelayKey = "";
  let outApiUserId = "";
  let clearSystemToken = false;

  if (poolProvider.value === "new-api") {
    if (wantsSysToken) {
      outAuthKey = sysToken.value.trim();
      outRelayKey = bizKey.value.trim();
      outApiUserId = apiUserId.value.trim();
    } else {
      outAuthKey = bizKey.value.trim();
      outRelayKey = "";
      outApiUserId = "";
      if (isEdit.value && existingUsesSysToken.value) {
        clearSystemToken = true;
      }
    }
  } else if (isRelayUpstream.value) {
    outAuthKey = bizKey.value.trim();
    outRelayKey = "";
    outApiUserId = "";
    if (isEdit.value && existingUsesSysToken.value) {
      clearSystemToken = true;
    }
  } else {
    outAuthKey = statusKey.value.trim();
    outRelayKey = relayKey.value.trim();
    outApiUserId = "";
  }

  submitting.value = true;
  const payload = {
    action: isEdit.value ? "update" : "add",
    ...(isEdit.value ? { id: editId.value } : {}),
    name,
    site: poolSite.value || "shared",
    provider: poolProvider.value,
    origin,
    originDisplay: poolDisplay.value.trim(),
    authKey: outAuthKey,
    relayKey: outRelayKey,
    apiUserId: outApiUserId,
    ...(clearSystemToken ? { clearSystemToken: true } : {}),
    maxInflight: maxInfNum,
    enabled: Boolean(poolEnabled.value),
    lowBalanceUsd: isBalanceProvider.value ? Math.max(0, Number(lowBalanceUsd.value) || 0) : 0,
    allowedModels,
    modelMap,
    customMapping,
    relayOrigin: isRelayUpstream.value ? "" : relayOrigin.value.trim(),
  };

  const ok = await postPoolAction(payload, isEdit.value ? t("poolModal.savedToast") : t("poolModal.addedToast"));
  submitting.value = false;
  if (ok) {
    store.modals.poolEditor = false;
  }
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
  <div class="ka-backdrop modal-top-2" :class="{ open: store.modals.poolEditor }" @click.self="onPoolBackdropClick">
    <section class="ka-modal editor-wide" role="dialog" aria-modal="true" :aria-label="t('poolModal.ariaLabel')">
      <header class="ka-modal-head">
        <div class="ka-modal-head-left">
          <strong class="ka-modal-title">{{ isEdit ? t("poolModal.titleEdit") : t("poolModal.titleAdd") }}</strong>
          <span v-if="isEdit && isDirty" class="ka-badge warn" style="height:20px;padding:0 8px;font-size:10.5px">
            <span class="tag-dot"></span>{{ t("common.unsavedChanges") }}
          </span>
        </div>
        <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="store.modals.poolEditor = false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
        </button>
      </header>

      <template v-if="store.modals.poolEditor">
        <div class="ka-modal-subbar">
          <div class="ka-subbar-tabs">
            <SegmentedTabs v-model="activeTab" :options="poolTabOptions" size="sm" />
          </div>
          <button v-if="isUnifiedPool" type="button" class="ka-btn xs" @click="openPoolSpecFromModal">{{ t("poolModal.viewSpecBtn") }}</button>
        </div>

        <div class="ka-modal-body-scroll">
          <!-- TAB 1: CONNECTION & CREDENTIALS -->
          <div v-if="activeTab === 'connection'" class="cfg-pane">
            <div class="pool-editor-hint-row" style="align-items:center">
              <SegmentedTabs v-model="channelArchetype" :options="archetypeOpts" size="sm" />
            </div>

            <div class="cfg-endpoint-banner">
              <template v-if="isRelayUpstream">{{ t("poolModal.hintApiChannel") }}</template>
              <template v-else>{{ t("poolModal.hintSelfPool") }}</template>
            </div>

            <!-- PRIMARY CONNECTION & KEY CARD -->
            <div class="ka-switch-group">
              <div class="cfg-card-body">
                <div class="ka-form-grid">
                  <div class="ka-field full">
                    <label>{{ t("poolModal.nameLabel") }}</label>
                    <input v-model="poolName" class="ka-input" type="text" :placeholder="t('poolModal.namePh')" />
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

                  <!-- API Relay Channel: Business Inference Key -->
                  <template v-if="isRelayUpstream">
                    <div class="ka-field full">
                      <div class="ka-field-head">
                        <label>{{ t("poolModal.bizApiKeyLabel") }}</label>
                        <span v-if="hasExistingBizKey" class="ka-badge ok" style="height:18px;padding:0 6px;font-size:10px">{{ t("poolModal.keyConfiguredTag") }}</span>
                      </div>
                      <input
                        v-model="bizKey"
                        class="ka-input mono"
                        type="password"
                        autocomplete="new-password"
                        :placeholder="hasExistingBizKey ? t('settings.feishuWebhookConfigured') : 'sk-...'"
                      />
                      <div v-if="bizKeyInvalid" class="key-warn-bar">
                        <span>{{ t("poolModal.keyInvalidWarn") }}</span>
                        <button type="button" class="ka-btn xs" @click="bizKey = sanitizeKeyValue(bizKey)">{{ t("poolModal.cleanKeyBtn") }}</button>
                      </div>
                    </div>
                  </template>

                  <!-- Self-Hosted Pool: Status Endpoint Auth Key -->
                  <template v-else>
                    <div class="ka-field full">
                      <div class="ka-field-head">
                        <label>{{ t("poolModal.statusKeyLabel") }}</label>
                        <span v-if="hasExistingStatusKey" class="ka-badge ok" style="height:18px;padding:0 6px;font-size:10px">{{ t("poolModal.keyConfiguredTag") }}</span>
                      </div>
                      <input
                        v-model="statusKey"
                        class="ka-input mono"
                        type="password"
                        autocomplete="new-password"
                        :placeholder="hasExistingStatusKey ? t('settings.feishuWebhookConfigured') : t('poolModal.statusKeyPh')"
                      />
                      <div v-if="statusKeyInvalid" class="key-warn-bar">
                        <span>{{ t("poolModal.keyInvalidWarn") }}</span>
                        <button type="button" class="ka-btn xs" @click="statusKey = sanitizeKeyValue(statusKey)">{{ t("poolModal.cleanKeyBtn") }}</button>
                      </div>
                    </div>
                  </template>
                </div>
              </div>
            </div>

            <!-- API RELAY: OPTIONAL BALANCE MONITORING (DECOUPLED FROM RELAY) -->
            <div v-if="isRelayUpstream" class="ka-switch-group">
              <label class="ka-switch-card">
                <div class="ka-switch-info">
                  <strong style="display:flex;align-items:center;gap:6px;flex-wrap:wrap">
                    <span>{{ t("poolModal.balanceCardTitle") }}</span>
                    <span v-if="enableBalanceMonitor" class="ka-badge info mono" style="height:18px;padding:0 6px;font-size:10px">
                      {{ balancePlatform === "sub2api" ? t("poolModal.balancePlatSub2Api") : t("poolModal.balancePlatNewApi") }}
                    </span>
                  </strong>
                  <small>{{ t("poolModal.balanceCardDesc") }}</small>
                </div>
                <input v-model="enableBalanceMonitor" type="checkbox" class="ka-toggle" />
              </label>
              <div v-if="enableBalanceMonitor" class="cfg-card-body cfg-divider">
                <div class="ka-form-grid" style="gap:10px">
                  <div class="ka-field">
                    <label>{{ t("poolModal.balancePlatformLabel") }}</label>
                    <SegmentedTabs v-model="balancePlatform" :options="balancePlatformOpts" size="sm" block />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("poolModal.lowBalLabel") }}</label>
                    <input v-model.number="lowBalanceUsd" class="ka-input mono" type="number" min="0" step="1" placeholder="10" />
                  </div>
                  <template v-if="balancePlatform === 'new-api'">
                    <div class="ka-field full" style="font-size:11.5px;color:var(--st-text-3);padding-top:4px;border-top:1px dashed var(--st-border)">
                      {{ t("poolModal.sysTokenInlineHint") }}
                    </div>
                    <div class="ka-field">
                      <div class="ka-field-head">
                        <label>{{ t("poolModal.sysTokenOptLabel") }}</label>
                        <span v-if="hasExistingSysToken" class="ka-badge ok" style="height:18px;padding:0 6px;font-size:10px">{{ t("poolModal.keyConfiguredTag") }}</span>
                      </div>
                      <input
                        v-model="sysToken"
                        class="ka-input mono"
                        type="password"
                        autocomplete="new-password"
                        :placeholder="hasExistingSysToken ? t('settings.feishuWebhookConfigured') : t('poolModal.sysTokenPh')"
                      />
                      <div v-if="sysTokenInvalid" class="key-warn-bar">
                        <span>{{ t("poolModal.keyInvalidWarn") }}</span>
                        <button type="button" class="ka-btn xs" @click="sysToken = sanitizeKeyValue(sysToken)">{{ t("poolModal.cleanKeyBtn") }}</button>
                      </div>
                    </div>
                    <div class="ka-field">
                      <label>{{ t("poolModal.userIdOptLabel") }}</label>
                      <input
                        v-model="apiUserId"
                        class="ka-input mono"
                        type="text"
                        :placeholder="t('poolModal.userIdPh')"
                      />
                    </div>
                  </template>
                </div>
              </div>
            </div>

            <!-- SELF-HOSTED POOL: SEPARATE BUSINESS RELAY ORIGIN & KEY (DIRECTLY ON TAB 1) -->
            <div v-if="isUnifiedPool" class="ka-switch-group">
              <div class="cfg-card-body">
                <div style="font-size:12px;font-weight:580;color:var(--st-text-2);margin-bottom:8px">
                  {{ t("poolModal.poolRelaySectionTitle") }}
                </div>
                <div class="ka-form-grid">
                  <div class="ka-field full">
                    <label>{{ t("poolModal.poolRelayOriginLabel") }}</label>
                    <input v-model="relayOrigin" class="ka-input mono" type="text" :placeholder="t('poolModal.poolRelayOriginPh')" />
                  </div>
                  <div class="ka-field full">
                    <div class="ka-field-head">
                      <label>{{ t("poolModal.poolRelayKeyLabel") }}</label>
                      <span v-if="hasExistingRelayKey" class="ka-badge ok" style="height:18px;padding:0 6px;font-size:10px">{{ t("poolModal.keyConfiguredTag") }}</span>
                    </div>
                    <input
                      v-model="relayKey"
                      class="ka-input mono"
                      type="password"
                      autocomplete="new-password"
                      :placeholder="hasExistingRelayKey ? t('settings.feishuWebhookConfigured') : t('poolModal.poolRelayKeyPh')"
                    />
                    <div v-if="relayKeyInvalid" class="key-warn-bar">
                      <span>{{ t("poolModal.keyInvalidWarn") }}</span>
                      <button type="button" class="ka-btn xs" @click="relayKey = sanitizeKeyValue(relayKey)">{{ t("poolModal.cleanKeyBtn") }}</button>
                    </div>
                  </div>
                </div>
              </div>
            </div>

            <!-- SELF-HOSTED POOL: CUSTOM RENDERING MAPPING & LIVE PROBE PREVIEW (DIRECTLY ON TAB 1) -->
            <div v-if="isUnifiedPool" class="ka-switch-group">
              <div class="ka-switch-card">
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

              <div v-if="useCustomMapping" class="cfg-card-body cfg-divider">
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
                      <button type="button" class="cfg-fold-trigger" :class="{ 'is-open': showCustomAdv }" @click="showCustomAdv = !showCustomAdv">
                        <span class="chev">▸</span>
                        <span>{{ showCustomAdv ? t("poolModal.hideMapAdvBtn") : t("poolModal.showMapAdvBtn") }}</span>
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

              <!-- Inline Live Probe Preview -->
              <div v-if="previewRes" class="cfg-card-body cfg-divider pool-preview-box">
                <div class="cfg-compact-head">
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

            <!-- Atomic Enable Toggle (Submitted together with Save button) -->
            <div v-if="isEdit" class="ka-switch-group">
              <label class="ka-switch-card">
                <div class="ka-switch-info">
                  <strong>{{ t("poolModal.enableNodeTitle") }}</strong>
                  <small>{{ t("poolModal.enableNodeDesc") }}</small>
                </div>
                <input v-model="poolEnabled" type="checkbox" class="ka-toggle" />
              </label>
            </div>
          </div>

          <!-- TAB 2: MODEL ALIAS MAPPING & ALLOWLIST -->
          <div v-else-if="activeTab === 'models'" class="cfg-pane">
            <div class="mm-editor-box">
              <div class="fb-chain-topbar">
                <div style="display:flex;flex-direction:column;gap:2px;min-width:0">
                  <span style="font-size:12px;color:var(--st-text);font-weight:580;display:flex;align-items:center;gap:6px;flex-wrap:wrap">
                    <span>{{ t("poolModal.modelMapTitle") }}</span>
                    <span v-if="modelMapCount > 0" class="ka-badge info mono" style="height:18px;padding:0 6px;font-size:10px">{{ modelMapCount }}</span>
                  </span>
                  <span style="font-size:11px;color:var(--st-text-3)">{{ t("poolModal.modelMapSub") }}</span>
                </div>
                <div style="display:flex;align-items:center;gap:6px;flex-wrap:wrap">
                  <button type="button" class="ka-btn xs" :disabled="fetchingModels" @click="fetchUpstreamModelsNow">
                    {{ fetchingModels ? t("poolModal.fetchingModelsBtn") : t("poolModal.fetchModelsBtn") }}
                  </button>
                  <SegmentedTabs v-model="modelMapMode" :options="modelMapModeOpts" size="xs" />
                </div>
              </div>

              <div v-if="fetchedModels.length" class="mm-fetched-strip">
                <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap">
                  <span class="ka-badge ok" style="height:20px;padding:0 7px;font-size:10.5px">
                    <span class="tag-dot"></span>{{ t("poolModal.fetchedCountBadge", { n: fetchedModels.length }) }}
                  </span>
                  <button type="button" class="ka-btn xs" @click="showFetchedList = !showFetchedList">
                    {{ showFetchedList ? t("common.collapse") : t("poolModal.showFetchedBtn") }}
                  </button>
                </div>
                <div v-if="showFetchedList" class="mm-fetched-chips">
                  <button
                    v-for="mid in fetchedModels.slice(0, 60)"
                    :key="mid"
                    type="button"
                    class="choice-chip is-compact mono"
                    :title="t('poolModal.clickToFillModelTip')"
                    @click="applyFetchedModelChip(mid)"
                  >
                    {{ mid }}
                  </button>
                  <span v-if="fetchedModels.length > 60" style="font-size:11px;color:var(--st-text-3);align-self:center">
                    +{{ fetchedModels.length - 60 }}
                  </span>
                </div>
              </div>

              <datalist :id="'upstream-models-dl-' + (editId || 'new')">
                <option v-for="mid in fetchedModels" :key="mid" :value="mid" />
              </datalist>

              <template v-if="modelMapMode === 'visual'">
                <div v-if="modelMapRows.length" class="mm-table-list">
                  <div class="mm-head-row">
                    <span>{{ t("poolModal.mmColFrom") }}</span>
                    <span></span>
                    <span>{{ t("poolModal.mmColTo") }}</span>
                    <span></span>
                  </div>
                  <div v-for="(row, rIdx) in modelMapRows" :key="row._k" class="mm-row">
                    <input
                      v-model="row.from"
                      class="ka-input mono"
                      type="text"
                      :placeholder="t('poolModal.mmFromPh')"
                    />
                    <span class="mm-arrow mono">-></span>
                    <input
                      v-model="row.to"
                      class="ka-input mono"
                      type="text"
                      :list="'upstream-models-dl-' + (editId || 'new')"
                      :placeholder="t('poolModal.mmToPh')"
                    />
                    <button type="button" class="ka-btn xs danger" :title="t('common.remove')" @click="removeModelMapRow(rIdx)">×</button>
                  </div>
                </div>
                <div v-else style="font-size:11.5px;color:var(--st-text-3);padding:4px 2px">
                  {{ t("poolModal.mmEmptyHint") }}
                </div>
                <div>
                  <button type="button" class="ka-btn xs" @click="addModelMapRow('')">{{ t("poolModal.addMappingRowBtn") }}</button>
                </div>
              </template>

              <template v-else>
                <textarea
                  v-model="modelMapText"
                  class="ka-input mono"
                  rows="5"
                  spellcheck="false"
                  :placeholder="t('poolModal.modelMapPh')"
                ></textarea>
              </template>
            </div>

            <div class="ka-switch-group">
              <div class="cfg-card-body">
                <div class="ka-field full">
                  <label>{{ t("poolModal.allowedModelsLabel") }}</label>
                  <input
                    v-model="allowedModelsText"
                    class="ka-input mono"
                    type="text"
                    :placeholder="t('poolModal.allowedModelsPh')"
                  />
                </div>
              </div>
            </div>
          </div>

          <!-- TAB 3: ADVANCED OPTIONS (CONCURRENCY CAP & DISPLAY) -->
          <div v-else class="cfg-pane">
            <!-- Global Physical Concurrency Hard Cap -->
            <div class="ka-switch-group">
              <div class="cfg-compact-block">
                <div class="cfg-compact-head">
                  <div class="cfg-compact-title">
                    <strong>{{ t("poolModal.globalMaxInflightLabel") }}</strong>
                  </div>
                  <div class="cfg-num-ctrl">
                    <input
                      v-model.number="poolMaxInflight"
                      type="number"
                      min="0"
                      max="10000"
                      class="fb-cap-input mono"
                      placeholder="0"
                    />
                    <span class="cfg-num-unit">{{ t("common.unitConcurrency") }}</span>
                  </div>
                </div>
                <div class="fb-cap-presets">
                  <button
                    v-for="cp in [0, 100, 200, 400, 600]"
                    :key="cp"
                    type="button"
                    class="fb-cap-pill mono"
                    :class="{ 'is-on': Number(poolMaxInflight || 0) === cp }"
                    @click="poolMaxInflight = cp"
                  >
                    {{ cp === 0 ? t("common.unlimited") : cp }}
                  </button>
                </div>
              </div>
            </div>

            <!-- Display Name & Monitor Site -->
            <div class="ka-switch-group">
              <div class="cfg-card-body">
                <div class="ka-form-grid">
                  <div class="ka-field">
                    <label>{{ t("poolModal.displayNameLabel") }}</label>
                    <input v-model="poolDisplay" class="ka-input" type="text" :placeholder="t('poolModal.displayNamePh')" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("poolModal.siteLabel") }}</label>
                    <CustomSelect v-model="poolSite" :options="siteOpts" />
                  </div>
                </div>
              </div>
            </div>
          </div>
        </div>

        <footer class="ka-modal-foot-bar">
          <button v-if="isEdit" type="button" class="ka-btn danger" :disabled="submitting" @click="clickDeleteNode">
            {{ confirmDeleteArmed ? t("channelModal.confirmDeleteBtn") : t("poolModal.deleteNodeBtn") }}
          </button>
          <div class="ka-modal-foot-actions">
            <button type="button" class="ka-btn" @click="store.modals.poolEditor = false">{{ t("common.cancel") }}</button>
            <button type="button" class="ka-btn primary" :disabled="submitting" @click="submit">{{ submitting ? t("common.saving") : t("common.save") }}</button>
          </div>
        </footer>
      </template>
    </section>
  </div>
</template>
