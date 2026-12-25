<script setup>
import { ref, computed, watch } from "vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import {
  store, buildUrl, toast, loadSettingsCenter, resetSeriesCache,
  patchControls, fastPolicyPatch, postSettingsSection, refreshStats,
} from "../state/store";
import { fmtNum, fmtCompactCn } from "../utils/format";
import { t } from "../i18n";

const customCapInput = ref("60");
const customBatchNInput = ref("10");
const customTimeoutSecInput = ref("600");
const customHopTimeoutSecInput = ref("0");
const feishuWebhookInput = ref("");
const newOpsPwdInput = ref("");
const trustedCdnsInput = ref("");
const alertsChecked = ref(true);
const showAlertAdvanced = ref(false);
const backfillUsageChecked = ref(false);
const pushingFeishu = ref(false);
const alertPolicyForm = ref({
  notifyUpstreamFault: true,
  notifyGroupHealth: true,
  notifyPoolHealth: true,
  notifyLowBalance: true,
  notifyRecovery: false,
  faultHitThreshold: 3,
  faultCooldownMin: 60,
  groupMinSamples: 15,
  groupFailRatePct: 80,
  groupConsecutiveChecks: 2,
  groupCooldownMin: 30,
  poolFailStreak: 3,
  poolCooldownMin: 30,
  lowBalanceCooldownMin: 360,
});

function applyAlertPreset(kind) {
  if (kind === "calm") {
    alertPolicyForm.value = {
      notifyUpstreamFault: true,
      notifyGroupHealth: true,
      notifyPoolHealth: true,
      notifyLowBalance: true,
      notifyRecovery: false,
      faultHitThreshold: 3,
      faultCooldownMin: 60,
      groupMinSamples: 15,
      groupFailRatePct: 80,
      groupConsecutiveChecks: 2,
      groupCooldownMin: 30,
      poolFailStreak: 3,
      poolCooldownMin: 30,
      lowBalanceCooldownMin: 360,
    };
  } else if (kind === "sensitive") {
    alertPolicyForm.value = {
      notifyUpstreamFault: true,
      notifyGroupHealth: true,
      notifyPoolHealth: true,
      notifyLowBalance: true,
      notifyRecovery: true,
      faultHitThreshold: 1,
      faultCooldownMin: 15,
      groupMinSamples: 8,
      groupFailRatePct: 85,
      groupConsecutiveChecks: 1,
      groupCooldownMin: 15,
      poolFailStreak: 1,
      poolCooldownMin: 15,
      lowBalanceCooldownMin: 180,
    };
  } else if (kind === "billing_only") {
    alertPolicyForm.value = {
      notifyUpstreamFault: true,
      notifyGroupHealth: false,
      notifyPoolHealth: false,
      notifyLowBalance: true,
      notifyRecovery: false,
      faultHitThreshold: 3,
      faultCooldownMin: 60,
      groupMinSamples: 15,
      groupFailRatePct: 80,
      groupConsecutiveChecks: 2,
      groupCooldownMin: 30,
      poolFailStreak: 3,
      poolCooldownMin: 30,
      lowBalanceCooldownMin: 360,
    };
  }
}

const tabOptions = computed(() => [
  { value: "policies", label: t("settings.tabPolicies") },
  { value: "storage", label: t("settings.tabStorage"), dirty: isStorageDirty.value },
  { value: "guard", label: t("settings.tabGuard"), dirty: isGuardDirty.value },
  { value: "sources", label: t("settings.tabSources"), count: monitorSites.value.length || "", dirty: isSourcesDirty.value },
]);

watch(
  () => store.modals.settings,
  (open) => {
    if (open && !store.settings.loaded) {
      loadSettingsCenter(true);
    }
  }
);

// Tab 3: Runtime Storage & Pre-request Content Guard state
const storageForm = ref({
  mode: "local",
  endpoint: "",
  region: "auto",
  accessKeyId: "",
  secretAccessKey: "",
  hasSecretAccessKey: false,
  mediaBucket: "",
  imageBucket: "",
  publicImageOrigin: "",
  publicMediaOrigin: "",
  localMediaTtlHours: 48,
  maxVideoIngestMb: 256,
  localStorageDir: "",
  effectiveMode: "local",
});
const testingStorage = ref(false);
const savingStorage = ref(false);
const storageTestRes = ref(null);

const guardForm = ref({
  enabled: false,
  scopeImage: true,
  scopeVideo: true,
  scopeText: false,
  blockedKeywordsText: "",
  blockedRegexesText: "",
  aiEnabled: false,
  aiMode: "chat",
  aiBaseUrl: "",
  aiApiKey: "",
  hasAiApiKey: false,
  aiModel: "",
  aiPrompt: "",
  defaultAiPrompt: "",
  aiTimeoutMs: 5000,
  failOpen: true,
  safetyResponseStatus: 451,
  safetyResponseMessage: "prompt or image unsafe",
  defaultSafetyResponseMessage: "prompt or image unsafe",
});
const savingGuard = ref(false);
const guardTestInput = ref("");
const guardTestScope = ref("image");
const testingGuard = ref(false);
const guardTestRes = ref(null);
const storageBaseline = ref("");
const guardBaseline = ref("");
const sourcesBaseline = ref("");

const storageModeOptions = computed(() => [
  { value: "local", label: t("settings.storageLocalBadge") },
  { value: "r2", label: t("settings.storageR2Badge") },
]);

const aiGuardModeOptions = computed(() => [
  { value: "chat", label: t("settings.guardAiModeChat") },
  { value: "moderation", label: t("settings.guardAiModeModeration") },
]);

const guardTestScopeOptions = computed(() => [
  { value: "image", label: t("settings.guardScopeImage") },
  { value: "video", label: t("settings.guardScopeVideo") },
  { value: "text", label: t("settings.guardScopeText") },
]);

const controls = computed(() => store.settings.data?.controls || store.data?.controls || {});
const fbCapVal = computed(() => {
  const v = controls.value.fallbackConcurrencyLimit;
  return typeof v === "number" ? Math.max(0, Math.floor(v)) : 60;
});
const maxBatchNVal = computed(() => {
  const v = controls.value.maxImageBatchN;
  return typeof v === "number" && v >= 1 ? Math.min(20, Math.floor(v)) : 10;
});
const upstreamTimeoutSecVal = computed(() => {
  const v = Number(controls.value.upstreamTimeoutSec);
  return Number.isFinite(v) && v >= 30 ? Math.min(1800, Math.floor(v)) : 600;
});
const hopTimeoutSecVal = computed(() => {
  const v = Number(controls.value.hopTimeoutSec);
  return Number.isFinite(v) && v >= 15 ? Math.min(1800, Math.floor(v)) : 0;
});
const healthExcludeCodesVal = computed(() => {
  const raw = controls.value.healthExcludeCodes;
  if (!Array.isArray(raw)) return ["400", "451"];
  return raw.map((c) => String(c || "").trim()).filter((c) => c === "400" || c === "451" || c === "429");
});
const healthExcludeOptions = computed(() => [
  { code: "400", label: t("settings.healthExclude400") },
  { code: "451", label: t("settings.healthExclude451") },
  { code: "429", label: t("settings.healthExclude429") },
]);
const healthExcludeBadge = computed(() => {
  const list = healthExcludeCodesVal.value;
  return list.length > 0
    ? t("settings.healthExcludeSummary", { codes: list.join("/") })
    : t("settings.healthExcludeAllIncluded");
});
function toggleHealthExcludeCode(code) {
  const cur = new Set(healthExcludeCodesVal.value);
  if (cur.has(code)) cur.delete(code);
  else cur.add(code);
  const ordered = ["400", "451", "429"].filter((c) => cur.has(c));
  if (store.settings.data?.controls) store.settings.data.controls.healthExcludeCodes = ordered;
  if (store.data?.controls) store.data.controls.healthExcludeCodes = ordered;
  fastPolicyPatch({ healthExcludeCodes: ordered }, t("settings.healthExcludeSavedToast"));
}
const imageBatchFanoutVal = computed(() => controls.value.imageBatchFanout !== false);

watch(fbCapVal, (v) => {
  customCapInput.value = String(v);
}, { immediate: true });
watch(maxBatchNVal, (v) => {
  customBatchNInput.value = String(v);
}, { immediate: true });
watch(upstreamTimeoutSecVal, (v) => {
  customTimeoutSecInput.value = String(v);
}, { immediate: true });
watch(hopTimeoutSecVal, (v) => {
  customHopTimeoutSecInput.value = String(v);
}, { immediate: true });

watch(() => store.settings.data, (d) => {
  if (!d) return;
  const ctrl = d.controls || {};
  alertsChecked.value = !ctrl.alertsMuted && ctrl.alertsEnabled !== false;
  const ap = ctrl.alertPolicy || {};
  alertPolicyForm.value = {
    notifyUpstreamFault: ap.notifyUpstreamFault !== false,
    notifyGroupHealth: ap.notifyGroupHealth !== false,
    notifyPoolHealth: ap.notifyPoolHealth !== false,
    notifyLowBalance: ap.notifyLowBalance !== false,
    notifyRecovery: Boolean(ap.notifyRecovery),
    faultHitThreshold: Number.isFinite(Number(ap.faultHitThreshold)) ? Number(ap.faultHitThreshold) : 3,
    faultCooldownMin: Number.isFinite(Number(ap.faultCooldownMin)) ? Number(ap.faultCooldownMin) : 60,
    groupMinSamples: Number.isFinite(Number(ap.groupMinSamples)) ? Number(ap.groupMinSamples) : 15,
    groupFailRatePct: Number.isFinite(Number(ap.groupFailRatePct)) ? Number(ap.groupFailRatePct) : 80,
    groupConsecutiveChecks: Number.isFinite(Number(ap.groupConsecutiveChecks)) ? Number(ap.groupConsecutiveChecks) : 2,
    groupCooldownMin: Number.isFinite(Number(ap.groupCooldownMin)) ? Number(ap.groupCooldownMin) : 30,
    poolFailStreak: Number.isFinite(Number(ap.poolFailStreak)) ? Number(ap.poolFailStreak) : 3,
    poolCooldownMin: Number.isFinite(Number(ap.poolCooldownMin)) ? Number(ap.poolCooldownMin) : 30,
    lowBalanceCooldownMin: Number.isFinite(Number(ap.lowBalanceCooldownMin)) ? Number(ap.lowBalanceCooldownMin) : 360,
  };
  backfillUsageChecked.value = Boolean(d.sources?.backfillImageUsage);
  trustedCdnsInput.value = Array.isArray(ctrl.trustedCdnDomains) ? ctrl.trustedCdnDomains.join(", ") : "";
  feishuWebhookInput.value = "";
  newOpsPwdInput.value = "";
  const st = d.storage || {};
  storageForm.value = {
    mode: st.mode === "r2" ? "r2" : "local",
    endpoint: st.endpoint || "",
    region: st.region || "auto",
    accessKeyId: st.accessKeyId || "",
    secretAccessKey: "",
    hasSecretAccessKey: Boolean(st.hasSecretAccessKey),
    mediaBucket: st.mediaBucket || "",
    imageBucket: st.imageBucket || "",
    publicImageOrigin: st.publicImageOrigin || "",
    publicMediaOrigin: st.publicMediaOrigin || "",
    localMediaTtlHours: Number.isFinite(Number(st.localMediaTtlHours)) ? Number(st.localMediaTtlHours) : 48,
    maxVideoIngestMb: Number.isFinite(Number(st.maxVideoIngestMb)) ? Number(st.maxVideoIngestMb) : 256,
    localStorageDir: st.localStorageDir || "",
    effectiveMode: st.effectiveMode === "r2" ? "r2" : "local",
  };
  const gd = d.contentGuard || {};
  guardForm.value = {
    enabled: Boolean(gd.enabled),
    scopeImage: gd.scopeImage !== false,
    scopeVideo: gd.scopeVideo !== false,
    scopeText: Boolean(gd.scopeText),
    blockedKeywordsText: Array.isArray(gd.blockedKeywords) ? gd.blockedKeywords.join("\n") : "",
    blockedRegexesText: Array.isArray(gd.blockedRegexes) ? gd.blockedRegexes.join("\n") : "",
    aiEnabled: Boolean(gd.aiEnabled),
    aiMode: gd.aiMode === "moderation" ? "moderation" : "chat",
    aiBaseUrl: gd.aiBaseUrl || "",
    aiApiKey: "",
    hasAiApiKey: Boolean(gd.hasAiApiKey),
    aiModel: gd.aiModel || "",
    aiPrompt: gd.aiPrompt || "",
    defaultAiPrompt: gd.defaultAiPrompt || "",
    aiTimeoutMs: Number.isFinite(Number(gd.aiTimeoutMs)) ? Number(gd.aiTimeoutMs) : 5000,
    failOpen: gd.failOpen !== false,
    safetyResponseStatus: Number.isFinite(Number(gd.safetyResponseStatus)) ? Number(gd.safetyResponseStatus) : 451,
    safetyResponseMessage: typeof gd.safetyResponseMessage === "string" && gd.safetyResponseMessage.trim()
      ? gd.safetyResponseMessage
      : (gd.defaultSafetyResponseMessage || "prompt or image unsafe"),
    defaultSafetyResponseMessage: gd.defaultSafetyResponseMessage || "prompt or image unsafe",
  };
  captureSettingsBaselines();
}, { immediate: true });

function snapshotStorageState() {
  return JSON.stringify(buildStoragePayload());
}
function snapshotGuardState() {
  return JSON.stringify(buildGuardPayload());
}
function snapshotSourcesState() {
  return JSON.stringify({
    alertsEnabled: Boolean(alertsChecked.value),
    alertPolicy: buildAlertPolicyPayload(),
    feishuWebhookUrl: feishuWebhookInput.value.trim(),
    newOpsPassword: newOpsPwdInput.value.trim(),
  });
}
function captureSettingsBaselines() {
  storageBaseline.value = snapshotStorageState();
  guardBaseline.value = snapshotGuardState();
  sourcesBaseline.value = snapshotSourcesState();
}

const isStorageDirty = computed(() => Boolean(storageBaseline.value) && snapshotStorageState() !== storageBaseline.value);
const isGuardDirty = computed(() => Boolean(guardBaseline.value) && snapshotGuardState() !== guardBaseline.value);
const isSourcesDirty = computed(() => Boolean(sourcesBaseline.value) && snapshotSourcesState() !== sourcesBaseline.value);
const isCurrentTabDirty = computed(() => {
  if (store.settings.activeTab === "storage") return isStorageDirty.value;
  if (store.settings.activeTab === "guard") return isGuardDirty.value;
  if (store.settings.activeTab === "sources") return isSourcesDirty.value;
  return false;
});
const anyFormTabDirty = computed(() => isStorageDirty.value || isGuardDirty.value || isSourcesDirty.value);

watch(
  () => [store.modals.settings, anyFormTabDirty.value],
  ([open, dirty]) => {
    store.modalDirty.settings = Boolean(open && dirty);
  },
  { immediate: true }
);

function onSettingsBackdropClick() {
  if (anyFormTabDirty.value) {
    toast(t("common.unsavedBackdropHint"), "warn");
    return;
  }
  store.modals.settings = false;
}

const capPresets = computed(() => [
  { val: 20, label: "20" },
  { val: 40, label: "40" },
  { val: 60, label: "60" },
  { val: 80, label: "80" },
  { val: 120, label: "120" },
  { val: 0, label: t("common.unlimited") },
]);
const batchNPresets = [1, 4, 8, 10, 16, 20];
const timeoutSecPresets = [
  { val: 180, label: "3m" },
  { val: 300, label: "5m" },
  { val: 600, label: "10m" },
  { val: 900, label: "15m" },
  { val: 1200, label: "20m" },
  { val: 1800, label: "30m" },
];
const hopTimeoutPresets = computed(() => [
  { val: 0, label: t("settings.hopTimeoutFollowGlobal") },
  { val: 60, label: "1m" },
  { val: 120, label: "2m" },
  { val: 180, label: "3m" },
  { val: 240, label: "4m" },
  { val: 300, label: "5m" },
]);

const capLiveNote = computed(() => {
  const actFb = store.data?.concurrency?.activeFallbacks || 0;
  const skip1h = Number(store.data?.windows?.h1?.fbCapSkipped || 0);
  const limTxt = fbCapVal.value > 0 ? t("settings.capLiveLimit", { n: fbCapVal.value }) : t("common.unlimited");
  return t("settings.capLiveFmt", { act: actFb, lim: limTxt }) + (skip1h > 0 ? t("settings.capLiveSkipFmt", { n: skip1h }) : "");
});

const guestModeChecked = computed(() => Boolean(controls.value.guestModeEnabled));
const guestHiddenSiteSet = computed(() => {
  const arr = Array.isArray(controls.value.guestHiddenSites) ? controls.value.guestHiddenSites : [];
  return new Set(arr.map((s) => String(s || "").trim().toLowerCase()).filter(Boolean));
});
const guestCandidateSites = computed(() => {
  const arr = store.data?.monitorSites || store.settings.data?.monitorSites || [];
  return Array.isArray(arr) ? arr.filter((s) => s && s.id) : [];
});
const videoRehostChecked = computed(() => Boolean(controls.value.videoRehostEnabled));

function isSiteVisibleToGuest(siteId) {
  return !guestHiddenSiteSet.value.has(String(siteId || "").trim().toLowerCase());
}

function toggleGuestSiteVisibility(siteId) {
  const clean = String(siteId || "").trim().toLowerCase();
  if (!clean) return;
  const matched = guestCandidateSites.value.find(
    (s) => String(s.id || "").trim().toLowerCase() === clean
  );
  const displayName = matched?.name || siteId;
  const next = new Set(guestHiddenSiteSet.value);
  if (next.has(clean)) next.delete(clean);
  else next.add(clean);
  const nextArr = Array.from(next);
  if (store.settings.data?.controls) store.settings.data.controls.guestHiddenSites = nextArr;
  if (store.data?.controls) store.data.controls.guestHiddenSites = nextArr;
  fastPolicyPatch(
    { guestHiddenSites: nextArr },
    next.has(clean)
      ? t("settings.guestSiteHiddenToast", { name: displayName })
      : t("settings.guestSiteShownToast", { name: displayName })
  );
}

function toggleGuestModeImmediate(ev) {
  const on = ev.target.checked;
  fastPolicyPatch(
    { guestModeEnabled: on },
    on ? t("settings.guestOnToast") : t("settings.guestOffToast")
  );
}

function toggleVideoRehostImmediate(ev) {
  const on = ev.target.checked;
  if (store.settings.data?.controls) store.settings.data.controls.videoRehostEnabled = on;
  if (store.data?.controls) store.data.controls.videoRehostEnabled = on;
  fastPolicyPatch(
    { videoRehostEnabled: on },
    on ? t("settings.videoRehostOnToast") : t("settings.videoRehostOffToast")
  );
}

function toggleBackfillUsageImmediate(ev) {
  const on = ev.target.checked;
  backfillUsageChecked.value = on;
  if (store.settings.data?.sources) store.settings.data.sources.backfillImageUsage = on;
  fastPolicyPatch(
    { backfillImageUsage: on },
    on ? t("settings.backfillOnToast") : t("settings.backfillOffToast")
  );
}

function saveTrustedCdns() {
  fastPolicyPatch(
    { trustedCdnDomains: trustedCdnsInput.value.trim() },
    t("settings.cdnSavedToast")
  );
}

async function copyGuestStatusUrl() {
  const url = `${location.origin}/status`;
  try {
    await navigator.clipboard.writeText(url);
    toast(t("settings.guestCopiedToast", { url }));
  } catch (e) {
    toast(t("settings.guestLinkToast", { url }));
  }
}

function toggleGlobalFallback(ev) {
  const on = ev.target.checked;
  fastPolicyPatch({ fallbackEnabled: on }, on ? t("settings.masterFbOnToast") : t("settings.masterFbOffToast"));
}

function toggleImageBatchFanout(ev) {
  const on = ev.target.checked;
  if (store.settings.data?.controls) store.settings.data.controls.imageBatchFanout = on;
  if (store.data?.controls) store.data.controls.imageBatchFanout = on;
  fastPolicyPatch(
    { imageBatchFanout: on },
    on ? t("settings.batchFanoutOnToast") : t("settings.batchFanoutOffToast")
  );
}

function setMaxBatchN(val) {
  const clean = Math.max(1, Math.min(20, Math.floor(Number(val) || 10)));
  customBatchNInput.value = String(clean);
  if (store.settings.data?.controls) store.settings.data.controls.maxImageBatchN = clean;
  if (store.data?.controls) store.data.controls.maxImageBatchN = clean;
  fastPolicyPatch({ maxImageBatchN: clean }, t("settings.maxBatchNSetToast", { n: clean }));
}

function submitCustomBatchN() {
  const raw = Math.floor(Number(customBatchNInput.value));
  if (!Number.isFinite(raw) || raw < 1 || raw > 20) {
    toast(t("settings.maxBatchNRangeErr"), "warn");
    return;
  }
  setMaxBatchN(raw);
}

function setUpstreamTimeoutSec(val) {
  const clean = Math.max(30, Math.min(1800, Math.floor(Number(val) || 600)));
  customTimeoutSecInput.value = String(clean);
  if (store.settings.data?.controls) store.settings.data.controls.upstreamTimeoutSec = clean;
  if (store.data?.controls) store.data.controls.upstreamTimeoutSec = clean;
  fastPolicyPatch({ upstreamTimeoutSec: clean }, t("settings.upstreamTimeoutSetToast", { sec: clean }));
}

function submitCustomTimeoutSec() {
  const raw = Math.floor(Number(customTimeoutSecInput.value));
  if (!Number.isFinite(raw) || raw < 30 || raw > 1800) {
    toast(t("settings.upstreamTimeoutRangeErr"), "warn");
    return;
  }
  setUpstreamTimeoutSec(raw);
}

function setHopTimeoutSec(val) {
  const num = Math.floor(Number(val) || 0);
  const clean = num <= 0 ? 0 : Math.max(15, Math.min(1800, num));
  customHopTimeoutSecInput.value = String(clean);
  if (store.settings.data?.controls) store.settings.data.controls.hopTimeoutSec = clean;
  if (store.data?.controls) store.data.controls.hopTimeoutSec = clean;
  fastPolicyPatch(
    { hopTimeoutSec: clean },
    clean === 0 ? t("settings.hopTimeoutResetToast") : t("settings.hopTimeoutSetToast", { sec: clean })
  );
}

function submitCustomHopTimeoutSec() {
  const raw = Math.floor(Number(customHopTimeoutSecInput.value));
  if (!Number.isFinite(raw) || raw < 0 || (raw > 0 && raw < 15) || raw > 1800) {
    toast(t("settings.hopTimeoutRangeErr"), "warn");
    return;
  }
  setHopTimeoutSec(raw);
}

function buildStoragePayload() {
  return {
    section: "storage",
    mode: storageForm.value.mode,
    endpoint: storageForm.value.endpoint.trim(),
    region: storageForm.value.region.trim() || "auto",
    accessKeyId: storageForm.value.accessKeyId.trim(),
    secretAccessKey: storageForm.value.secretAccessKey.trim(),
    mediaBucket: storageForm.value.mediaBucket.trim(),
    imageBucket: storageForm.value.imageBucket.trim(),
    publicImageOrigin: storageForm.value.publicImageOrigin.trim(),
    publicMediaOrigin: storageForm.value.publicMediaOrigin.trim(),
    localMediaTtlHours: Math.max(0, Math.min(8760, Math.floor(Number(storageForm.value.localMediaTtlHours) || 0))),
    maxVideoIngestMb: Math.max(16, Math.min(1024, Math.floor(Number(storageForm.value.maxVideoIngestMb) || 256))),
  };
}

function buildGuardPayload() {
  return {
    section: "guard",
    enabled: Boolean(guardForm.value.enabled),
    scopeImage: Boolean(guardForm.value.scopeImage),
    scopeVideo: Boolean(guardForm.value.scopeVideo),
    scopeText: Boolean(guardForm.value.scopeText),
    blockedKeywords: guardForm.value.blockedKeywordsText,
    blockedRegexes: guardForm.value.blockedRegexesText,
    aiEnabled: Boolean(guardForm.value.aiEnabled),
    aiMode: guardForm.value.aiMode,
    aiBaseUrl: guardForm.value.aiBaseUrl.trim(),
    aiApiKey: guardForm.value.aiApiKey.trim(),
    aiModel: guardForm.value.aiModel.trim(),
    aiPrompt: guardForm.value.aiPrompt.trim(),
    aiTimeoutMs: Math.max(500, Math.min(30000, Math.floor(Number(guardForm.value.aiTimeoutMs) || 5000))),
    failOpen: Boolean(guardForm.value.failOpen),
    safetyResponseStatus: Math.floor(Number(guardForm.value.safetyResponseStatus)),
    safetyResponseMessage: String(guardForm.value.safetyResponseMessage ?? "").trim(),
  };
}

async function saveStorageConfig() {
  savingStorage.value = true;
  const ok = await postSettingsSection(buildStoragePayload(), t("settings.storageSaved"));
  savingStorage.value = false;
  if (ok) {
    storageForm.value.secretAccessKey = "";
    storageBaseline.value = snapshotStorageState();
  }
  return ok;
}

async function testStorageConnection() {
  testingStorage.value = true;
  storageTestRes.value = null;
  try {
    const r = await fetch(buildUrl("/ops/storage/test"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(buildStoragePayload()),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) {
      storageTestRes.value = { ok: false, message: d.error || ("HTTP " + r.status) };
      toast(storageTestRes.value.message, "danger");
    } else {
      const msg = `${d.mode === "r2" ? "S3/R2" : t("settings.storageLocalBadge")} OK (${d.target}) ${d.latencyMs}ms`;
      storageTestRes.value = { ok: true, message: msg };
      toast(msg);
    }
  } catch (e) {
    storageTestRes.value = { ok: false, message: e.message || t("common.networkError") };
    toast(storageTestRes.value.message, "danger");
  } finally {
    testingStorage.value = false;
  }
}

async function saveGuardConfig() {
  const st = Math.floor(Number(guardForm.value.safetyResponseStatus));
  if (!Number.isFinite(st) || st < 400 || st > 499) {
    toast(t("settings.guardSafetyStatusInvalid"), "warn");
    return false;
  }
  guardForm.value.safetyResponseStatus = st;
  savingGuard.value = true;
  const ok = await postSettingsSection(buildGuardPayload(), t("settings.guardSaved"));
  savingGuard.value = false;
  if (ok) {
    guardForm.value.aiApiKey = "";
    guardBaseline.value = snapshotGuardState();
  }
  return ok;
}

async function runGuardTest() {
  const txt = guardTestInput.value.trim();
  if (!txt) {
    toast(t("settings.guardTestEmpty"), "warn");
    return;
  }
  testingGuard.value = true;
  guardTestRes.value = null;
  try {
    const r = await fetch(buildUrl("/ops/guard/test"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        text: txt,
        scope: guardTestScope.value,
        guard: buildGuardPayload(),
      }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) {
      guardTestRes.value = { ok: false, allowed: false, message: d.error || ("HTTP " + r.status) };
      toast(guardTestRes.value.message, "danger");
    } else {
      guardTestRes.value = {
        ok: true,
        allowed: Boolean(d.allowed),
        stage: d.stage || "pass",
        reason: d.reason || "",
        latencyMs: Number(d.latencyMs || 0),
      };
    }
  } catch (e) {
    guardTestRes.value = { ok: false, allowed: false, message: e.message || t("common.networkError") };
    toast(guardTestRes.value.message, "danger");
  } finally {
    testingGuard.value = false;
  }
}

async function saveStorageAndGuardAndClose() {
  const ok1 = await saveStorageConfig();
  if (!ok1) return;
  await saveGuardConfig();
}

function setFbCap(val) {
  const clean = Math.max(0, Math.min(500, Math.floor(Number(val) || 0)));
  customCapInput.value = String(clean);
  patchControls({ fallbackConcurrencyLimit: clean }, clean > 0 ? t("settings.capSetToast", { n: clean }) : t("settings.capUnlimToast"));
}

function submitCustomCap() {
  const raw = (customCapInput.value || "").trim();
  const n = Number(raw);
  if (raw === "" || !Number.isFinite(n) || n < 0) {
    toast(t("settings.capRangeErr"), "warn");
    return;
  }
  setFbCap(n);
}

const monitorSites = computed(() => {
  const d = store.settings.data;
  return Array.isArray(d?.monitorSites) ? d.monitorSites : (d?.sources?.monitorSites || []);
});

// Tab 3: Sites & Notifications
function openAddSite() {
  store.settings.editingSite = null;
  store.modals.siteEditor = true;
}

function openEditSite(s) {
  store.settings.editingSite = s;
  store.modals.siteEditor = true;
}

function clickDeleteSite(sid) {
  if (store.settings.pendingDeleteSiteId !== sid) {
    store.settings.pendingDeleteSiteId = sid;
    setTimeout(() => {
      if (store.settings.pendingDeleteSiteId === sid) store.settings.pendingDeleteSiteId = "";
    }, 3200);
    return;
  }
  store.settings.pendingDeleteSiteId = "";
  postSettingsSection({ section: "sources", siteAction: "delete", siteId: sid }, t("settings.siteDeletedToast"));
}

async function toggleSiteGroupVis(sid, g) {
  const nextVis = !g.visible;
  g.visible = nextVis;
  await postSettingsSection(
    { section: "sources", siteAction: "toggle_group", siteId: sid, groupName: g.name, visible: nextVis },
    nextVis ? t("settings.groupShownToast", { name: g.name }) : t("settings.groupHiddenToast", { name: g.name })
  );
  resetSeriesCache();
  refreshStats(false, true);
}

function siteGroupLists(s) {
  const all = Array.isArray(s.discoveredSiteGroups) ? s.discoveredSiteGroups : [];
  const primary = all.filter((g) => g.visible || (g.total24h || 0) > 0);
  const collapsed = all.filter((g) => !(g.visible || (g.total24h || 0) > 0));
  const visCnt = all.filter((g) => g.visible).length;
  return { all, primary, collapsed, visCnt };
}

function toggleAlertsImmediate(ev) {
  alertsChecked.value = ev.target.checked;
  patchControls({ alertsEnabled: alertsChecked.value }, alertsChecked.value ? t("settings.feishuOnToast") : t("settings.feishuOffToast"));
}

function buildAlertPolicyPayload() {
  const f = alertPolicyForm.value;
  return {
    notifyUpstreamFault: Boolean(f.notifyUpstreamFault),
    notifyGroupHealth: Boolean(f.notifyGroupHealth),
    notifyPoolHealth: Boolean(f.notifyPoolHealth),
    notifyLowBalance: Boolean(f.notifyLowBalance),
    notifyRecovery: Boolean(f.notifyRecovery),
    faultHitThreshold: Math.max(1, Math.min(50, Math.floor(Number(f.faultHitThreshold) || 3))),
    faultCooldownMin: Math.max(5, Math.min(1440, Math.floor(Number(f.faultCooldownMin) || 60))),
    groupMinSamples: Math.max(1, Math.min(1000, Math.floor(Number(f.groupMinSamples) || 15))),
    groupFailRatePct: Math.max(10, Math.min(99, Number(f.groupFailRatePct) || 80)),
    groupConsecutiveChecks: Math.max(1, Math.min(10, Math.floor(Number(f.groupConsecutiveChecks) || 2))),
    groupCooldownMin: Math.max(5, Math.min(1440, Math.floor(Number(f.groupCooldownMin) || 30))),
    poolFailStreak: Math.max(1, Math.min(10, Math.floor(Number(f.poolFailStreak) || 2))),
    poolCooldownMin: Math.max(5, Math.min(1440, Math.floor(Number(f.poolCooldownMin) || 30))),
    lowBalanceCooldownMin: Math.max(15, Math.min(4320, Math.floor(Number(f.lowBalanceCooldownMin) || 360))),
  };
}

const savingSources = ref(false);

async function saveSources() {
  savingSources.value = true;
  const ok = await postSettingsSection({
    section: "sources",
    feishuWebhookUrl: feishuWebhookInput.value.trim(),
    alertsEnabled: alertsChecked.value,
    alertPolicy: buildAlertPolicyPayload(),
    newOpsPassword: newOpsPwdInput.value.trim(),
  }, t("common.saved"));
  savingSources.value = false;
  if (ok) {
    feishuWebhookInput.value = "";
    newOpsPwdInput.value = "";
    sourcesBaseline.value = snapshotSourcesState();
  }
  return ok;
}

async function pushFeishuTest() {
  pushingFeishu.value = true;
  try {
    const r = await fetch(buildUrl("/ops/notify", { site: store.site }), { method: "POST" });
    if (!r.ok) throw new Error("HTTP " + r.status);
    toast(t("settings.feishuPushOkToast"));
    refreshStats(false, false);
  } catch (e) {
    toast(t("settings.feishuPushFailToast"), "danger");
  } finally {
    setTimeout(() => { pushingFeishu.value = false; }, 900);
  }
}

async function hotReloadDisk() {
  try {
    const r = await fetch(buildUrl("/ops/reload"), { method: "POST" });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) throw new Error(d.error || ("HTTP " + r.status));
    toast(t("settings.reloadOkToast"));
    await loadSettingsCenter(true);
    refreshStats(false, true);
  } catch (e) {
    toast(t("settings.reloadFailToast", { err: e.message }), "danger");
  }
}

const feishuReady = computed(() => {
  const src = store.settings.data?.sources || {};
  return Boolean(src.feishuConfigured || src.hasFeishuWebhook);
});
</script>

<template>
  <div class="ka-backdrop" :class="{ open: store.modals.settings }" @click.self="onSettingsBackdropClick">
    <section class="ka-modal settings-wide" role="dialog" aria-modal="true" :aria-label="t('settings.title')">
      <header class="ka-modal-head">
        <div class="ka-modal-head-left">
          <strong class="ka-modal-title">{{ t("settings.title") }}</strong>
          <span v-if="isCurrentTabDirty" class="ka-badge warn" style="height:20px;padding:0 8px;font-size:10.5px">
            <span class="tag-dot"></span>{{ t("common.unsavedChanges") }}
          </span>
          <span v-else-if="anyFormTabDirty" class="ka-badge warn" style="height:20px;padding:0 8px;font-size:10.5px">
            <span class="tag-dot"></span>{{ t("common.otherTabUnsaved") }}
          </span>
          <span v-else-if="store.settings.activeTab === 'policies'" class="ka-badge ok" style="height:20px;padding:0 8px;font-size:10.5px">
            <span class="tag-dot"></span>{{ store.settings.persistedAt ? `${t("common.saved")} ${store.settings.persistedAt}` : t("settings.instantEffect") }}
          </span>
          <span v-else class="ka-badge" style="height:20px;padding:0 8px;font-size:10.5px">
            {{ store.settings.persistedAt ? `${t("common.saved")} ${store.settings.persistedAt}` : t("common.syncedBadge") }}
          </span>
        </div>
        <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="store.modals.settings = false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
        </button>
      </header>

      <template v-if="store.modals.settings">
        <div class="ka-modal-subbar">
          <div class="ka-subbar-tabs">
            <SegmentedTabs v-model="store.settings.activeTab" :options="tabOptions" size="sm" />
          </div>
        </div>

        <div class="ka-modal-body-scroll">
        <!-- TAB 1: GATEWAY POLICIES (All unified to cfg-compact-block rhythm) -->
        <div v-if="store.settings.activeTab === 'policies'" class="cfg-pane">
          <div class="ka-switch-group">
            <label class="ka-switch-card">
              <div class="ka-switch-info">
                <strong>{{ t("settings.masterFallback") }}</strong>
                <small>{{ t("settings.masterFallbackDesc") }}</small>
              </div>
              <input type="checkbox" class="ka-toggle" :checked="Boolean(controls.fallbackEnabled)" @change="toggleGlobalFallback" />
            </label>

            <div class="cfg-compact-block cfg-divider" :class="{ 'is-muted': !controls.fallbackEnabled }">
              <div class="cfg-compact-head">
                <div class="cfg-compact-title">
                  <strong>{{ t("settings.concurrencyCap") }}</strong>
                  <small class="mono">{{ capLiveNote }}</small>
                </div>
                <div class="cfg-num-ctrl">
                  <input
                    v-model="customCapInput"
                    type="number"
                    min="0"
                    max="500"
                    step="1"
                    class="fb-cap-input mono"
                    :placeholder="t('settings.capInputPh')"
                    @keydown.enter.prevent="submitCustomCap"
                  />
                  <button type="button" class="ka-btn xs" @click="submitCustomCap">{{ t("common.confirm") }}</button>
                </div>
              </div>
              <div class="fb-cap-presets">
                <button
                  v-for="cp in capPresets"
                  :key="cp.val"
                  type="button"
                  class="fb-cap-pill"
                  :class="{ mono: cp.val > 0, 'is-on': fbCapVal === cp.val }"
                  @click="setFbCap(cp.val)"
                >
                  {{ cp.label }}
                </button>
              </div>
            </div>
          </div>

          <div class="ka-switch-group">
            <label class="ka-switch-card">
              <div class="ka-switch-info">
                <strong>{{ t("settings.batchFanoutTitle") }}</strong>
                <small>{{ t("settings.batchFanoutDesc") }}</small>
              </div>
              <input type="checkbox" class="ka-toggle" :checked="imageBatchFanoutVal" @change="toggleImageBatchFanout" />
            </label>

            <div class="cfg-compact-block cfg-divider" :class="{ 'is-muted': !imageBatchFanoutVal }">
              <div class="cfg-compact-head">
                <div class="cfg-compact-title">
                  <strong>{{ t("settings.maxBatchNLabel") }}</strong>
                </div>
                <div class="cfg-num-ctrl">
                  <input
                    v-model="customBatchNInput"
                    type="number"
                    min="1"
                    max="20"
                    step="1"
                    class="fb-cap-input mono"
                    placeholder="1-20"
                    @keydown.enter.prevent="submitCustomBatchN"
                  />
                  <span class="cfg-num-unit mono">n</span>
                  <button type="button" class="ka-btn xs" @click="submitCustomBatchN">{{ t("common.confirm") }}</button>
                </div>
              </div>
              <div class="fb-cap-presets">
                <button
                  v-for="np in batchNPresets"
                  :key="np"
                  type="button"
                  class="fb-cap-pill mono"
                  :class="{ 'is-on': maxBatchNVal === np }"
                  @click="setMaxBatchN(np)"
                >
                  n={{ np }}
                </button>
              </div>
            </div>
          </div>

          <div class="ka-switch-group">
            <div class="cfg-compact-block">
              <div class="cfg-compact-head">
                <div class="cfg-compact-title">
                  <strong>{{ t("settings.upstreamTimeoutTitle") }}</strong>
                  <small>{{ t("settings.upstreamTimeoutDesc") }}</small>
                </div>
                <div class="cfg-num-ctrl">
                  <input
                    v-model="customTimeoutSecInput"
                    type="number"
                    min="30"
                    max="1800"
                    step="10"
                    class="fb-cap-input mono"
                    placeholder="30-1800"
                    @keydown.enter.prevent="submitCustomTimeoutSec"
                  />
                  <span class="cfg-num-unit mono">s</span>
                  <button type="button" class="ka-btn xs" @click="submitCustomTimeoutSec">{{ t("common.confirm") }}</button>
                </div>
              </div>
              <div class="fb-cap-presets">
                <button
                  v-for="tp in timeoutSecPresets"
                  :key="tp.val"
                  type="button"
                  class="fb-cap-pill mono"
                  :class="{ 'is-on': upstreamTimeoutSecVal === tp.val }"
                  @click="setUpstreamTimeoutSec(tp.val)"
                >
                  {{ tp.label }}
                </button>
              </div>
            </div>

            <div class="cfg-compact-block cfg-divider">
              <div class="cfg-compact-head">
                <div class="cfg-compact-title">
                  <strong>{{ t("settings.hopTimeoutTitle") }}</strong>
                  <small>{{ t("settings.hopTimeoutDesc") }}</small>
                </div>
                <div class="cfg-num-ctrl">
                  <input
                    v-model="customHopTimeoutSecInput"
                    type="number"
                    min="0"
                    max="1800"
                    step="10"
                    class="fb-cap-input mono"
                    placeholder="0"
                    @keydown.enter.prevent="submitCustomHopTimeoutSec"
                  />
                  <span class="cfg-num-unit mono">s</span>
                  <button type="button" class="ka-btn xs" @click="submitCustomHopTimeoutSec">{{ t("common.confirm") }}</button>
                </div>
              </div>
              <div class="fb-cap-presets">
                <button
                  v-for="hp in hopTimeoutPresets"
                  :key="hp.val"
                  type="button"
                  class="fb-cap-pill mono"
                  :class="{ 'is-on': hopTimeoutSecVal === hp.val }"
                  @click="setHopTimeoutSec(hp.val)"
                >
                  {{ hp.label }}
                </button>
              </div>
            </div>
          </div>

          <div class="ka-switch-group">
            <div class="cfg-compact-block">
              <div class="cfg-compact-head">
                <div class="cfg-compact-title">
                  <strong>{{ t("settings.healthExcludeTitle") }}</strong>
                  <small>{{ t("settings.healthExcludeDesc") }}</small>
                </div>
                <span class="ka-badge mono">{{ healthExcludeBadge }}</span>
              </div>
              <div class="alert-cat-chips">
                <button
                  v-for="opt in healthExcludeOptions"
                  :key="opt.code"
                  type="button"
                  class="choice-chip mono"
                  :class="{ 'is-on': healthExcludeCodesVal.includes(opt.code) }"
                  @click="toggleHealthExcludeCode(opt.code)"
                >
                  <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                  <span>{{ opt.label }}</span>
                </button>
              </div>
            </div>
          </div>

          <div class="ka-switch-group">
            <label class="ka-switch-card">
              <div class="ka-switch-info">
                <strong>{{ t("settings.backfillTitle") }}</strong>
                <small>{{ t("settings.backfillDesc") }}</small>
              </div>
              <input type="checkbox" class="ka-toggle" :checked="backfillUsageChecked" @change="toggleBackfillUsageImmediate" />
            </label>

            <label class="ka-switch-card cfg-divider">
              <div class="ka-switch-info">
                <strong>{{ t("settings.videoRehost") }}</strong>
                <small>{{ t("settings.videoRehostDesc") }}</small>
              </div>
              <input type="checkbox" class="ka-toggle" :checked="videoRehostChecked" @change="toggleVideoRehostImmediate" />
            </label>
            <div v-if="videoRehostChecked" class="cfg-compact-block cfg-divider">
              <div style="font-size:11.5px;color:var(--st-text-2);font-weight:560">{{ t("settings.cdnWhitelistLabel") }}</div>
              <div class="guard-test-row">
                <input
                  v-model="trustedCdnsInput"
                  class="ka-input mono"
                  style="flex:1;min-width:0"
                  type="text"
                  :placeholder="t('settings.cdnWhitelistPh')"
                  @keydown.enter.prevent="saveTrustedCdns"
                />
                <button type="button" class="ka-btn sm" style="flex-shrink:0" @click="saveTrustedCdns">{{ t("common.confirm") }}</button>
              </div>
            </div>
          </div>
        </div>

        <!-- TAB 2: RUNTIME MEDIA STORAGE (Flat cfg-section + single-layer card) -->
        <div v-else-if="store.settings.activeTab === 'storage'" class="cfg-pane">
          <div class="cfg-section">
            <div class="cfg-section-head">
              <div class="cfg-section-title">
                <span>{{ t("settings.storageCardTitle") }}</span>
                <span class="ka-badge" :class="storageForm.effectiveMode === 'r2' ? 'ok' : 'info'" style="height:20px;padding:0 8px;font-size:10.5px">
                  <span class="tag-dot"></span>{{ storageForm.effectiveMode === "r2" ? t("settings.storageR2Badge") : t("settings.storageLocalBadge") }}
                </span>
              </div>
              <div class="cfg-section-acts">
                <button type="button" class="ka-btn xs" :disabled="testingStorage" @click="testStorageConnection">
                  {{ testingStorage ? t("settings.testingBtn") : t("settings.storageTestBtn") }}
                </button>
              </div>
            </div>
            <div class="ka-switch-group">
              <div class="cfg-card-body">
                <div class="cfg-inline-row">
                  <div class="cfg-compact-title">
                    <strong>{{ t("settings.storageModeLabel") }}</strong>
                    <small>{{ storageForm.mode === "r2" ? t("settings.storageR2Desc") : t("settings.storageLocalDesc", { hours: storageForm.localMediaTtlHours }) }}</small>
                  </div>
                  <SegmentedTabs v-model="storageForm.mode" :options="storageModeOptions" size="xs" />
                </div>

                <div v-if="storageTestRes" class="ka-badge wrap" :class="storageTestRes.ok ? 'ok' : 'danger'" style="align-self:flex-start">
                  <span class="tag-dot"></span>{{ storageTestRes.message }}
                </div>

                <div class="ka-form-grid">
                  <div class="ka-field">
                    <label>{{ t("settings.storageTtlLabel") }}</label>
                    <input v-model.number="storageForm.localMediaTtlHours" class="ka-input mono" type="number" min="0" max="8760" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("settings.storageMaxVideoLabel") }}</label>
                    <input v-model.number="storageForm.maxVideoIngestMb" class="ka-input mono" type="number" min="16" max="1024" />
                  </div>
                  <div class="ka-field full">
                    <label>{{ t("settings.storagePublicMediaLabel") }}</label>
                    <input v-model="storageForm.publicMediaOrigin" class="ka-input mono" type="text" placeholder="https://media.example.com" />
                  </div>

                  <template v-if="storageForm.mode === 'r2'">
                    <div class="ka-field">
                      <label>{{ t("settings.storageEndpointLabel") }}</label>
                      <input v-model="storageForm.endpoint" class="ka-input mono" type="text" placeholder="https://<account_id>.r2.cloudflarestorage.com" />
                    </div>
                    <div class="ka-field">
                      <label>{{ t("settings.storageRegionLabel") }}</label>
                      <input v-model="storageForm.region" class="ka-input mono" type="text" placeholder="auto" />
                    </div>
                    <div class="ka-field">
                      <label>Access Key ID</label>
                      <input v-model="storageForm.accessKeyId" class="ka-input mono" type="text" autocomplete="off" placeholder="R2 / S3 Access Key ID" />
                    </div>
                    <div class="ka-field">
                      <label>Secret Access Key</label>
                      <input
                        v-model="storageForm.secretAccessKey"
                        class="ka-input mono"
                        type="password"
                        autocomplete="new-password"
                        :placeholder="storageForm.hasSecretAccessKey ? t('settings.feishuWebhookConfigured') : 'R2 / S3 Secret Access Key'"
                      />
                    </div>
                    <div class="ka-field">
                      <label>{{ t("settings.storageImageBucketLabel") }}</label>
                      <input v-model="storageForm.imageBucket" class="ka-input mono" type="text" placeholder="aigate-images" />
                    </div>
                    <div class="ka-field">
                      <label>{{ t("settings.storageMediaBucketLabel") }}</label>
                      <input v-model="storageForm.mediaBucket" class="ka-input mono" type="text" placeholder="aigate-media" />
                    </div>
                    <div class="ka-field full">
                      <label>{{ t("settings.storagePublicImageLabel") }}</label>
                      <input v-model="storageForm.publicImageOrigin" class="ka-input mono" type="text" placeholder="https://cdn.example.com" />
                    </div>
                  </template>
                </div>
              </div>
            </div>
          </div>
        </div>

        <!-- TAB 3: PRE-REQUEST CONTENT GUARD (Clean flat sections, zero nested st-panel) -->
        <div v-else-if="store.settings.activeTab === 'guard'" class="cfg-pane">
          <div class="ka-switch-group">
            <label class="ka-switch-card">
              <div class="ka-switch-info">
                <strong style="display:inline-flex;align-items:center;gap:7px">
                  <span>{{ t("settings.guardCardTitle") }}</span>
                  <span class="ka-badge" :class="guardForm.enabled ? 'ok' : ''" style="height:18px;padding:0 7px;font-size:10px">
                    <span v-if="guardForm.enabled" class="tag-dot"></span>{{ guardForm.enabled ? t("settings.guardOnBadge") : t("settings.guardOffBadge") }}
                  </span>
                </strong>
                <small>{{ t("settings.guardCardDesc") }}</small>
              </div>
              <input v-model="guardForm.enabled" type="checkbox" class="ka-toggle" />
            </label>

            <div class="cfg-card-body cfg-divider">
              <div class="ka-form-grid safety-resp-grid">
                <div class="ka-field">
                  <label>{{ t("settings.guardSafetyStatusLabel") }}</label>
                  <input
                    v-model.number="guardForm.safetyResponseStatus"
                    class="ka-input mono"
                    type="number"
                    min="400"
                    max="499"
                    placeholder="451"
                  />
                </div>
                <div class="ka-field">
                  <label>{{ t("settings.guardSafetyMsgLabel") }}</label>
                  <input
                    v-model="guardForm.safetyResponseMessage"
                    class="ka-input"
                    type="text"
                    maxlength="500"
                    :placeholder="guardForm.defaultSafetyResponseMessage || 'prompt or image unsafe'"
                  />
                </div>
              </div>

              <div class="cfg-inline-row">
                <span style="font-size:11.5px;color:var(--st-text-2);font-weight:560">{{ t("settings.guardScopeLabel") }}</span>
                <div class="alert-cat-chips">
                  <button type="button" class="choice-chip" :class="{ 'is-on': guardForm.scopeImage }" @click="guardForm.scopeImage = !guardForm.scopeImage">
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ t("settings.guardScopeImage") }}</span>
                  </button>
                  <button type="button" class="choice-chip" :class="{ 'is-on': guardForm.scopeVideo }" @click="guardForm.scopeVideo = !guardForm.scopeVideo">
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ t("settings.guardScopeVideo") }}</span>
                  </button>
                  <button type="button" class="choice-chip" :class="{ 'is-on': guardForm.scopeText }" @click="guardForm.scopeText = !guardForm.scopeText">
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ t("settings.guardScopeText") }}</span>
                  </button>
                </div>
              </div>

              <div class="ka-form-grid">
                <div class="ka-field">
                  <label>{{ t("settings.guardKeywordsLabel") }}</label>
                  <textarea
                    v-model="guardForm.blockedKeywordsText"
                    class="ka-input mono"
                    rows="3"
                    :placeholder="t('settings.guardKeywordsPh')"
                  ></textarea>
                </div>
                <div class="ka-field">
                  <label>{{ t("settings.guardRegexLabel") }}</label>
                  <textarea
                    v-model="guardForm.blockedRegexesText"
                    class="ka-input mono"
                    rows="3"
                    :placeholder="t('settings.guardRegexPh')"
                  ></textarea>
                </div>
              </div>
            </div>
          </div>

          <div class="ka-switch-group">
            <label class="ka-switch-card">
              <div class="ka-switch-info">
                <strong>{{ t("settings.guardAiTitle") }}</strong>
                <small>{{ t("settings.guardAiDesc") }}</small>
              </div>
              <input v-model="guardForm.aiEnabled" type="checkbox" class="ka-toggle" />
            </label>

            <div v-if="guardForm.aiEnabled" class="cfg-card-body cfg-divider">
              <div class="cfg-inline-row">
                <span style="font-size:11.5px;color:var(--st-text-2);font-weight:560">{{ t("settings.guardAiModeLabel") }}</span>
                <SegmentedTabs v-model="guardForm.aiMode" :options="aiGuardModeOptions" size="xs" />
              </div>
              <div class="ka-form-grid">
                <div class="ka-field">
                  <label>{{ t("settings.guardAiUrlLabel") }}</label>
                  <input v-model="guardForm.aiBaseUrl" class="ka-input mono" type="text" placeholder="https://api.openai.com/v1" />
                </div>
                <div class="ka-field">
                  <label>{{ t("settings.guardAiKeyLabel") }}</label>
                  <input
                    v-model="guardForm.aiApiKey"
                    class="ka-input mono"
                    type="password"
                    autocomplete="new-password"
                    :placeholder="guardForm.hasAiApiKey ? t('settings.feishuWebhookConfigured') : 'sk-...'"
                  />
                </div>
                <div class="ka-field">
                  <label>{{ t("settings.guardAiModelLabel") }}</label>
                  <input
                    v-model="guardForm.aiModel"
                    class="ka-input mono"
                    type="text"
                    :placeholder="guardForm.aiMode === 'moderation' ? 'omni-moderation-latest' : 'gpt-4o-mini'"
                  />
                </div>
                <div class="ka-field">
                  <label>{{ t("settings.guardAiTimeoutLabel") }}</label>
                  <input v-model.number="guardForm.aiTimeoutMs" class="ka-input mono" type="number" min="500" max="30000" step="500" />
                </div>
                <div v-if="guardForm.aiMode === 'chat'" class="ka-field full">
                  <label>{{ t("settings.guardAiPromptLabel") }}</label>
                  <textarea
                    v-model="guardForm.aiPrompt"
                    class="ka-input"
                    rows="2"
                    :placeholder="guardForm.defaultAiPrompt || t('settings.guardAiPromptPh')"
                  ></textarea>
                </div>
              </div>
              <label class="ka-switch-card" style="padding:8px 0 0">
                <div class="ka-switch-info">
                  <strong>{{ t("settings.guardFailOpenTitle") }}</strong>
                  <small>{{ t("settings.guardFailOpenDesc") }}</small>
                </div>
                <input v-model="guardForm.failOpen" type="checkbox" class="ka-toggle" />
              </label>
            </div>
          </div>

          <div class="ka-switch-group">
            <div class="cfg-compact-block">
              <div class="cfg-compact-head">
                <span style="font-size:12px;color:var(--st-text);font-weight:600">{{ t("settings.guardTestTitle") }}</span>
                <SegmentedTabs v-model="guardTestScope" :options="guardTestScopeOptions" size="xs" />
              </div>
              <div class="guard-test-row">
                <input
                  v-model="guardTestInput"
                  class="ka-input"
                  style="flex:1;min-width:0"
                  type="text"
                  :placeholder="t('settings.guardTestPh')"
                  @keydown.enter.prevent="runGuardTest"
                />
                <button type="button" class="ka-btn sm" style="flex-shrink:0" :disabled="testingGuard" @click="runGuardTest">
                  {{ testingGuard ? t("settings.testingBtn") : t("settings.guardTestBtn") }}
                </button>
              </div>
              <div v-if="guardTestRes" style="display:flex;align-items:center;gap:8px;flex-wrap:wrap">
                <span class="ka-badge wrap" :class="!guardTestRes.ok ? 'danger' : (guardTestRes.allowed ? 'ok' : 'danger')">
                  <span class="tag-dot"></span>
                  <template v-if="!guardTestRes.ok">{{ guardTestRes.message }}</template>
                  <template v-else-if="guardTestRes.allowed">{{ t("settings.guardTestAllowed", { stage: guardTestRes.stage, ms: guardTestRes.latencyMs }) }}</template>
                  <template v-else>{{ t("settings.guardTestBlocked", { status: guardForm.safetyResponseStatus || 451, stage: guardTestRes.stage, ms: guardTestRes.latencyMs }) }}</template>
                </span>
                <span v-if="guardTestRes.reason" class="mono" style="font-size:11px;color:var(--st-text-3)">{{ guardTestRes.reason }}</span>
              </div>
            </div>
          </div>
        </div>

        <!-- TAB 4: MONITOR SITES, GUEST PAGE & ALERTS/SECURITY (Clear instant vs form separation) -->
        <div v-else class="cfg-pane">
          <div class="cfg-section">
            <div class="cfg-section-head">
              <div class="cfg-section-title">
                <span>{{ t("settings.newApiSites") }}</span>
                <span class="ka-badge ok" style="height:18px;padding:0 7px;font-size:10px">{{ t("settings.instantEffect") }}</span>
              </div>
              <button type="button" class="ka-btn xs primary" @click="openAddSite">{{ t("settings.addSite") }}</button>
            </div>

            <div v-if="!monitorSites.length" style="padding:18px;text-align:center;color:var(--st-text-3);background:var(--st-inset);border-radius:12px;border:1px solid var(--st-border);font-size:12px">
              {{ t("settings.sitesEmpty") }}
            </div>
            <div v-else style="display:flex;flex-direction:column;gap:8px">
              <div
                v-for="s in monitorSites"
                :key="s.id"
                class="mgr-pool-item"
                style="flex-direction:column;align-items:stretch;gap:6px"
              >
                <div class="site-item-head">
                  <div style="display:flex;flex-direction:column;gap:3px;min-width:0;flex:1">
                    <div style="display:flex;align-items:center;gap:7px;flex-wrap:wrap">
                      <strong style="font-size:13px;color:var(--st-text)">{{ s.name || s.id }}</strong>
                      <span class="ka-badge mono" :class="s.provider === 'sub2api' ? 'purple' : 'info'" style="height:20px;padding:0 7px;font-size:10.5px">{{ s.provider === "sub2api" ? "Sub2API" : "New-API" }}</span>
                      <span v-if="s.connected" class="ka-badge ok" style="height:20px;padding:0 8px;font-size:11px"><span class="tag-dot"></span>{{ t("settings.siteConnected") }}</span>
                      <span v-else-if="s.hasAccessToken" class="ka-badge warn" style="height:20px;padding:0 8px;font-size:11px"><span class="tag-dot"></span>{{ t("settings.sitePending") }}</span>
                      <span v-else class="ka-badge danger" style="height:20px;padding:0 8px;font-size:11px"><span class="tag-dot"></span>{{ t("settings.siteNoToken") }}</span>
                    </div>
                    <span class="mono site-origin-txt">{{ s.origin || "" }}<template v-if="s.provider !== 'sub2api'"> | UID {{ s.userId || "1" }}</template></span>
                    <span v-if="!s.connected && s.lastError" style="font-size:11px;color:var(--st-warn);word-break:break-word">{{ s.lastError }}</span>
                  </div>
                  <div class="site-item-acts">
                    <button type="button" class="ka-btn xs" @click="openEditSite(s)">{{ t("common.edit") }}</button>
                    <button type="button" class="ka-btn xs danger" @click="clickDeleteSite(s.id)">
                      {{ store.settings.pendingDeleteSiteId === s.id ? t("common.confirmDelete") : t("common.delete") }}
                    </button>
                  </div>
                </div>

                <template v-for="gl in [siteGroupLists(s)]" :key="s.id + '_gl'">
                  <div v-if="gl.all.length > 0" class="site-grp-vis-wrap">
                    <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;font-size:11px;color:var(--st-text-3)">
                      <span>{{ t("settings.visibleGroupsHint") }}</span>
                      <span class="mono">{{ t("settings.visibleCount", { vis: gl.visCnt, total: gl.all.length }) }}</span>
                    </div>
                    <div v-if="gl.primary.length > 0" class="site-grp-chips">
                      <button
                        v-for="g in gl.primary"
                        :key="g.name"
                        type="button"
                        class="site-grp-chip"
                        :class="{ 'is-vis': g.visible }"
                        :title="`24h ${fmtNum(g.total24h || 0)}`"
                        @click="toggleSiteGroupVis(s.id, g)"
                      >
                        <span class="vis-ind"></span>
                        <span>{{ g.name }}</span>
                        <span v-if="g.total24h > 0" class="site-grp-cnt-tag mono">{{ fmtCompactCn(g.total24h) }}</span>
                      </button>
                    </div>
                    <div v-if="gl.collapsed.length > 0" class="site-grp-more-bar">
                      <button
                        type="button"
                        class="cfg-fold-trigger"
                        :class="{ 'is-open': store.settings.expandedInactiveSites[s.id] }"
                        @click="store.settings.expandedInactiveSites[s.id] = !store.settings.expandedInactiveSites[s.id]"
                      >
                        <span class="chev">▸</span>
                        <span>{{ store.settings.expandedInactiveSites[s.id] ? t("settings.collapseInactive", { n: gl.collapsed.length }) : t("settings.expandInactive", { n: gl.collapsed.length }) }}</span>
                      </button>
                    </div>
                    <div
                      v-if="gl.collapsed.length > 0 && store.settings.expandedInactiveSites[s.id]"
                      class="site-grp-chips"
                      style="padding-top:4px;border-top:1px dashed var(--st-border)"
                    >
                      <button
                        v-for="g in gl.collapsed"
                        :key="g.name"
                        type="button"
                        class="site-grp-chip"
                        :class="{ 'is-vis': g.visible }"
                        :title="`24h ${fmtNum(g.total24h || 0)}`"
                        @click="toggleSiteGroupVis(s.id, g)"
                      >
                        <span class="vis-ind"></span>
                        <span>{{ g.name }}</span>
                      </button>
                    </div>
                  </div>
                </template>
              </div>
            </div>

            <div class="ka-switch-group">
              <div class="ka-switch-card">
                <div class="ka-switch-info">
                  <strong>{{ t("settings.guestMode") }}</strong>
                </div>
                <div class="ka-switch-acts">
                  <button v-if="guestModeChecked" type="button" class="ka-btn xs" @click="copyGuestStatusUrl">{{ t("settings.copyLink") }}</button>
                  <input type="checkbox" class="ka-toggle" :checked="guestModeChecked" @change="toggleGuestModeImmediate" />
                </div>
              </div>
              <div v-if="guestModeChecked && guestCandidateSites.length > 0" class="cfg-compact-block cfg-divider">
                <span style="font-size:11px;color:var(--st-text-3)">{{ t("settings.guestVisibleSites") }}</span>
                <div class="alert-cat-chips">
                  <button
                    v-for="ms in guestCandidateSites"
                    :key="ms.id"
                    type="button"
                    class="choice-chip"
                    :class="{ 'is-on': isSiteVisibleToGuest(ms.id) }"
                    @click="toggleGuestSiteVisibility(ms.id)"
                  >
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ ms.name || ms.id }}</span>
                  </button>
                </div>
              </div>
            </div>
          </div>

          <div class="cfg-section">
            <div class="cfg-section-head">
              <div class="cfg-section-title">
                <span>{{ t("settings.alertsSecurity") }}</span>
                <span class="ka-badge" :class="{ ok: feishuReady }" style="height:18px;padding:0 7px;font-size:10px">
                  <span v-if="feishuReady" class="tag-dot"></span>{{ feishuReady ? t("settings.alertsReady") : t("common.unconfigured") }}
                </span>
              </div>
              <button type="button" class="ka-btn xs" :disabled="pushingFeishu" @click="pushFeishuTest">{{ t("settings.testPush") }}</button>
            </div>

            <div class="ka-switch-group">
              <label class="ka-switch-card">
                <div class="ka-switch-info">
                  <strong>{{ t("settings.feishuAlertTitle") }}</strong>
                  <small>{{ t("settings.feishuAlertDesc") }}</small>
                </div>
                <input v-model="alertsChecked" type="checkbox" class="ka-toggle" />
              </label>

              <div v-if="alertsChecked" class="cfg-card-body cfg-divider alert-policy-box">
                <div class="cfg-compact-head">
                  <span style="font-size:11.5px;color:var(--st-text-2);font-weight:560">{{ t("settings.alertPolicyTitle") }}</span>
                  <span class="fb-quick-actions">
                    <button type="button" class="ka-btn xs" @click="applyAlertPreset('calm')">{{ t("settings.alertPresetCalm") }}</button>
                    <button type="button" class="ka-btn xs" @click="applyAlertPreset('sensitive')">{{ t("settings.alertPresetSensitive") }}</button>
                    <button type="button" class="ka-btn xs" @click="applyAlertPreset('billing_only')">{{ t("settings.alertPresetBilling") }}</button>
                  </span>
                </div>
                <div class="alert-cat-chips">
                  <button
                    type="button"
                    class="choice-chip"
                    :class="{ 'is-on': alertPolicyForm.notifyUpstreamFault }"
                    @click="alertPolicyForm.notifyUpstreamFault = !alertPolicyForm.notifyUpstreamFault"
                  >
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ t("settings.alertCatFault") }}</span>
                  </button>
                  <button
                    type="button"
                    class="choice-chip"
                    :class="{ 'is-on': alertPolicyForm.notifyGroupHealth }"
                    @click="alertPolicyForm.notifyGroupHealth = !alertPolicyForm.notifyGroupHealth"
                  >
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ t("settings.alertCatGroup") }}</span>
                  </button>
                  <button
                    type="button"
                    class="choice-chip"
                    :class="{ 'is-on': alertPolicyForm.notifyPoolHealth }"
                    @click="alertPolicyForm.notifyPoolHealth = !alertPolicyForm.notifyPoolHealth"
                  >
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ t("settings.alertCatPool") }}</span>
                  </button>
                  <button
                    type="button"
                    class="choice-chip"
                    :class="{ 'is-on': alertPolicyForm.notifyLowBalance }"
                    @click="alertPolicyForm.notifyLowBalance = !alertPolicyForm.notifyLowBalance"
                  >
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ t("settings.alertCatBalance") }}</span>
                  </button>
                  <button
                    type="button"
                    class="choice-chip"
                    :class="{ 'is-on': alertPolicyForm.notifyRecovery }"
                    @click="alertPolicyForm.notifyRecovery = !alertPolicyForm.notifyRecovery"
                  >
                    <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                    <span>{{ t("settings.alertCatRecovery") }}</span>
                  </button>
                </div>
                <button
                  type="button"
                  class="cfg-fold-trigger"
                  :class="{ 'is-open': showAlertAdvanced }"
                  @click="showAlertAdvanced = !showAlertAdvanced"
                >
                  <span class="chev">▸</span>
                  <span>{{ t("settings.alertAdvancedToggle") }}</span>
                </button>
                <div v-if="showAlertAdvanced" class="alert-param-grid">
                  <div class="ka-field">
                    <label>{{ t("settings.alertFaultHits") }}</label>
                    <input v-model.number="alertPolicyForm.faultHitThreshold" class="ka-input mono" type="number" min="1" max="50" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("settings.alertFaultCooldown") }}</label>
                    <input v-model.number="alertPolicyForm.faultCooldownMin" class="ka-input mono" type="number" min="5" max="1440" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("settings.alertBalanceCooldown") }}</label>
                    <input v-model.number="alertPolicyForm.lowBalanceCooldownMin" class="ka-input mono" type="number" min="15" max="4320" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("settings.alertGroupSamples") }}</label>
                    <input v-model.number="alertPolicyForm.groupMinSamples" class="ka-input mono" type="number" min="1" max="1000" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("settings.alertGroupRate") }}</label>
                    <input v-model.number="alertPolicyForm.groupFailRatePct" class="ka-input mono" type="number" min="10" max="99" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("settings.alertGroupStreak") }}</label>
                    <input v-model.number="alertPolicyForm.groupConsecutiveChecks" class="ka-input mono" type="number" min="1" max="10" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("settings.alertGroupCooldown") }}</label>
                    <input v-model.number="alertPolicyForm.groupCooldownMin" class="ka-input mono" type="number" min="5" max="1440" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("settings.alertPoolStreak") }}</label>
                    <input v-model.number="alertPolicyForm.poolFailStreak" class="ka-input mono" type="number" min="1" max="10" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("settings.alertPoolCooldown") }}</label>
                    <input v-model.number="alertPolicyForm.poolCooldownMin" class="ka-input mono" type="number" min="5" max="1440" />
                  </div>
                </div>
              </div>

              <div class="cfg-card-body cfg-divider">
                <div class="ka-form-grid">
                  <div class="ka-field full">
                    <label>{{ t("settings.feishuWebhookLabel") }}</label>
                    <input
                      v-model="feishuWebhookInput"
                      class="ka-input mono"
                      type="password"
                      autocomplete="new-password"
                      :placeholder="store.settings.data?.sources?.hasFeishuWebhook ? t('settings.feishuWebhookConfigured') : 'https://open.feishu.cn/open-apis/bot/v2/hook/...'"
                    />
                  </div>
                  <div class="ka-field full">
                    <label>{{ t("settings.opsPwdLabel") }}</label>
                    <input
                      v-model="newOpsPwdInput"
                      class="ka-input mono"
                      type="password"
                      autocomplete="new-password"
                      :placeholder="t('settings.opsPwdPh')"
                    />
                  </div>
                </div>
              </div>
            </div>
          </div>
        </div>
        </div>

        <footer class="ka-modal-foot-bar">
          <button type="button" class="ka-btn" :title="t('settings.reloadTip')" @click="hotReloadDisk">
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16"/><path d="M16 16h5v5"/></svg>
            <span>{{ t("settings.reloadConfig") }}</span>
          </button>
          <div class="ka-modal-foot-actions">
            <template v-if="store.settings.activeTab === 'storage'">
              <button type="button" class="ka-btn" @click="store.modals.settings = false">{{ t("common.close") }}</button>
              <button type="button" class="ka-btn primary" :disabled="savingStorage" @click="saveStorageConfig">{{ savingStorage ? t("common.saving") : t("common.save") }}</button>
            </template>
            <template v-else-if="store.settings.activeTab === 'guard'">
              <button type="button" class="ka-btn" @click="store.modals.settings = false">{{ t("common.close") }}</button>
              <button type="button" class="ka-btn primary" :disabled="savingGuard" @click="saveGuardConfig">{{ savingGuard ? t("common.saving") : t("common.save") }}</button>
            </template>
            <template v-else-if="store.settings.activeTab === 'sources'">
              <button type="button" class="ka-btn" @click="store.modals.settings = false">{{ t("common.close") }}</button>
              <button type="button" class="ka-btn primary" :disabled="savingSources" @click="saveSources">{{ savingSources ? t("common.saving") : t("common.save") }}</button>
            </template>
            <button v-else type="button" class="ka-btn primary" @click="store.modals.settings = false">{{ t("common.close") }}</button>
          </div>
        </footer>
      </template>
    </section>
  </div>
</template>
