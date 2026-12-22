<script setup>
import { ref, computed, watch } from "vue";
import CustomSelect from "./CustomSelect.vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import { store, toast, postSettingsSection, openRuleEditorModal } from "../state/store";
import { formatRuleName, formatRuleDesc } from "../utils/format";
import { t } from "../i18n";

const isEdit = ref(false);
const editIdx = ref(-1);
const showAdvanced = ref(false);
const saving = ref(false);

const INVALID_KEY_RE = /[^\x21-\x7e]/;
function hasInvalidKeyChars(raw) {
  const s = String(raw || "").trim();
  return Boolean(s && INVALID_KEY_RE.test(s));
}
function sanitizeKeyValue(raw) {
  return String(raw || "").trim().replace(/^bearer\s+/i, "").replace(/[^\x21-\x7e]+/g, "");
}

const form = ref({
  id: "",
  label: "",
  prefix: "/openai",
  protoMode: "openai_image",
  kind: "openai",
  rule: "openai-image",
  primary_mode: "origin", // "pools" | "origin"
  primary_pools: [],
  primary_origin: "",
  fallback_origin: "",
  fallback_pools: [],
  fallback_chain: [],
  enable_fallback: false,
  size_intercept_enabled: false,
  fallback_retries: 0,
  timeout_sec: 0,
  fallback_group: "",
  folder: "img",
  oss_origin: "",
  direct_fallback_models_str: "",
  model_map_str: "",
});

const stepModeOptions = computed(() => [
  { value: "pools", label: t("channelModal.stepModePools") },
  { value: "origin", label: t("channelModal.stepModeOrigin") },
]);

const routeTimeoutPresets = computed(() => [
  { val: 0, label: t("settings.hopTimeoutFollowGlobal") },
  { val: 180, label: "3m" },
  { val: 300, label: "5m" },
  { val: 600, label: "10m" },
  { val: 1200, label: "20m" },
]);

function serializeModelMap(mm) {
  if (!mm || typeof mm !== "object") return "";
  return Object.entries(mm)
    .filter(([k, v]) => k && v)
    .map(([k, v]) => `${k}=${v}`)
    .join(", ");
}

function parseModelMapStr(raw) {
  const out = {};
  for (const seg of String(raw || "").split(/[,;\n，；]+/)) {
    const tSeg = seg.trim();
    if (!tSeg) continue;
    const m = tSeg.match(/^(.+?)\s*(?:->|=|:)\s*(.+)$/);
    if (m && m[1].trim() && m[2].trim()) {
      out[m[1].trim()] = m[2].trim();
    }
  }
  return out;
}

function parseStatusListStr(raw) {
  const out = [];
  for (const seg of String(raw || "").split(/[,;\s，；]+/)) {
    const n = Math.floor(Number(seg.trim()));
    if (Number.isFinite(n) && n >= 400 && n <= 599 && !out.includes(n)) {
      out.push(n);
    }
  }
  return out;
}

function makeChainStepUi(step = {}) {
  const pools = Array.isArray(step.pools) ? step.pools.filter(Boolean) : [];
  const origin = String(step.origin || "").trim();
  const mode = pools.length > 0 ? "pools" : (origin ? "origin" : (availablePools.value.length > 0 ? "pools" : "origin"));
  const modelsStr = Array.isArray(step.models) ? step.models.join(", ") : "";
  const statusStr = Array.isArray(step.retry_status) ? step.retry_status.join(", ") : "";
  const abortStatusStr = Array.isArray(step.abort_status) ? step.abort_status.join(", ") : "";
  const retryKwStr = Array.isArray(step.retry_keywords) ? step.retry_keywords.join(", ") : "";
  const abortKwStr = Array.isArray(step.abort_keywords) ? step.abort_keywords.join(", ") : "";
  const mapStr = serializeModelMap(step.model_map);
  return {
    _key: "st_" + Math.random().toString(36).slice(2, 9),
    mode,
    pools: [...pools],
    origin,
    api_key: "",
    has_api_key: Boolean(step.has_api_key),
    label: String(step.label || ""),
    models_str: modelsStr,
    retry_status_str: statusStr,
    abort_status_str: abortStatusStr,
    retry_keywords_str: retryKwStr,
    abort_keywords_str: abortKwStr,
    model_map_str: mapStr,
    self_pool_semantics: step.self_pool_semantics !== false,
    enabled: step.enabled !== false,
    show_opts: Boolean(statusStr || abortStatusStr || retryKwStr || abortKwStr || mapStr || step.self_pool_semantics === false),
  };
}

function hydrateLegacyChain(ch) {
  const steps = [];
  const poolsAll = availablePools.value;
  if (!ch.is_self_pool && ch.fallback_origin && ch.fallback_origin.trim()) {
    steps.push(makeChainStepUi({
      origin: ch.fallback_origin.trim(),
      self_pool_semantics: true,
      enabled: true,
    }));
  }
  const fp = Array.isArray(ch.fallback_pools) ? ch.fallback_pools.filter(Boolean) : [];
  if (fp.length > 0) {
    const byPri = new Map();
    for (const pid of fp) {
      const found = poolsAll.find((p) => p.id === pid || p.name === pid);
      const pri = found && Number.isFinite(Number(found.priority)) ? Number(found.priority) : 100;
      if (!byPri.has(pri)) byPri.set(pri, []);
      byPri.get(pri).push(found ? found.id : pid);
    }
    const sortedPris = Array.from(byPri.keys()).sort((a, b) => a - b);
    for (const pri of sortedPris) {
      steps.push(makeChainStepUi({
        pools: byPri.get(pri),
        self_pool_semantics: true,
        enabled: true,
      }));
    }
  }
  return steps;
}

function addChainStep() {
  form.value.fallback_chain.push(makeChainStepUi());
  form.value.enable_fallback = true;
}

function removeChainStep(idx) {
  form.value.fallback_chain.splice(idx, 1);
}

function moveChainStep(idx, delta) {
  const arr = form.value.fallback_chain;
  const target = idx + delta;
  if (target < 0 || target >= arr.length) return;
  const tmp = arr[idx];
  arr[idx] = arr[target];
  arr[target] = tmp;
}

function toggleStepPool(step, poolId) {
  const set = new Set(step.pools || []);
  if (set.has(poolId)) set.delete(poolId);
  else set.add(poolId);
  step.pools = Array.from(set);
}

function togglePrimaryPool(poolId) {
  const set = new Set(form.value.primary_pools || []);
  if (set.has(poolId)) set.delete(poolId);
  else set.add(poolId);
  form.value.primary_pools = Array.from(set);
}

const retryCountOptions = computed(() => [
  { value: 0, label: t("channelModal.retryFollowRule") },
  { value: 1, label: t("common.times", { n: 1 }) },
  { value: 2, label: t("common.times", { n: 2 }) },
  { value: 3, label: t("common.times", { n: 3 }) },
  { value: 4, label: t("common.times", { n: 4 }) },
]);

const protocolOptions = computed(() => [
  { value: "openai_image", label: t("channelModal.protoOaiImage") },
  { value: "gemini_dual", label: t("channelModal.protoGemDual") },
  { value: "openai_video", label: t("channelModal.protoOaiVideo") },
  { value: "openai_standard", label: t("channelModal.protoOaiStd") },
  { value: "gemini_standard", label: t("channelModal.protoGemStd") },
]);

function classifyRuleCategory(rl) {
  if (!rl) return "openai_image";
  const p = String(rl.protocol || "").trim().toLowerCase();
  if (
    p === "openai_video"
    || p === "gemini_video"
    || p === "video"
    || rl.video_async?.enabled
    || rl.id === "video-standard"
    || rl.id === "gemini-video"
  ) {
    return "openai_video";
  }
  if (p === "openai_standard" || rl.id === "openai-standard") return "openai_standard";
  if (p === "gemini_standard" || rl.id === "gemini-standard") return "gemini_standard";
  if (p.includes("gemini")) return "gemini_dual";
  return "openai_image";
}

function kindForProtoMode(mode) {
  return mode === "gemini_dual" || mode === "gemini_standard" ? "gemini_dual" : "openai";
}

function defaultRuleForProtoMode(mode) {
  switch (mode) {
    case "gemini_dual": return "gemini-dual";
    case "openai_video": return "video-standard";
    case "openai_standard": return "openai-standard";
    case "gemini_standard": return "gemini-standard";
    default: return "openai-image";
  }
}

function normalizeLegacyRuleId(rid) {
  const clean = String(rid || "").trim();
  if (clean === "openai-strict") return "openai-image";
  if (clean === "seedream") return "openai-json-url";
  if (clean === "grok") return "openai-json-single";
  return clean;
}

function defaultFolderForProtoMode(mode) {
  switch (mode) {
    case "gemini_dual":
    case "gemini_standard":
      return "gem";
    case "openai_video":
      return "vid";
    default:
      return "oai";
  }
}

function inferChannelProtoMode(ch) {
  const rid = normalizeLegacyRuleId(ch?.rule);
  if (rid) {
    const found = allRules.value.find((r) => r.id === rid);
    if (found) return classifyRuleCategory(found);
    if (rid.includes("video")) return "openai_video";
    if (rid === "openai-standard") return "openai_standard";
    if (rid === "gemini-standard") return "gemini_standard";
    if (rid.includes("gemini")) return "gemini_dual";
  }
  return ch?.kind === "gemini_dual" ? "gemini_dual" : "openai_image";
}

const allRules = computed(() => Array.isArray(store.settings.data?.availableRules) ? store.settings.data.availableRules : []);

const filteredRuleOptions = computed(() => {
  const mode = form.value.protoMode || "openai_image";
  const matched = allRules.value.filter((r) => classifyRuleCategory(r) === mode);
  const list = matched.length > 0 ? matched : allRules.value;
  return list.map((rl) => ({
    value: rl.id,
    label: formatRuleName(rl),
    badges: rl.builtin
      ? [{ text: t("channelModal.badgeStdDefault"), tone: "muted" }]
      : [{ text: t("settings.customBadge"), tone: "ok" }],
  }));
});

const selectedRuleObj = computed(() => allRules.value.find((r) => r.id === form.value.rule) || null);

const selectedRuleDesc = computed(() => {
  const found = selectedRuleObj.value;
  if (found) {
    const d = formatRuleDesc(found);
    if (d) return d;
  }
  switch (form.value.protoMode) {
    case "gemini_dual":
      return t("routes.builtinDesc_gemini_dual");
    case "openai_video":
      return t("routes.builtinDesc_video_standard");
    case "openai_standard":
      return t("routes.builtinDesc_openai_standard");
    case "gemini_standard":
      return t("routes.builtinDesc_gemini_standard");
    default:
      return t("routes.builtinDesc_openai_image");
  }
});

function createNewRuleFromHere() {
  openRuleEditorModal(
    null,
    false,
    (newId) => {
      const created = (store.settings.data?.availableRules || []).find((r) => r.id === newId);
      if (created) {
        const nextMode = classifyRuleCategory(created);
        form.value.protoMode = nextMode;
        form.value.kind = kindForProtoMode(nextMode);
      }
      form.value.rule = newId;
    },
    form.value.protoMode
  );
}

function editOrCloneSelectedRule() {
  const cur = selectedRuleObj.value;
  if (!cur) {
    createNewRuleFromHere();
    return;
  }
  openRuleEditorModal(cur, Boolean(cur.builtin), (savedId) => {
    form.value.rule = savedId;
  });
}

const availablePools = computed(() => Array.isArray(store.settings.data?.pools) ? store.settings.data.pools : []);

function poolProviderTag(p) {
  if (!p) return "";
  if (p.provider === "new-api") return "New-API";
  if (p.provider === "sub2api") return "Sub2API";
  if (p.provider === "relay-only") return "Relay";
  return t("channelModal.poolTag");
}

function poolHasInferenceKey(p) {
  if (!p) return false;
  if (p.provider === "new-api" && p.apiUserId && String(p.apiUserId).trim()) {
    return Boolean(p.hasRelayKey);
  }
  return Boolean(p.hasRelayKey || p.hasAuthKey);
}

function poolModelMapCount(p) {
  if (!p || !p.modelMap || typeof p.modelMap !== "object") return 0;
  return Object.keys(p.modelMap).length;
}

function describePoolInheritance(poolIds) {
  const ids = Array.isArray(poolIds) ? poolIds.filter(Boolean) : [];
  if (!ids.length) return null;
  const resolved = ids.map((id) => resolvePoolById(id));
  const names = resolved.map((p) => p.name || p.id);
  const withKeyCount = resolved.filter((p) => poolHasInferenceKey(p)).length;
  const mapTotal = resolved.reduce((acc, p) => acc + poolModelMapCount(p), 0);
  const labelText = names.length === 1 ? names[0] : `${names[0]} +${names.length - 1}`;
  return {
    label: labelText,
    hasKey: withKeyCount > 0,
    allHaveKey: withKeyCount === resolved.length,
    mapCount: mapTotal,
  };
}

const poolSelectOptions = computed(() =>
  availablePools.value.map((p) => {
    const tag = poolProviderTag(p);
    const mmCnt = poolModelMapCount(p);
    const badges = [];
    if (tag) badges.push({ text: tag, tone: p.provider === "sub2api" ? "purple" : (p.provider === "new-api" ? "info" : "muted") });
    if (mmCnt > 0) badges.push({ text: t("channelModal.mapBadgeShort", { n: mmCnt }), tone: "ok" });
    return {
      value: p.id,
      label: p.name || p.id,
      dot: p.enabled === false ? "var(--st-text-3)" : "var(--st-ok)",
      badges,
    };
  })
);

function resolvePoolById(pid) {
  return availablePools.value.find((p) => p.id === pid) || { id: pid, name: pid, provider: "" };
}

const primaryInheritance = computed(() =>
  form.value.primary_mode === "pools" ? describePoolInheritance(form.value.primary_pools) : null
);

const effectiveChainSummary = computed(() => {
  const hops = [];
  const routeMapCnt = Object.keys(parseModelMapStr(form.value.model_map_str)).length;
  if (form.value.primary_mode === "pools" && form.value.primary_pools.length) {
    const inh = describePoolInheritance(form.value.primary_pools);
    hops.push({
      tier: t("pools.modeShortPrimary"),
      name: inh.label,
      meta: [
        inh.hasKey ? t("channelModal.inheritKeyShort") : t("channelModal.passthroughKeyShort"),
        inh.mapCount > 0 ? t("channelModal.inheritMapShort", { n: inh.mapCount }) : "",
        routeMapCnt > 0 ? t("channelModal.routeMapOverrideShort", { n: routeMapCnt }) : "",
      ].filter(Boolean).join(" | "),
      ok: true,
    });
  } else if (form.value.primary_origin.trim()) {
    hops.push({
      tier: t("pools.modeShortPrimary"),
      name: form.value.primary_origin.trim(),
      meta: [
        t("channelModal.passthroughKeyShort"),
        routeMapCnt > 0 ? t("channelModal.routeMapOverrideShort", { n: routeMapCnt }) : "",
      ].filter(Boolean).join(" | "),
      ok: true,
    });
  }

  let stepIdx = 0;
  for (const st of form.value.fallback_chain || []) {
    if (!st.enabled) continue;
    const isPools = st.mode === "pools";
    const stepMapCnt = Object.keys(parseModelMapStr(st.model_map_str)).length;
    if (isPools && st.pools.length) {
      stepIdx += 1;
      const inh = describePoolInheritance(st.pools);
      hops.push({
        tier: `#${stepIdx}`,
        name: st.label.trim() || inh.label,
        meta: [
          inh.hasKey ? t("channelModal.inheritKeyShort") : t("channelModal.globalKeyShort"),
          inh.mapCount > 0 ? t("channelModal.inheritMapShort", { n: inh.mapCount }) : "",
          stepMapCnt > 0 ? t("channelModal.stepMapOverrideShort", { n: stepMapCnt }) : "",
        ].filter(Boolean).join(" | "),
        ok: form.value.enable_fallback,
      });
    } else if (!isPools && st.origin.trim()) {
      stepIdx += 1;
      hops.push({
        tier: `#${stepIdx}`,
        name: st.label.trim() || st.origin.trim(),
        meta: [
          (st.api_key.trim() || st.has_api_key) ? t("channelModal.customKeyShort") : t("channelModal.globalKeyShort"),
          stepMapCnt > 0 ? t("channelModal.stepMapOverrideShort", { n: stepMapCnt }) : "",
        ].filter(Boolean).join(" | "),
        ok: form.value.enable_fallback,
      });
    }
  }
  return hops;
});

const monitorGroupOptions = computed(() => {
  const seen = new Set();
  const list = [{ value: "", label: t("channelModal.autoGroupAttr") }];
  const addGrp = (raw) => {
    const g = String(raw || "").trim();
    if (!g || seen.has(g)) return;
    seen.add(g);
    list.push({ value: g, label: g });
  };
  const sites = Array.isArray(store.settings.data?.monitorSites) ? store.settings.data.monitorSites : [];
  for (const s of sites) {
    const dgs = Array.isArray(s?.discoveredSiteGroups) ? s.discoveredSiteGroups : [];
    for (const dg of dgs) {
      addGrp(typeof dg === "string" ? dg : dg?.name);
    }
  }
  const cat = Array.isArray(store.data?.routeCatalog) ? store.data.routeCatalog : [];
  for (const def of cat) {
    addGrp(def?.label);
  }
  const cur = String(form.value.fallback_group || "").trim();
  if (cur && !seen.has(cur)) {
    list.push({ value: cur, label: cur });
  }
  return list;
});

function onProtocolChange(nextMode) {
  form.value.protoMode = nextMode;
  form.value.kind = kindForProtoMode(nextMode);
  const currentRule = allRules.value.find((r) => r.id === form.value.rule);
  if (!currentRule || classifyRuleCategory(currentRule) !== nextMode) {
    const firstMatched = allRules.value.find((r) => classifyRuleCategory(r) === nextMode);
    form.value.rule = defaultRuleForProtoMode(nextMode);
    if (!allRules.value.some((r) => r.id === form.value.rule) && firstMatched) {
      form.value.rule = firstMatched.id;
    }
  }
  if (!form.value.folder || ["img", "oai", "gem", "bn", "vid"].includes(form.value.folder)) {
    form.value.folder = defaultFolderForProtoMode(nextMode);
  }
}

watch(
  () => [store.modals.channelEditor, store.settings.editingChannel, store.settings.editingChannelIdx],
  ([open, ch, idx]) => {
    if (!open) return;
    saving.value = false;
    if (ch && idx >= 0) {
      isEdit.value = true;
      editIdx.value = idx;
      const pMode = inferChannelProtoMode(ch);
      const k = kindForProtoMode(pMode);
      const dfm = Array.isArray(ch.direct_fallback_models) ? ch.direct_fallback_models.join(", ") : "";
      const mms = serializeModelMap(ch.model_map);
      const pPools = Array.isArray(ch.primary_pools) ? ch.primary_pools.filter(Boolean) : [];
      const pOrigin = String(ch.primary_origin || "").trim();
      const primaryMode = pPools.length > 0 ? "pools" : "origin";
      const tSec = Number.isFinite(Number(ch.timeout_sec)) && Number(ch.timeout_sec) >= 30 ? Math.floor(Number(ch.timeout_sec)) : 0;
      const rawChain = Array.isArray(ch.fallback_chain) && ch.fallback_chain.length > 0
        ? ch.fallback_chain.map((st) => makeChainStepUi(st))
        : hydrateLegacyChain(ch);
      form.value = {
        id: ch.id || "",
        label: ch.label || "",
        prefix: ch.prefix || "/openai",
        protoMode: pMode,
        kind: k,
        rule: normalizeLegacyRuleId(ch.rule) || defaultRuleForProtoMode(pMode),
        primary_mode: primaryMode,
        primary_pools: [...pPools],
        primary_origin: pOrigin,
        fallback_origin: ch.fallback_origin || "",
        fallback_pools: Array.isArray(ch.fallback_pools) ? [...ch.fallback_pools] : [],
        fallback_chain: rawChain,
        enable_fallback: Boolean(ch.enable_fallback),
        size_intercept_enabled: Boolean(ch.size_intercept_enabled),
        fallback_retries: Number.isInteger(ch.fallback_retries) && ch.fallback_retries >= 1 ? ch.fallback_retries : 0,
        timeout_sec: tSec,
        fallback_group: ch.fallback_group || "",
        folder: ch.folder || defaultFolderForProtoMode(pMode),
        oss_origin: ch.oss_origin || "",
        direct_fallback_models_str: dfm,
        model_map_str: mms,
      };
      showAdvanced.value = Boolean(ch.fallback_group || ch.oss_origin || dfm || mms || tSec > 0);
    } else {
      isEdit.value = false;
      editIdx.value = -1;
      showAdvanced.value = false;
      form.value = {
        id: "ch_" + Date.now().toString(36),
        label: "",
        prefix: "/openai-" + Math.random().toString(36).slice(2, 5),
        protoMode: "openai_image",
        kind: "openai",
        rule: "openai-image",
        primary_mode: availablePools.value.length > 0 ? "pools" : "origin",
        primary_pools: [],
        primary_origin: "",
        fallback_origin: "",
        fallback_pools: [],
        fallback_chain: [],
        enable_fallback: false,
        size_intercept_enabled: false,
        fallback_retries: 0,
        timeout_sec: 0,
        fallback_group: "",
        folder: "oai",
        oss_origin: "",
        direct_fallback_models_str: "",
        model_map_str: "",
      };
    }
  },
  { immediate: true }
);

async function submit() {
  const label = form.value.label.trim();
  let prefix = form.value.prefix.trim();
  const isPrimaryPools = form.value.primary_mode === "pools";
  const primaryPools = isPrimaryPools ? (form.value.primary_pools || []).filter(Boolean) : [];
  const primaryOrigin = isPrimaryPools ? "" : form.value.primary_origin.trim();

  if (!label) {
    toast(t("channelModal.errLabelRequired"), "warn");
    return;
  }
  if (!prefix) {
    toast(t("channelModal.errPrefixRequired"), "warn");
    return;
  }
  if (!prefix.startsWith("/")) prefix = "/" + prefix;
  prefix = prefix.replace(/\/+$/, "");
  if (prefix.length < 2) {
    toast(t("channelModal.errPrefixRoot"), "warn");
    return;
  }
  if (isPrimaryPools && primaryPools.length === 0) {
    toast(t("channelModal.errPrimaryPoolsRequired"), "warn");
    return;
  }
  if (!isPrimaryPools && !primaryOrigin) {
    toast(t("channelModal.errPrimaryRequired"), "warn");
    return;
  }

  for (const st of form.value.fallback_chain || []) {
    if (st.mode !== "pools" && hasInvalidKeyChars(st.api_key)) {
      toast(t("poolModal.errKeyInvalid"), "warn");
      return;
    }
  }

  const rawTimeout = Math.floor(Number(form.value.timeout_sec) || 0);
  if (rawTimeout > 0 && (rawTimeout < 30 || rawTimeout > 1800)) {
    toast(t("settings.upstreamTimeoutRangeErr"), "warn");
    return;
  }

  const list = Array.isArray(store.settings.draftRoutes)
    ? JSON.parse(JSON.stringify(store.settings.draftRoutes))
    : [];
  const dupIdx = list.findIndex((r, i) => i !== editIdx.value && (r.prefix || "").trim() === prefix);
  if (dupIdx !== -1) {
    toast(t("channelModal.errPrefixDup", { prefix, owner: list[dupIdx].label || prefix }), "warn");
    return;
  }

  const baseObj = (isEdit.value && list[editIdx.value]) ? list[editIdx.value] : {};
  const directModels = form.value.direct_fallback_models_str
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);

  const builtChain = (form.value.fallback_chain || [])
    .map((st) => {
      const isPools = st.mode === "pools";
      const pools = isPools ? (st.pools || []).filter(Boolean) : [];
      const origin = isPools ? "" : String(st.origin || "").trim();
      const models = String(st.models_str || "")
        .split(/[,;\n，；]+/)
        .map((s) => s.trim())
        .filter(Boolean);
      const retryKeywords = String(st.retry_keywords_str || "")
        .split(/[,;\n，；]+/)
        .map((s) => s.trim())
        .filter(Boolean);
      const abortKeywords = String(st.abort_keywords_str || "")
        .split(/[,;\n，；]+/)
        .map((s) => s.trim())
        .filter(Boolean);
      return {
        pools,
        origin,
        api_key: isPools ? "" : String(st.api_key || "").trim(),
        has_api_key: isPools ? false : Boolean(st.has_api_key || String(st.api_key || "").trim()),
        label: String(st.label || "").trim(),
        models,
        model_map: parseModelMapStr(st.model_map_str),
        retry_status: parseStatusListStr(st.retry_status_str),
        abort_status: parseStatusListStr(st.abort_status_str),
        retry_keywords: retryKeywords,
        abort_keywords: abortKeywords,
        self_pool_semantics: st.self_pool_semantics !== false,
        enabled: st.enabled !== false,
      };
    })
    .filter((st) => st.pools.length > 0 || st.origin.length > 0);

  const resolvedKind = kindForProtoMode(form.value.protoMode);
  const nextChannel = Object.assign({}, baseObj, {
    id: form.value.id || prefix.slice(1).replace(/[/-]/g, "_"),
    label,
    prefix,
    kind: resolvedKind,
    rule: form.value.rule || defaultRuleForProtoMode(form.value.protoMode),
    primary_pools: primaryPools,
    primary_origin: primaryOrigin,
    fallback_origin: "",
    fallback_pools: [],
    fallback_chain: builtChain,
    enable_fallback: Boolean(form.value.enable_fallback && builtChain.length > 0),
    size_intercept_enabled: Boolean(form.value.protoMode === "gemini_dual" && form.value.size_intercept_enabled && builtChain.length > 0),
    fallback_retries: builtChain.length > 0 && form.value.fallback_retries >= 1 ? form.value.fallback_retries : null,
    timeout_sec: rawTimeout >= 30 ? Math.min(1800, rawTimeout) : null,
    dual_protocol: form.value.protoMode === "gemini_dual",
    fallback_group: form.value.fallback_group.trim(),
    folder: form.value.folder.trim() || "img",
    oss_origin: form.value.oss_origin.trim(),
    direct_fallback_models: directModels,
    model_map: parseModelMapStr(form.value.model_map_str),
  });

  if (isEdit.value && editIdx.value >= 0 && editIdx.value < list.length) {
    list[editIdx.value] = nextChannel;
  } else {
    list.push(nextChannel);
  }

  saving.value = true;
  const ok = await postSettingsSection(
    { section: "routes", routes: list },
    isEdit.value ? t("channelModal.savedToast") : t("channelModal.addedToast")
  );
  saving.value = false;
  if (ok) {
    store.modals.channelEditor = false;
  }
}

const confirmDeleteArmed = ref(false);

async function clickDeleteRoute() {
  if (!isEdit.value) return;
  const list = Array.isArray(store.settings.draftRoutes) ? store.settings.draftRoutes : [];
  if (list.length <= 1) {
    toast(t("channelModal.errKeepOneRoute"), "warn");
    return;
  }
  if (!confirmDeleteArmed.value) {
    confirmDeleteArmed.value = true;
    setTimeout(() => { confirmDeleteArmed.value = false; }, 3500);
    return;
  }
  confirmDeleteArmed.value = false;
  saving.value = true;
  const nextList = list.filter((_, i) => i !== editIdx.value);
  const ok = await postSettingsSection({ section: "routes", routes: nextList }, t("channelModal.deletedToast"));
  saving.value = false;
  if (ok) {
    store.modals.channelEditor = false;
  }
}

watch(() => store.modals.channelEditor, (open) => {
  if (open) confirmDeleteArmed.value = false;
});

const gatewayOrigin = typeof window !== "undefined" && window.location?.origin
  ? window.location.origin
  : "http://127.0.0.1:18787";
</script>

<template>
  <div class="ka-backdrop modal-top" :class="{ open: store.modals.channelEditor }" @click.self="store.modals.channelEditor = false">
    <section class="ka-modal editor-wide" role="dialog" aria-modal="true" :aria-label="t('channelModal.ariaLabel')">
      <header class="ka-modal-head">
        <strong style="font-size:15px;letter-spacing:-0.015em">{{ isEdit ? t("channelModal.titleEdit") : t("channelModal.titleAdd") }}</strong>
        <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="store.modals.channelEditor = false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
        </button>
      </header>

      <div v-if="store.modals.channelEditor" class="ka-modal-body-scroll">
        <div style="font-size:12px;color:var(--st-text-3);line-height:1.5">
          {{ t("channelModal.introPrefix") }} <code class="mono">{{ gatewayOrigin }}{{ form.prefix || "/openai" }}</code> {{ t("channelModal.introMid") }} <code class="mono">http://127.0.0.1:18787{{ form.prefix || "/openai" }}</code> {{ t("channelModal.introSuffix") }}
        </div>

        <div class="ka-form-grid">
          <div class="ka-field">
            <label>{{ t("channelModal.nameLabel") }}</label>
            <input v-model="form.label" class="ka-input" type="text" :placeholder="t('channelModal.namePh')" />
          </div>
          <div class="ka-field">
            <label>{{ t("channelModal.prefixLabel") }}</label>
            <input v-model="form.prefix" class="ka-input mono" type="text" placeholder="/openai-main" />
          </div>
          <div class="ka-field">
            <label>{{ t("channelModal.protocolLabel") }}</label>
            <CustomSelect :modelValue="form.protoMode" :options="protocolOptions" @update:modelValue="onProtocolChange" />
          </div>
          <div class="ka-field">
            <div class="ka-field-head">
              <label>{{ t("channelModal.ruleLabel") }}</label>
              <div class="ka-field-acts">
                <button v-if="selectedRuleObj" type="button" class="ka-btn xs" @click="editOrCloneSelectedRule">
                  {{ selectedRuleObj.builtin ? t("common.clone") : t("common.edit") }}
                </button>
                <button type="button" class="ka-btn xs" @click="createNewRuleFromHere">{{ t("common.createNew") }}</button>
              </div>
            </div>
            <CustomSelect v-model="form.rule" :options="filteredRuleOptions" mono />
          </div>
          <div class="ka-field full">
            <div class="rule-desc-box">{{ selectedRuleDesc }}</div>
          </div>

          <!-- Primary Upstream: Select Upstream Channel(s) OR Temporary Manual URL -->
          <div class="ka-field full">
            <div class="ka-field-head" style="margin-bottom:4px">
              <label>{{ t("channelModal.primaryUpstreamLabel") }}</label>
              <SegmentedTabs v-model="form.primary_mode" :options="stepModeOptions" size="xs" />
            </div>

            <div v-if="form.primary_mode === 'pools'" style="display:flex;flex-direction:column;gap:6px">
              <div v-if="!availablePools.length" style="font-size:11.5px;color:var(--st-text-3)">
                {{ t("channelModal.noPoolsHint") }}
              </div>
              <template v-else>
                <CustomSelect
                  v-model="form.primary_pools"
                  :options="poolSelectOptions"
                  multiple
                  :placeholder="t('channelModal.selectPrimaryPoolsPh')"
                />
                <div v-if="form.primary_pools && form.primary_pools.length" class="route-selected-chips">
                  <span
                    v-for="pid in form.primary_pools"
                    :key="pid"
                    class="route-sel-chip"
                  >
                    <span class="pol-dot" style="opacity:1"></span>
                    <span>{{ resolvePoolById(pid).name }}</span>
                    <span v-if="poolProviderTag(resolvePoolById(pid))" class="fb-chain-tag">{{ poolProviderTag(resolvePoolById(pid)) }}</span>
                    <button type="button" class="route-sel-chip-x" :title="t('common.remove')" @click="togglePrimaryPool(pid)">×</button>
                  </span>
                </div>
                <div v-if="primaryInheritance" class="inherit-pill">
                  <span class="ka-badge" :class="primaryInheritance.hasKey ? 'ok' : 'info'" style="height:18px;padding:0 6px;font-size:10px">
                    {{ primaryInheritance.hasKey ? t("channelModal.inheritKeyBadge") : t("channelModal.passthroughKeyShort") }}
                  </span>
                  <span>
                    {{ t("channelModal.inheritSummaryText", { name: primaryInheritance.label, count: primaryInheritance.mapCount }) }}
                  </span>
                </div>
              </template>
            </div>

            <input
              v-else
              v-model="form.primary_origin"
              class="ka-input mono"
              type="text"
              :placeholder="t('channelModal.primaryOriginPh')"
            />
          </div>
        </div>

        <div class="ka-switch-group">
          <label class="ka-switch-card" style="padding:10px 12px">
            <div class="ka-switch-info">
              <strong>{{ t("channelModal.autoFailoverTitle") }}</strong>
              <small>{{ t("channelModal.autoFailoverDesc") }}</small>
            </div>
            <input v-model="form.enable_fallback" type="checkbox" class="ka-toggle" />
          </label>

          <label v-if="form.protoMode === 'gemini_dual'" class="ka-switch-card" style="padding:10px 12px">
            <div class="ka-switch-info">
              <strong>{{ t("channelModal.shrinkRedrawTitle") }}</strong>
              <small>{{ t("channelModal.shrinkRedrawDesc") }}</small>
            </div>
            <input v-model="form.size_intercept_enabled" type="checkbox" class="ka-toggle" />
          </label>

          <div v-if="form.enable_fallback || form.size_intercept_enabled || form.fallback_chain.length" class="fb-models-drawer" style="gap:10px">
            <div class="fb-chain-section">
              <div class="fb-chain-topbar">
                <div style="display:flex;flex-direction:column;gap:2px">
                  <span style="font-size:11.5px;color:var(--st-text-2);font-weight:560">{{ t("channelModal.chainTitle") }}</span>
                  <span style="font-size:11px;color:var(--st-text-3)">{{ t("channelModal.chainSub") }}</span>
                </div>
                <button type="button" class="ka-btn xs primary" @click="addChainStep">{{ t("channelModal.addTierBtn") }}</button>
              </div>

              <div v-if="!form.fallback_chain.length" class="fb-chain-empty">
                {{ t("channelModal.chainEmpty") }}
              </div>

              <div v-else class="fb-chain-list">
                <div
                  v-for="(st, sIdx) in form.fallback_chain"
                  :key="st._key"
                  class="fb-chain-step"
                  :class="{ 'is-off': !st.enabled }"
                >
                  <div class="fb-chain-head">
                    <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap">
                      <span class="fb-chain-num mono">#{{ sIdx + 1 }}</span>
                      <SegmentedTabs v-model="st.mode" :options="stepModeOptions" size="xs" />
                    </div>
                    <div class="fb-chain-acts">
                      <button type="button" class="ka-btn xs" :disabled="sIdx === 0" :title="t('common.moveUp')" @click="moveChainStep(sIdx, -1)">↑</button>
                      <button type="button" class="ka-btn xs" :disabled="sIdx === form.fallback_chain.length - 1" :title="t('common.moveDown')" @click="moveChainStep(sIdx, 1)">↓</button>
                      <button type="button" class="ka-btn xs" @click="st.show_opts = !st.show_opts">
                        {{ st.show_opts ? t("common.collapse") : (st.mode === 'pools' ? t("channelModal.overrideBtn") : t("common.advanced")) }}
                      </button>
                      <input v-model="st.enabled" type="checkbox" class="ka-toggle" :title="t('channelModal.toggleTierTip')" />
                      <button type="button" class="ka-btn xs danger" :title="t('common.remove')" @click="removeChainStep(sIdx)">×</button>
                    </div>
                  </div>

                  <div v-if="st.mode === 'pools'" style="display:flex;flex-direction:column;gap:6px">
                    <div v-if="!availablePools.length" style="font-size:11px;color:var(--st-text-3)">
                      {{ t("channelModal.noPoolsHint") }}
                    </div>
                    <template v-else>
                      <CustomSelect
                        v-model="st.pools"
                        :options="poolSelectOptions"
                        multiple
                        :placeholder="t('channelModal.selectPoolsPh')"
                      />
                      <div v-if="st.pools && st.pools.length" class="route-selected-chips">
                        <span
                          v-for="pid in st.pools"
                          :key="pid"
                          class="route-sel-chip"
                        >
                          <span class="pol-dot" style="opacity:1"></span>
                          <span>{{ resolvePoolById(pid).name }}</span>
                          <span v-if="poolProviderTag(resolvePoolById(pid))" class="fb-chain-tag">{{ poolProviderTag(resolvePoolById(pid)) }}</span>
                          <button type="button" class="route-sel-chip-x" :title="t('common.remove')" @click="toggleStepPool(st, pid)">×</button>
                        </span>
                      </div>
                      <template v-for="inh in [describePoolInheritance(st.pools)]" :key="st._key + '_inh'">
                        <div v-if="inh" class="inherit-pill">
                          <span class="ka-badge" :class="inh.hasKey ? 'ok' : 'info'" style="height:18px;padding:0 6px;font-size:10px">
                            {{ inh.hasKey ? t("channelModal.inheritKeyBadge") : t("channelModal.globalKeyShort") }}
                          </span>
                          <span>{{ t("channelModal.inheritSummaryText", { name: inh.label, count: inh.mapCount }) }}</span>
                        </div>
                      </template>
                    </template>
                  </div>

                  <div v-else class="ka-form-grid" style="gap:8px">
                    <div class="ka-field">
                      <label>{{ t("channelModal.stepOriginLabel") }}</label>
                      <input v-model="st.origin" class="ka-input mono" type="text" :placeholder="t('channelModal.stepOriginPh')" />
                    </div>
                    <div class="ka-field">
                      <label>{{ t("channelModal.stepKeyLabel") }}</label>
                      <input
                        v-model="st.api_key"
                        class="ka-input mono"
                        type="password"
                        autocomplete="new-password"
                        :placeholder="st.has_api_key ? t('settings.feishuWebhookConfigured') : 'sk-...'"
                      />
                      <div v-if="hasInvalidKeyChars(st.api_key)" class="key-warn-bar">
                        <span>{{ t("poolModal.keyInvalidWarn") }}</span>
                        <button type="button" class="ka-btn xs" @click="st.api_key = sanitizeKeyValue(st.api_key)">{{ t("poolModal.cleanKeyBtn") }}</button>
                      </div>
                    </div>
                  </div>

                  <div class="ka-form-grid" style="gap:8px">
                    <div class="ka-field full">
                      <label>{{ t("channelModal.stepModelsLabel") }}</label>
                      <input v-model="st.models_str" class="ka-input mono" type="text" :placeholder="t('channelModal.stepModelsPh')" />
                    </div>
                  </div>

                  <div v-if="st.show_opts" class="ka-form-grid" style="gap:8px;padding-top:4px;border-top:1px dashed var(--st-border)">
                    <div class="ka-field">
                      <label>{{ t("channelModal.stepStatusLabel") }}</label>
                      <input v-model="st.retry_status_str" class="ka-input mono" type="text" placeholder="429, 500, 502, 503" />
                    </div>
                    <div class="ka-field">
                      <label>{{ t("channelModal.stepAbortStatusLabel") }}</label>
                      <input v-model="st.abort_status_str" class="ka-input mono" type="text" placeholder="400, 429, 451" />
                    </div>
                    <div class="ka-field">
                      <label>{{ t("channelModal.stepRetryKeywordsLabel") }}</label>
                      <input v-model="st.retry_keywords_str" class="ka-input" type="text" :placeholder="t('channelModal.stepRetryKeywordsPh')" />
                    </div>
                    <div class="ka-field">
                      <label>{{ t("channelModal.stepAbortKeywordsLabel") }}</label>
                      <input v-model="st.abort_keywords_str" class="ka-input" type="text" :placeholder="t('channelModal.stepAbortKeywordsPh')" />
                    </div>
                    <div class="ka-field full">
                      <label>{{ t("channelModal.stepLabelName") }}</label>
                      <input v-model="st.label" class="ka-input" type="text" :placeholder="t('channelModal.stepLabelPh')" />
                    </div>
                    <div class="ka-field full">
                      <label>{{ t("channelModal.stepModelMapLabel") }}</label>
                      <input v-model="st.model_map_str" class="ka-input mono" type="text" :placeholder="t('channelModal.stepModelMapPh')" />
                    </div>
                    <div v-if="form.kind === 'gemini_dual'" class="ka-field full">
                      <label style="display:flex;align-items:center;gap:8px;cursor:pointer;font-size:11.5px;color:var(--st-text-2)">
                        <input v-model="st.self_pool_semantics" type="checkbox" class="ka-toggle" />
                        <span>{{ t("channelModal.stepGemExtToggle") }}</span>
                      </label>
                    </div>
                  </div>
                </div>
              </div>
            </div>
            <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap">
              <span style="font-size:11.5px;color:var(--st-text-2);font-weight:560">{{ t("channelModal.retryCountLabel") }}</span>
              <SegmentedTabs v-model="form.fallback_retries" :options="retryCountOptions" size="xs" />
            </div>
          </div>
        </div>

        <!-- Effective Chain Summary Preview -->
        <div v-if="effectiveChainSummary.length" class="chain-preview-box">
          <div style="font-size:11px;color:var(--st-text-3);font-weight:580">{{ t("channelModal.effectiveChainTitle") }}</div>
          <div class="chain-preview-list mono">
            <div v-for="(hop, hIdx) in effectiveChainSummary" :key="hIdx" class="chain-preview-row">
              <span class="ka-badge" :class="hIdx === 0 ? 'info' : (hop.ok ? 'ok' : '')" style="height:18px;padding:0 6px;font-size:10px">{{ hop.tier }}</span>
              <strong style="font-size:11.5px;color:var(--st-text);overflow:hidden;text-overflow:ellipsis;white-space:nowrap">{{ hop.name }}</strong>
              <span style="font-size:11px;color:var(--st-text-3);margin-left:auto;white-space:nowrap">{{ hop.meta }}</span>
            </div>
          </div>
        </div>

        <div>
          <button type="button" class="ka-btn xs" @click="showAdvanced = !showAdvanced">
            {{ showAdvanced ? t("channelModal.hideAdvBtn") : t("channelModal.showAdvBtn") }}
          </button>
        </div>

        <div v-if="showAdvanced" class="ka-form-grid" style="padding-top:2px">
          <div class="ka-field full">
            <label>{{ t("channelModal.routeTimeoutLabel") }}</label>
            <div class="fb-cap-row" style="margin-top:2px">
              <div class="fb-cap-presets">
                <button
                  v-for="tp in routeTimeoutPresets"
                  :key="tp.val"
                  type="button"
                  class="fb-cap-pill mono"
                  :class="{ 'is-on': Number(form.timeout_sec || 0) === tp.val }"
                  @click="form.timeout_sec = tp.val"
                >
                  {{ tp.label }}
                </button>
              </div>
              <div class="fb-cap-custom">
                <input
                  v-model.number="form.timeout_sec"
                  type="number"
                  min="0"
                  max="1800"
                  step="10"
                  class="fb-cap-input mono"
                  placeholder="0 / 30-1800"
                />
              </div>
            </div>
          </div>
          <div class="ka-field full">
            <label>{{ t("channelModal.primaryModelMapLabel") }}</label>
            <input v-model="form.model_map_str" class="ka-input mono" type="text" :placeholder="t('channelModal.primaryModelMapPh')" />
          </div>
          <div class="ka-field">
            <label>{{ t("channelModal.monitorGroupLabel") }}</label>
            <CustomSelect v-model="form.fallback_group" :options="monitorGroupOptions" />
          </div>
          <div class="ka-field">
            <label>{{ t("channelModal.folderLabel") }}</label>
            <input v-model="form.folder" class="ka-input mono" type="text" placeholder="img" />
          </div>
          <div class="ka-field">
            <label>{{ t("channelModal.ossOriginLabel") }}</label>
            <input v-model="form.oss_origin" class="ka-input mono" type="text" placeholder="https://cdn.example.com" />
          </div>
          <div class="ka-field">
            <label>{{ t("channelModal.directFbModelsLabel") }}</label>
            <input v-model="form.direct_fallback_models_str" class="ka-input mono" type="text" placeholder="*lite*, *2.5-flash*" />
          </div>
        </div>
      </div>

      <footer class="ka-modal-foot-bar">
        <button
          v-if="isEdit"
          type="button"
          class="ka-btn danger"
          :disabled="saving"
          @click="clickDeleteRoute"
        >
          {{ confirmDeleteArmed ? t("channelModal.confirmDeleteBtn") : t("channelModal.deleteRouteBtn") }}
        </button>
        <div class="ka-modal-foot-actions">
          <button type="button" class="ka-btn" @click="store.modals.channelEditor = false">{{ t("common.cancel") }}</button>
          <button type="button" class="ka-btn primary" :disabled="saving" @click="submit">{{ t("common.save") }}</button>
        </div>
      </footer>
    </section>
  </div>
</template>
