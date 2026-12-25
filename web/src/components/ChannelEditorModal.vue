<script setup>
import { ref, computed, watch } from "vue";
import CustomSelect from "./CustomSelect.vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import { store, toast, postSettingsSection, openRuleEditorModal } from "../state/store";
import { formatRuleName, formatRuleDesc } from "../utils/format";
import {
  hasInvalidKeyChars,
  sanitizeKeyValue,
  serializeModelMap,
  parseModelMapStr,
  parseStatusListStr,
  clampPoolWeight,
} from "../utils/form";
import { t } from "../i18n";

const isEdit = ref(false);
const editIdx = ref(-1);
const activeTab = ref("basic"); // "basic" | "resilience" | "advanced"
const saving = ref(false);
const formBaseline = ref("");

const form = ref({
  id: "",
  label: "",
  prefix: "/openai",
  protoMode: "openai_image",
  kind: "openai",
  rule: "openai-image",
  upstreams: [],
  enable_fallback: false,
  size_intercept_enabled: false,
  fallback_retries: 0,
  timeout_sec: 0,
  circuit_breaker_threshold: 5,
  circuit_breaker_cooldown_sec: 1800,
  circuit_breaker_status_str: "",
  model_resilience: [],
  fallback_group: "",
  folder: "img",
  oss_origin: "",
  direct_fallback_models_str: "",
  model_map_str: "",
});

const rowModeOptions = computed(() => [
  { value: "pool", label: t("channelModal.modeBindPool") },
  { value: "origin", label: t("channelModal.modeCustomShort") },
]);

const mrCbModeOptions = computed(() => [
  { value: "inherit", label: t("channelModal.mrCbInherit") },
  { value: "on", label: t("channelModal.mrCbOn") },
  { value: "off", label: t("channelModal.mrCbOff") },
]);

function clampPriority(val) {
  const n = Math.floor(Number(val));
  if (!Number.isFinite(n) || n < 1) return 1;
  return Math.min(99, n);
}

function clampInflight(val) {
  const n = Math.floor(Number(val));
  if (!Number.isFinite(n) || n <= 0) return 0;
  return Math.min(2000, n);
}

function makeModelResilienceRow(r = {}) {
  const cbMode = r.circuit_breaker_enabled === true
    ? "on"
    : (r.circuit_breaker_enabled === false ? "off" : "inherit");
  return {
    _k: "mr_" + Math.random().toString(36).slice(2, 9),
    model: String(r.model || ""),
    max_inflight: r.primary_max_inflight !== undefined && r.primary_max_inflight !== null ? String(r.primary_max_inflight) : "",
    threshold: r.circuit_breaker_threshold !== undefined && r.circuit_breaker_threshold !== null ? String(r.circuit_breaker_threshold) : "",
    cooldown_sec: r.circuit_breaker_cooldown_sec !== undefined && r.circuit_breaker_cooldown_sec !== null ? String(r.circuit_breaker_cooldown_sec) : "",
    cb_mode: cbMode,
  };
}

function addModelResilienceRow() {
  form.value.model_resilience.push(makeModelResilienceRow());
}

function removeModelResilienceRow(idx) {
  form.value.model_resilience.splice(idx, 1);
}

const routeTimeoutPresets = computed(() => [
  { val: 0, label: t("settings.hopTimeoutFollowGlobal") },
  { val: 180, label: "3m" },
  { val: 300, label: "5m" },
  { val: 600, label: "10m" },
  { val: 1200, label: "20m" },
]);

function makeUpstreamRow(u = {}, fallbackPri = 1) {
  const poolId = String(u.pool_id || "").trim();
  const origin = String(u.origin || "").trim();
  const mode = poolId ? "pool" : (origin ? "origin" : (availablePools.value.length > 0 ? "pool" : "origin"));
  return {
    _key: "u_" + Math.random().toString(36).slice(2, 9),
    id: String(u.id || ""),
    priority: clampPriority(u.priority ?? fallbackPri),
    weight: clampPoolWeight(u.weight ?? 1),
    mode,
    pool_id: poolId,
    origin,
    api_key: "",
    has_api_key: Boolean(u.has_api_key),
    label: String(u.label || ""),
    max_inflight: clampInflight(u.max_inflight ?? 0),
    circuit_breaker_enabled: Boolean(u.circuit_breaker_enabled),
    circuit_breaker_threshold: Number(u.circuit_breaker_threshold || 0) >= 1 ? Math.min(50, Math.floor(Number(u.circuit_breaker_threshold))) : 0,
    circuit_breaker_cooldown_sec: Number(u.circuit_breaker_cooldown_sec || 0) >= 15 ? Math.min(86400, Math.floor(Number(u.circuit_breaker_cooldown_sec))) : 0,
    circuit_breaker_status_str: Array.isArray(u.circuit_breaker_status) ? u.circuit_breaker_status.join(", ") : "",
    models_str: Array.isArray(u.models) ? u.models.join(", ") : "",
    model_map_str: serializeModelMap(u.model_map),
    retry_status_str: Array.isArray(u.retry_status) ? u.retry_status.join(", ") : "",
    abort_status_str: Array.isArray(u.abort_status) ? u.abort_status.join(", ") : "",
    retry_keywords_str: Array.isArray(u.retry_keywords) ? u.retry_keywords.join(", ") : "",
    abort_keywords_str: Array.isArray(u.abort_keywords) ? u.abort_keywords.join(", ") : "",
    self_pool_semantics: u.self_pool_semantics !== false,
    enabled: u.enabled !== false,
    show_opts: false,
  };
}

function hydrateUpstreamsFromRoute(ch) {
  if (Array.isArray(ch.upstreams) && ch.upstreams.length > 0) {
    return ch.upstreams.map((u, idx) => makeUpstreamRow(u, idx + 1));
  }
  const rows = [];
  const pPools = Array.isArray(ch.primary_pools) ? ch.primary_pools.filter(Boolean) : [];
  const pOrigin = String(ch.primary_origin || "").trim();
  const pWeights = ch.primary_pool_weights && typeof ch.primary_pool_weights === "object" ? ch.primary_pool_weights : {};
  const pMaxInf = clampInflight(ch.primary_max_inflight ?? 0);
  const pCb = Boolean(ch.circuit_breaker_enabled);

  if (pPools.length > 0) {
    pPools.forEach((pid, i) => {
      rows.push(makeUpstreamRow({
        id: `u_p_${i + 1}`,
        priority: 1,
        weight: clampPoolWeight(pWeights[pid] ?? 1),
        pool_id: pid,
        max_inflight: pMaxInf,
        circuit_breaker_enabled: pCb,
        self_pool_semantics: ch.is_self_pool !== false,
        enabled: true,
      }, 1));
    });
  } else if (pOrigin) {
    rows.push(makeUpstreamRow({
      id: "u_p_1",
      priority: 1,
      weight: 1,
      origin: pOrigin,
      max_inflight: pMaxInf,
      circuit_breaker_enabled: pCb,
      self_pool_semantics: ch.is_self_pool !== false,
      enabled: true,
    }, 1));
  }

  let nextPri = 2;
  const chain = Array.isArray(ch.fallback_chain) ? ch.fallback_chain : [];
  if (chain.length > 0) {
    for (let sIdx = 0; sIdx < chain.length; sIdx++) {
      const st = chain[sIdx];
      if (!st) continue;
      const pools = Array.isArray(st.pools) ? st.pools.filter(Boolean) : [];
      const sw = st.pool_weights && typeof st.pool_weights === "object" ? st.pool_weights : {};
      if (pools.length > 0) {
        pools.forEach((pid, j) => {
          rows.push(makeUpstreamRow({
            id: `u_f_${sIdx + 1}_${j + 1}`,
            priority: nextPri,
            weight: clampPoolWeight(sw[pid] ?? 1),
            pool_id: pid,
            label: pools.length === 1 ? (st.label || "") : "",
            models: st.models,
            model_map: st.model_map,
            retry_status: st.retry_status,
            abort_status: st.abort_status,
            retry_keywords: st.retry_keywords,
            abort_keywords: st.abort_keywords,
            self_pool_semantics: st.self_pool_semantics !== false,
            enabled: st.enabled !== false,
          }, nextPri));
        });
        nextPri += 1;
      } else if (st.origin && String(st.origin).trim()) {
        rows.push(makeUpstreamRow({
          id: `u_f_${sIdx + 1}`,
          priority: nextPri,
          weight: 1,
          origin: String(st.origin).trim(),
          has_api_key: Boolean(st.has_api_key),
          label: st.label || "",
          models: st.models,
          model_map: st.model_map,
          retry_status: st.retry_status,
          abort_status: st.abort_status,
          retry_keywords: st.retry_keywords,
          abort_keywords: st.abort_keywords,
          self_pool_semantics: st.self_pool_semantics !== false,
          enabled: st.enabled !== false,
        }, nextPri));
        nextPri += 1;
      }
    }
  } else {
    if (!ch.is_self_pool && ch.fallback_origin && String(ch.fallback_origin).trim()) {
      rows.push(makeUpstreamRow({
        id: "u_f_1",
        priority: nextPri++,
        origin: String(ch.fallback_origin).trim(),
        self_pool_semantics: true,
        enabled: true,
      }));
    }
    const fp = Array.isArray(ch.fallback_pools) ? ch.fallback_pools.filter(Boolean) : [];
    for (let i = 0; i < fp.length; i++) {
      rows.push(makeUpstreamRow({
        id: `u_fp_${i + 1}`,
        priority: nextPri++,
        pool_id: fp[i],
        self_pool_semantics: true,
        enabled: true,
      }));
    }
  }

  return rows.length > 0 ? rows : [makeUpstreamRow({}, 1)];
}

function addUpstreamRow() {
  const list = form.value.upstreams || [];
  const maxPri = list.reduce((acc, r) => Math.max(acc, clampPriority(r.priority)), 0);
  const nextPri = Math.min(99, maxPri + 1);
  form.value.upstreams.push(makeUpstreamRow({ priority: nextPri }, nextPri));
  if (list.length >= 2) {
    form.value.enable_fallback = true;
  }
}

function removeUpstreamRow(idx) {
  if ((form.value.upstreams || []).length <= 1) return;
  form.value.upstreams.splice(idx, 1);
}

function moveUpstreamRow(idx, delta) {
  const arr = form.value.upstreams;
  const target = idx + delta;
  if (target < 0 || target >= arr.length) return;
  const curPri = arr[idx].priority;
  const tgtPri = arr[target].priority;
  arr[idx].priority = tgtPri;
  arr[target].priority = curPri;
  const tmp = arr[idx];
  arr[idx] = arr[target];
  arr[target] = tmp;
}

const tierStatsMap = computed(() => {
  const map = new Map();
  for (const row of form.value.upstreams || []) {
    if (!row || row.enabled === false) continue;
    const p = clampPriority(row.priority);
    if (!map.has(p)) map.set(p, []);
    map.get(p).push(row);
  }
  return map;
});

const minEnabledPriority = computed(() => {
  const keys = Array.from(tierStatsMap.value.keys());
  return keys.length ? Math.min(...keys) : 1;
});

function sameTierRows(priority) {
  return tierStatsMap.value.get(clampPriority(priority)) || [];
}

function sameTierCount(priority) {
  return sameTierRows(priority).length;
}

function sameTierRatioBadge(priority) {
  const rows = sameTierRows(priority);
  if (rows.length < 2) return "";
  return rows.map((r) => String(clampPoolWeight(r.weight))).join(":");
}

function rowAdvancedCount(row) {
  if (!row) return 0;
  let n = 0;
  if (String(row.models_str || "").trim()) n += 1;
  if (String(row.retry_status_str || "").trim()) n += 1;
  if (String(row.abort_status_str || "").trim()) n += 1;
  if (String(row.retry_keywords_str || "").trim()) n += 1;
  if (String(row.abort_keywords_str || "").trim()) n += 1;
  if (String(row.label || "").trim()) n += 1;
  if (String(row.model_map_str || "").trim()) n += 1;
  if (Number(row.circuit_breaker_threshold || 0) > 0) n += 1;
  if (Number(row.circuit_breaker_cooldown_sec || 0) > 0) n += 1;
  if (String(row.circuit_breaker_status_str || "").trim()) n += 1;
  if (form.value.kind === "gemini_dual" && row.self_pool_semantics === false) n += 1;
  return n;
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
    case "gemini_dual": return t("routes.builtinDesc_gemini_dual");
    case "openai_video": return t("routes.builtinDesc_video_standard");
    case "openai_standard": return t("routes.builtinDesc_openai_standard");
    case "gemini_standard": return t("routes.builtinDesc_gemini_standard");
    default: return t("routes.builtinDesc_openai_image");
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

const poolByIdMap = computed(() => {
  const m = new Map();
  for (const p of availablePools.value) {
    if (p && p.id) m.set(p.id, p);
  }
  return m;
});

function resolvePoolById(pid) {
  return poolByIdMap.value.get(pid) || { id: pid, name: pid, provider: "" };
}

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

function describeSinglePoolInheritance(poolId) {
  const clean = String(poolId || "").trim();
  if (!clean) return null;
  const p = resolvePoolById(clean);
  return {
    name: p.name || clean,
    hasKey: poolHasInferenceKey(p),
    mapCount: poolModelMapCount(p),
    maxInflight: Number(p.maxInflight || 0),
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

const effectiveChainSummary = computed(() => {
  const byPri = new Map();
  for (const row of form.value.upstreams || []) {
    if (!row || row.enabled === false) continue;
    const isPool = row.mode === "pool";
    const hasTarget = isPool ? Boolean(row.pool_id) : Boolean(row.origin && row.origin.trim());
    if (!hasTarget) continue;
    const p = clampPriority(row.priority);
    if (!byPri.has(p)) byPri.set(p, []);
    byPri.get(p).push(row);
  }
  const sortedPris = Array.from(byPri.keys()).sort((a, b) => a - b);
  return sortedPris.map((pri, idx) => {
    const rows = byPri.get(pri);
    const totalW = rows.reduce((acc, r) => acc + clampPoolWeight(r.weight), 0);
    const names = rows.map((r) => {
      const base = r.label.trim()
        || (r.mode === "pool" ? resolvePoolById(r.pool_id).name : r.origin.trim());
      if (rows.length >= 2) {
        const pct = Math.round((clampPoolWeight(r.weight) / Math.max(1, totalW)) * 100);
        return `${base} (${pct}%)`;
      }
      return base;
    });
    const metaParts = [];
    const caps = rows.filter((r) => clampInflight(r.max_inflight) > 0).map((r) => clampInflight(r.max_inflight));
    if (caps.length === 1 && rows.length === 1) {
      metaParts.push(`${t("channelModal.upsCapShort")} ${caps[0]}`);
    } else if (caps.length > 0) {
      metaParts.push(`${t("channelModal.upsCapShort")} ${caps.join("/")}`);
    }
    if (rows.some((r) => r.circuit_breaker_enabled)) {
      metaParts.push(t("routes.cbShortTag"));
    }
    if (rows.length === 1) {
      const r = rows[0];
      if (r.mode === "pool") {
        const inh = describeSinglePoolInheritance(r.pool_id);
        if (inh) {
          metaParts.push(inh.hasKey ? t("channelModal.inheritKeyShort") : (idx === 0 ? t("channelModal.passthroughKeyShort") : t("channelModal.globalKeyShort")));
        }
      } else {
        metaParts.push((r.api_key.trim() || r.has_api_key) ? t("channelModal.customKeyShort") : (idx === 0 ? t("channelModal.passthroughKeyShort") : t("channelModal.globalKeyShort")));
      }
    } else {
      metaParts.push(`${t("channelModal.sameTierShort")} ${rows.map((r) => clampPoolWeight(r.weight)).join(":")}`);
    }
    return {
      tier: `#${pri}`,
      name: names.join(" + "),
      meta: metaParts.join(" | "),
      ok: idx === 0 || form.value.enable_fallback,
      isTop: idx === 0,
    };
  });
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
  ([open, ch, idx], prev) => {
    if (!open) return;
    const wasOpen = Boolean(prev && prev[0]);
    saving.value = false;
    if (ch && idx >= 0) {
      isEdit.value = true;
      editIdx.value = idx;
      const pMode = inferChannelProtoMode(ch);
      const k = kindForProtoMode(pMode);
      const dfm = Array.isArray(ch.direct_fallback_models) ? ch.direct_fallback_models.join(", ") : "";
      const mms = serializeModelMap(ch.model_map);
      const tSec = Number.isFinite(Number(ch.timeout_sec)) && Number(ch.timeout_sec) >= 30 ? Math.floor(Number(ch.timeout_sec)) : 0;
      const cbThresh = Number.isFinite(Number(ch.circuit_breaker_threshold)) && Number(ch.circuit_breaker_threshold) >= 1 ? Math.min(50, Math.floor(Number(ch.circuit_breaker_threshold))) : 5;
      const cbCool = Number.isFinite(Number(ch.circuit_breaker_cooldown_sec)) && Number(ch.circuit_breaker_cooldown_sec) >= 15 ? Math.min(86400, Math.floor(Number(ch.circuit_breaker_cooldown_sec))) : 1800;
      const cbStatusStr = Array.isArray(ch.circuit_breaker_status) ? ch.circuit_breaker_status.join(", ") : "";
      form.value = {
        id: ch.id || "",
        label: ch.label || "",
        prefix: ch.prefix || "/openai",
        protoMode: pMode,
        kind: k,
        rule: normalizeLegacyRuleId(ch.rule) || defaultRuleForProtoMode(pMode),
        upstreams: hydrateUpstreamsFromRoute(ch),
        enable_fallback: Boolean(ch.enable_fallback),
        size_intercept_enabled: Boolean(ch.size_intercept_enabled),
        fallback_retries: Number.isInteger(ch.fallback_retries) && ch.fallback_retries >= 1 ? ch.fallback_retries : 0,
        timeout_sec: tSec,
        circuit_breaker_threshold: cbThresh,
        circuit_breaker_cooldown_sec: cbCool,
        circuit_breaker_status_str: cbStatusStr,
        model_resilience: Array.isArray(ch.model_resilience) ? ch.model_resilience.map((mr) => makeModelResilienceRow(mr)) : [],
        fallback_group: ch.fallback_group || "",
        folder: ch.folder || defaultFolderForProtoMode(pMode),
        oss_origin: ch.oss_origin || "",
        direct_fallback_models_str: dfm,
        model_map_str: mms,
      };
    } else {
      isEdit.value = false;
      editIdx.value = -1;
      form.value = {
        id: "ch_" + Date.now().toString(36),
        label: "",
        prefix: "/openai-" + Math.random().toString(36).slice(2, 5),
        protoMode: "openai_image",
        kind: "openai",
        rule: "openai-image",
        upstreams: [makeUpstreamRow({ priority: 1 }, 1)],
        enable_fallback: false,
        size_intercept_enabled: false,
        fallback_retries: 0,
        timeout_sec: 0,
        circuit_breaker_threshold: 5,
        circuit_breaker_cooldown_sec: 1800,
        circuit_breaker_status_str: "",
        model_resilience: [],
        fallback_group: "",
        folder: "oai",
        oss_origin: "",
        direct_fallback_models_str: "",
        model_map_str: "",
      };
    }
    if (!wasOpen) {
      activeTab.value = "basic";
    }
    formBaseline.value = JSON.stringify(form.value);
  },
  { immediate: true }
);

const isDirty = computed(() => Boolean(formBaseline.value) && JSON.stringify(form.value) !== formBaseline.value);

watch(
  () => [store.modals.channelEditor, isDirty.value],
  ([open, dirty]) => {
    store.modalDirty.channelEditor = Boolean(open && dirty);
  },
  { immediate: true }
);

const editorTabOptions = computed(() => {
  const activeUpsCnt = (form.value.upstreams || []).filter((u) => u && u.enabled !== false).length;
  const anyCb = (form.value.upstreams || []).some((u) => u && u.enabled !== false && u.circuit_breaker_enabled);
  const resCnt = (form.value.model_resilience || []).filter((r) => String(r?.model || "").trim()).length;
  const advCnt = [
    Number(form.value.timeout_sec || 0) > 0,
    Boolean(form.value.model_map_str?.trim()),
    Boolean(form.value.fallback_group?.trim()),
    Boolean(form.value.oss_origin?.trim()),
    Boolean(form.value.direct_fallback_models_str?.trim()),
  ].filter(Boolean).length;
  return [
    { value: "basic", label: t("channelModal.tabRouting"), count: activeUpsCnt || "" },
    { value: "resilience", label: t("channelModal.tabResilience"), count: resCnt || (anyCb ? "CB" : "") },
    { value: "advanced", label: t("channelModal.tabAdvanced"), count: advCnt || "" },
  ];
});

function onBackdropClick() {
  if (isDirty.value) {
    toast(t("common.unsavedBackdropHint"), "warn");
    return;
  }
  store.modals.channelEditor = false;
}

async function submit() {
  const label = form.value.label.trim();
  let prefix = form.value.prefix.trim();

  if (!label) {
    activeTab.value = "basic";
    toast(t("channelModal.errLabelRequired"), "warn");
    return;
  }
  if (!prefix) {
    activeTab.value = "basic";
    toast(t("channelModal.errPrefixRequired"), "warn");
    return;
  }
  if (!prefix.startsWith("/")) prefix = "/" + prefix;
  prefix = prefix.replace(/\/+$/, "");
  if (prefix.length < 2) {
    activeTab.value = "basic";
    toast(t("channelModal.errPrefixRoot"), "warn");
    return;
  }

  for (const row of form.value.upstreams || []) {
    if (row.mode !== "pool" && hasInvalidKeyChars(row.api_key)) {
      activeTab.value = "basic";
      toast(t("poolModal.errKeyInvalid"), "warn");
      return;
    }
  }

  const builtUpstreams = (form.value.upstreams || [])
    .map((row, idx) => {
      const isPool = row.mode === "pool";
      const poolId = isPool ? String(row.pool_id || "").trim() : "";
      const origin = isPool ? "" : String(row.origin || "").trim();
      const models = String(row.models_str || "").split(/[,;\n，；]+/).map((s) => s.trim()).filter(Boolean);
      const retryKeywords = String(row.retry_keywords_str || "").split(/[,;\n，；]+/).map((s) => s.trim()).filter(Boolean);
      const abortKeywords = String(row.abort_keywords_str || "").split(/[,;\n，；]+/).map((s) => s.trim()).filter(Boolean);
      return {
        id: row.id && row.id.trim() ? row.id.trim() : `u_${idx + 1}`,
        priority: clampPriority(row.priority),
        weight: clampPoolWeight(row.weight),
        pool_id: poolId,
        origin,
        api_key: isPool ? "" : String(row.api_key || "").trim(),
        has_api_key: isPool ? false : Boolean(row.has_api_key || String(row.api_key || "").trim()),
        label: String(row.label || "").trim(),
        max_inflight: clampInflight(row.max_inflight),
        circuit_breaker_enabled: Boolean(row.circuit_breaker_enabled),
        circuit_breaker_threshold: Number(row.circuit_breaker_threshold || 0) >= 1 ? Math.min(50, Math.floor(Number(row.circuit_breaker_threshold))) : 0,
        circuit_breaker_cooldown_sec: Number(row.circuit_breaker_cooldown_sec || 0) >= 15 ? Math.min(86400, Math.floor(Number(row.circuit_breaker_cooldown_sec))) : 0,
        circuit_breaker_status: parseStatusListStr(row.circuit_breaker_status_str),
        models,
        model_map: parseModelMapStr(row.model_map_str),
        retry_status: parseStatusListStr(row.retry_status_str),
        abort_status: parseStatusListStr(row.abort_status_str),
        retry_keywords: retryKeywords,
        abort_keywords: abortKeywords,
        self_pool_semantics: row.self_pool_semantics !== false,
        enabled: row.enabled !== false,
      };
    })
    .filter((u) => u.pool_id.length > 0 || u.origin.length > 0);

  if (builtUpstreams.length === 0) {
    activeTab.value = "basic";
    toast(t("channelModal.errUpstreamsRequired"), "warn");
    return;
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

  const builtModelResilience = (form.value.model_resilience || [])
    .map((mr) => {
      const m = String(mr.model || "").trim();
      if (!m) return null;
      const out = { model: m };
      const rawCap = String(mr.max_inflight ?? "").trim();
      if (rawCap !== "" && Number.isFinite(Number(rawCap)) && Number(rawCap) >= 0) {
        out.primary_max_inflight = Math.min(2000, Math.floor(Number(rawCap)));
      }
      if (mr.cb_mode === "on") out.circuit_breaker_enabled = true;
      else if (mr.cb_mode === "off") out.circuit_breaker_enabled = false;
      const rawTh = String(mr.threshold ?? "").trim();
      if (rawTh !== "" && Number.isFinite(Number(rawTh)) && Number(rawTh) >= 1) {
        out.circuit_breaker_threshold = Math.max(1, Math.min(50, Math.floor(Number(rawTh))));
      }
      const rawCd = String(mr.cooldown_sec ?? "").trim();
      if (rawCd !== "" && Number.isFinite(Number(rawCd)) && Number(rawCd) >= 15) {
        out.circuit_breaker_cooldown_sec = Math.max(15, Math.min(86400, Math.floor(Number(rawCd))));
      }
      return out;
    })
    .filter(Boolean);

  const hasMultiUpstreams = builtUpstreams.filter((u) => u.enabled).length >= 2;
  const resolvedKind = kindForProtoMode(form.value.protoMode);
  const nextChannel = Object.assign({}, baseObj, {
    id: form.value.id || prefix.slice(1).replace(/[/-]/g, "_"),
    label,
    prefix,
    kind: resolvedKind,
    rule: form.value.rule || defaultRuleForProtoMode(form.value.protoMode),
    upstreams: builtUpstreams,
    primary_pools: [],
    primary_lb_mode: "",
    primary_pool_weights: {},
    primary_origin: "",
    fallback_origin: "",
    fallback_pools: [],
    fallback_chain: [],
    enable_fallback: Boolean(form.value.enable_fallback && hasMultiUpstreams),
    size_intercept_enabled: Boolean(form.value.protoMode === "gemini_dual" && form.value.size_intercept_enabled && hasMultiUpstreams),
    fallback_retries: hasMultiUpstreams && form.value.fallback_retries >= 1 ? form.value.fallback_retries : null,
    timeout_sec: rawTimeout >= 30 ? Math.min(1800, rawTimeout) : null,
    circuit_breaker_threshold: Math.max(1, Math.min(50, Math.floor(Number(form.value.circuit_breaker_threshold) || 5))),
    circuit_breaker_cooldown_sec: Math.max(15, Math.min(86400, Math.floor(Number(form.value.circuit_breaker_cooldown_sec) || 1800))),
    circuit_breaker_status: parseStatusListStr(form.value.circuit_breaker_status_str),
    model_resilience: hasMultiUpstreams ? builtModelResilience : [],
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
  <div class="ka-backdrop modal-top" :class="{ open: store.modals.channelEditor }" @click.self="onBackdropClick">
    <section class="ka-modal editor-wide" role="dialog" aria-modal="true" :aria-label="t('channelModal.ariaLabel')">
      <header class="ka-modal-head">
        <div class="ka-modal-head-left">
          <strong class="ka-modal-title">{{ isEdit ? t("channelModal.titleEdit") : t("channelModal.titleAdd") }}</strong>
          <span v-if="form.prefix" class="ka-badge mono" style="height:20px;padding:0 7px;font-size:10.5px">{{ form.prefix }}</span>
          <span v-if="isDirty" class="ka-badge warn" style="height:20px;padding:0 8px;font-size:10.5px">
            <span class="tag-dot"></span>{{ t("common.unsavedChanges") }}
          </span>
        </div>
        <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="store.modals.channelEditor = false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
        </button>
      </header>

      <template v-if="store.modals.channelEditor">
        <div class="ka-modal-subbar">
          <div class="ka-subbar-tabs">
            <SegmentedTabs v-model="activeTab" :options="editorTabOptions" size="sm" />
          </div>
        </div>

        <div class="ka-modal-body-scroll">
          <!-- TAB 1: ROUTE IDENTITY + UNIFIED FLAT UPSTREAM DISPATCH TABLE -->
          <div v-if="activeTab === 'basic'" class="cfg-pane">
            <div class="cfg-endpoint-banner">
              <span>{{ t("channelModal.introPrefix") }}</span>
              <code class="mono">{{ gatewayOrigin }}{{ form.prefix || "/openai" }}</code>
              <span>{{ t("channelModal.introMid") }}</span>
              <code class="mono">http://127.0.0.1:18787{{ form.prefix || "/openai" }}</code>
              <span>{{ t("channelModal.introSuffix") }}</span>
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
            </div>

            <!-- Unified Flat Upstream Dispatch Table (No Primary/Backup Split!) -->
            <div class="cfg-section">
              <div class="cfg-section-head">
                <div class="cfg-section-title">
                  <span>{{ t("channelModal.upstreamsTableTitle") }}</span>
                  <span class="cfg-section-sub">{{ t("channelModal.upstreamsTableSub") }}</span>
                </div>
                <button type="button" class="ka-btn xs primary" @click="addUpstreamRow">{{ t("channelModal.addUpstreamRowBtn") }}</button>
              </div>
              <div class="ka-switch-group">
                <div class="cfg-card-body">
                  <div class="fb-chain-list">
                    <div
                      v-for="(row, rIdx) in form.upstreams"
                      :key="row._key"
                      class="fb-chain-step ups-row-card"
                      :class="{ 'is-off': !row.enabled }"
                    >
                      <div class="fb-chain-head">
                        <div class="ups-head-left">
                          <label class="ups-pri-pill" :title="t('channelModal.upsPriorityTip')">
                            <span class="ups-pri-lbl">{{ t("channelModal.upsPriorityShort") }}</span>
                            <input
                              v-model.number="row.priority"
                              type="number"
                              min="1"
                              max="99"
                              class="ups-pri-input mono"
                              @blur="row.priority = clampPriority(row.priority)"
                            />
                          </label>
                          <SegmentedTabs v-model="row.mode" :options="rowModeOptions" size="xs" />
                          <span v-if="row.enabled && sameTierCount(row.priority) >= 2" class="ups-tier-badge mono">
                            {{ t("channelModal.sameTierShort") }} {{ sameTierRatioBadge(row.priority) }}
                          </span>
                        </div>
                        <div class="fb-chain-acts">
                          <button type="button" class="ka-btn xs" :disabled="rIdx === 0" :title="t('common.moveUp')" @click="moveUpstreamRow(rIdx, -1)">↑</button>
                          <button type="button" class="ka-btn xs" :disabled="rIdx === form.upstreams.length - 1" :title="t('common.moveDown')" @click="moveUpstreamRow(rIdx, 1)">↓</button>
                          <button
                            type="button"
                            class="ka-btn xs"
                            :class="{ 'is-has-adv': !row.show_opts && rowAdvancedCount(row) > 0 }"
                            @click="row.show_opts = !row.show_opts"
                          >
                            <span>{{ row.show_opts ? t("common.collapse") : t("common.advanced") }}</span>
                            <span v-if="!row.show_opts && rowAdvancedCount(row) > 0" class="step-adv-badge mono">{{ rowAdvancedCount(row) }}</span>
                          </button>
                          <input v-model="row.enabled" type="checkbox" class="ka-toggle" :title="t('channelModal.toggleTierTip')" />
                          <button
                            type="button"
                            class="ka-btn xs danger"
                            :disabled="form.upstreams.length <= 1"
                            :title="t('common.remove')"
                            @click="removeUpstreamRow(rIdx)"
                          >×</button>
                        </div>
                      </div>

                      <!-- Target Selector (Bound Channel or Custom Origin) -->
                      <div v-if="row.mode === 'pool'" style="display:flex;flex-direction:column;gap:6px">
                        <div v-if="!availablePools.length" style="font-size:11px;color:var(--st-text-3)">
                          {{ t("channelModal.noPoolsHint") }}
                        </div>
                        <template v-else>
                          <CustomSelect
                            v-model="row.pool_id"
                            :options="poolSelectOptions"
                            :placeholder="t('channelModal.selectOnePoolPh')"
                          />
                          <template v-for="inh in [describeSinglePoolInheritance(row.pool_id)]" :key="row._key + '_inh'">
                            <div v-if="inh" class="inherit-pill">
                              <span class="ka-badge" :class="inh.hasKey ? 'ok' : 'info'" style="height:18px;padding:0 6px;font-size:10px">
                                {{ inh.hasKey ? t("channelModal.inheritKeyBadge") : (clampPriority(row.priority) === minEnabledPriority ? t("channelModal.passthroughKeyShort") : t("channelModal.globalKeyShort")) }}
                              </span>
                              <span>
                                {{ t("channelModal.inheritSummaryText", { name: inh.name, count: inh.mapCount }) }}
                                <template v-if="inh.maxInflight > 0"> | {{ t("channelModal.poolGlobalCapInline", { n: inh.maxInflight }) }}</template>
                              </span>
                            </div>
                          </template>
                        </template>
                      </div>

                      <div v-else class="ka-form-grid" style="gap:8px">
                        <div class="ka-field">
                          <label>{{ t("channelModal.upsOriginLabel") }}</label>
                          <input v-model="row.origin" class="ka-input mono" type="text" :placeholder="t('channelModal.stepOriginPh')" />
                        </div>
                        <div class="ka-field">
                          <label>{{ t("channelModal.upsKeyLabel") }}</label>
                          <input
                            v-model="row.api_key"
                            class="ka-input mono"
                            type="password"
                            autocomplete="new-password"
                            :placeholder="row.has_api_key ? t('settings.feishuWebhookConfigured') : (clampPriority(row.priority) === minEnabledPriority ? t('channelModal.keyPassthroughPh') : 'sk-...')"
                          />
                          <div v-if="hasInvalidKeyChars(row.api_key)" class="key-warn-bar">
                            <span>{{ t("poolModal.keyInvalidWarn") }}</span>
                            <button type="button" class="ka-btn xs" @click="row.api_key = sanitizeKeyValue(row.api_key)">{{ t("poolModal.cleanKeyBtn") }}</button>
                          </div>
                        </div>
                      </div>

                      <!-- Per-Row Core Scheduling Controls (Weight when same-tier >= 2 | Concurrency Cap | Independent Breaker) -->
                      <div class="ups-core-controls">
                        <label v-if="sameTierCount(row.priority) >= 2" class="ups-ctrl-item">
                          <span class="ups-ctrl-lbl">{{ t("channelModal.upsWeightShort") }}</span>
                          <input
                            v-model.number="row.weight"
                            type="number"
                            min="1"
                            max="100"
                            class="ups-ctrl-input mono"
                            @blur="row.weight = clampPoolWeight(row.weight)"
                          />
                        </label>
                        <label class="ups-ctrl-item" :title="t('channelModal.upsCapTip')">
                          <span class="ups-ctrl-lbl">{{ t("channelModal.upsCapLabel") }}</span>
                          <input
                            v-model.number="row.max_inflight"
                            type="number"
                            min="0"
                            max="2000"
                            class="ups-ctrl-input is-wide mono"
                            :placeholder="t('common.unlimited')"
                            @blur="row.max_inflight = clampInflight(row.max_inflight)"
                          />
                          <span class="ups-ctrl-unit">{{ Number(row.max_inflight || 0) > 0 ? t("common.unitConcurrency") : t("common.unlimited") }}</span>
                        </label>
                        <button
                          type="button"
                          class="choice-chip is-compact"
                          :class="{ 'is-on': row.circuit_breaker_enabled }"
                          :title="t('channelModal.upsCbTip')"
                          @click="row.circuit_breaker_enabled = !row.circuit_breaker_enabled"
                        >
                          <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                          <span>{{ t("channelModal.upsCbToggle") }}</span>
                        </button>
                      </div>

                      <!-- Unified Collapsed Advanced Drawer -->
                      <div v-if="row.show_opts" class="ka-form-grid" style="gap:8px;padding-top:8px;border-top:1px dashed var(--st-border)">
                        <div class="ka-field full">
                          <label>{{ t("channelModal.stepModelsLabel") }}</label>
                          <input v-model="row.models_str" class="ka-input mono" type="text" :placeholder="t('channelModal.stepModelsPh')" />
                        </div>
                        <div class="ka-field">
                          <label>{{ t("channelModal.stepStatusLabel") }}</label>
                          <input v-model="row.retry_status_str" class="ka-input mono" type="text" placeholder="429, 500, 502, 503" />
                        </div>
                        <div class="ka-field">
                          <label>{{ t("channelModal.stepAbortStatusLabel") }}</label>
                          <input v-model="row.abort_status_str" class="ka-input mono" type="text" placeholder="400, 429, 451" />
                        </div>
                        <div class="ka-field">
                          <label>{{ t("channelModal.stepRetryKeywordsLabel") }}</label>
                          <input v-model="row.retry_keywords_str" class="ka-input" type="text" :placeholder="t('channelModal.stepRetryKeywordsPh')" />
                        </div>
                        <div class="ka-field">
                          <label>{{ t("channelModal.stepAbortKeywordsLabel") }}</label>
                          <input v-model="row.abort_keywords_str" class="ka-input" type="text" :placeholder="t('channelModal.stepAbortKeywordsPh')" />
                        </div>
                        <template v-if="row.circuit_breaker_enabled">
                          <div class="ka-field">
                            <label>{{ t("channelModal.rowCbThreshLabel") }}</label>
                            <input v-model.number="row.circuit_breaker_threshold" class="ka-input mono" type="number" min="0" max="50" :placeholder="t('channelModal.mrInheritPh')" />
                          </div>
                          <div class="ka-field">
                            <label>{{ t("channelModal.rowCbCoolLabel") }}</label>
                            <input v-model.number="row.circuit_breaker_cooldown_sec" class="ka-input mono" type="number" min="0" max="86400" :placeholder="t('channelModal.mrInheritPh')" />
                          </div>
                          <div class="ka-field full">
                            <label>{{ t("channelModal.cbStatusLabel") }}</label>
                            <input v-model="row.circuit_breaker_status_str" class="ka-input mono" type="text" :placeholder="t('channelModal.cbStatusPh')" />
                          </div>
                        </template>
                        <div class="ka-field full">
                          <label>{{ t("channelModal.stepLabelName") }}</label>
                          <input v-model="row.label" class="ka-input" type="text" :placeholder="t('channelModal.stepLabelPh')" />
                        </div>
                        <div class="ka-field full">
                          <label>{{ t("channelModal.stepModelMapLabel") }}</label>
                          <input v-model="row.model_map_str" class="ka-input mono" type="text" :placeholder="t('channelModal.stepModelMapPh')" />
                        </div>
                        <div v-if="form.kind === 'gemini_dual'" class="ka-field full">
                          <label style="display:flex;align-items:center;gap:8px;cursor:pointer;font-size:11.5px;color:var(--st-text-2)">
                            <input v-model="row.self_pool_semantics" type="checkbox" class="ka-toggle" />
                            <span>{{ t("channelModal.stepGemExtToggle") }}</span>
                          </label>
                        </div>
                      </div>
                    </div>
                  </div>
                </div>
              </div>
            </div>

            <!-- Effective Chain Summary Preview -->
            <div v-if="effectiveChainSummary.length" class="chain-preview-box">
              <div style="font-size:11px;color:var(--st-text-3);font-weight:580">{{ t("channelModal.effectiveChainTitle") }}</div>
              <div class="chain-preview-list mono">
                <div v-for="(hop, hIdx) in effectiveChainSummary" :key="hIdx" class="chain-preview-row">
                  <span class="ka-badge" :class="hop.isTop ? 'info' : (hop.ok ? 'ok' : '')" style="height:18px;padding:0 6px;font-size:10px">{{ hop.tier }}</span>
                  <strong style="font-size:11.5px;color:var(--st-text);overflow:hidden;text-overflow:ellipsis;white-space:nowrap">{{ hop.name }}</strong>
                  <span style="font-size:11px;color:var(--st-text-3);margin-left:auto;white-space:nowrap">{{ hop.meta }}</span>
                </div>
              </div>
            </div>
          </div>

          <!-- TAB 2: ROUTE FAILOVER SWITCHES, DEFAULT BREAKER PARAMS & PER-MODEL OVERRIDES -->
          <div v-else-if="activeTab === 'resilience'" class="cfg-pane">
            <div class="ka-switch-group">
              <label class="ka-switch-card">
                <div class="ka-switch-info">
                  <strong>{{ t("channelModal.autoFailoverTitle") }}</strong>
                  <small>{{ t("channelModal.autoFailoverDesc") }}</small>
                </div>
                <input v-model="form.enable_fallback" type="checkbox" class="ka-toggle" />
              </label>

              <label v-if="form.protoMode === 'gemini_dual'" class="ka-switch-card cfg-divider">
                <div class="ka-switch-info">
                  <strong>{{ t("channelModal.shrinkRedrawTitle") }}</strong>
                  <small>{{ t("channelModal.shrinkRedrawDesc") }}</small>
                </div>
                <input v-model="form.size_intercept_enabled" type="checkbox" class="ka-toggle" />
              </label>

              <div class="cfg-compact-block cfg-divider">
                <div class="cfg-inline-row">
                  <span style="font-size:12px;color:var(--st-text);font-weight:580">{{ t("channelModal.retryCountLabel") }}</span>
                  <SegmentedTabs v-model="form.fallback_retries" :options="retryCountOptions" size="xs" />
                </div>
              </div>
            </div>

            <!-- Route Default Circuit Breaker Parameters (Inherited by all upstream rows with Breaker enabled) -->
            <div class="cfg-section">
              <div class="cfg-section-head">
                <div class="cfg-section-title">
                  <span>{{ t("channelModal.cbDefaultSectionTitle") }}</span>
                  <span class="cfg-section-sub">{{ t("channelModal.cbDefaultSectionSub") }}</span>
                </div>
              </div>
              <div class="ka-switch-group">
                <div class="cfg-card-body">
                  <div class="ka-form-grid" style="gap:10px">
                    <div class="ka-field">
                      <label>{{ t("channelModal.cbThresholdLabel") }}</label>
                      <input v-model.number="form.circuit_breaker_threshold" class="ka-input mono" type="number" min="1" max="50" />
                    </div>
                    <div class="ka-field">
                      <label>{{ t("channelModal.cbStatusLabel") }}</label>
                      <input v-model="form.circuit_breaker_status_str" class="ka-input mono" type="text" :placeholder="t('channelModal.cbStatusPh')" />
                    </div>
                  </div>
                  <div class="cfg-compact-head" style="padding-top:2px">
                    <div class="cfg-compact-title">
                      <strong style="font-size:12px">{{ t("channelModal.cbCooldownLabel") }}</strong>
                    </div>
                    <div class="cfg-num-ctrl">
                      <input
                        v-model.number="form.circuit_breaker_cooldown_sec"
                        type="number"
                        min="15"
                        max="86400"
                        class="fb-cap-input mono"
                      />
                      <span class="cfg-num-unit mono">s</span>
                    </div>
                  </div>
                  <div class="fb-cap-presets">
                    <button
                      v-for="cd in [{ val: 180, lbl: '3m' }, { val: 300, lbl: '5m' }, { val: 900, lbl: '15m' }, { val: 1800, lbl: '30m' }, { val: 3600, lbl: '1h' }]"
                      :key="cd.val"
                      type="button"
                      class="fb-cap-pill mono"
                      :class="{ 'is-on': Number(form.circuit_breaker_cooldown_sec || 1800) === cd.val }"
                      @click="form.circuit_breaker_cooldown_sec = cd.val"
                    >
                      {{ cd.lbl }}
                    </button>
                  </div>
                </div>
              </div>
            </div>

            <!-- Optional Per-Model Resilience Overrides -->
            <div class="cfg-section">
              <div class="cfg-section-head">
                <div class="cfg-section-title">
                  <span>{{ t("channelModal.mrTitle") }}</span>
                  <span class="cfg-section-sub">{{ t("channelModal.mrSub") }}</span>
                </div>
                <button type="button" class="ka-btn xs" @click="addModelResilienceRow">{{ t("channelModal.mrAddBtn") }}</button>
              </div>
              <div class="ka-switch-group">
                <div class="cfg-card-body">
                  <div v-if="!form.model_resilience.length" style="font-size:11.5px;color:var(--st-text-3)">
                    {{ t("channelModal.mrEmptyHint") }}
                  </div>
                  <div v-else class="mr-list">
                    <div class="mr-head">
                      <span>{{ t("channelModal.mrColModel") }}</span>
                      <span>{{ t("channelModal.mrColCap") }}</span>
                      <span>{{ t("channelModal.mrColThresh") }}</span>
                      <span>{{ t("channelModal.mrColCool") }}</span>
                      <span style="text-align:center">{{ t("channelModal.mrColCb") }}</span>
                      <span></span>
                    </div>
                    <div v-for="(mr, mIdx) in form.model_resilience" :key="mr._k" class="mr-row">
                      <input v-model="mr.model" class="ka-input mono" type="text" placeholder="gemini-3-pro* / *flash*" />
                      <input v-model="mr.max_inflight" class="ka-input mono" type="number" min="0" max="2000" :placeholder="t('channelModal.mrInheritPh')" />
                      <input v-model="mr.threshold" class="ka-input mono" type="number" min="1" max="50" :placeholder="t('channelModal.mrInheritPh')" />
                      <input v-model="mr.cooldown_sec" class="ka-input mono" type="number" min="15" max="86400" :placeholder="t('channelModal.mrInheritPh')" />
                      <div class="mr-cb-cell">
                        <CustomSelect v-model="mr.cb_mode" :options="mrCbModeOptions" :minWidth="86" />
                      </div>
                      <button type="button" class="ka-btn xs danger" :title="t('common.remove')" @click="removeModelResilienceRow(mIdx)">×</button>
                    </div>
                  </div>
                </div>
              </div>
            </div>
          </div>

          <!-- TAB 3: ADVANCED OPTIONS -->
          <div v-else class="cfg-pane">
            <div class="ka-switch-group">
              <div class="cfg-compact-block">
                <div class="cfg-compact-head">
                  <div class="cfg-compact-title">
                    <strong>{{ t("channelModal.routeTimeoutLabel") }}</strong>
                  </div>
                  <div class="cfg-num-ctrl">
                    <input
                      v-model.number="form.timeout_sec"
                      type="number"
                      min="0"
                      max="1800"
                      step="10"
                      class="fb-cap-input mono"
                      placeholder="0"
                    />
                    <span class="cfg-num-unit mono">s</span>
                  </div>
                </div>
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
              </div>
            </div>

            <div class="ka-switch-group">
              <div class="cfg-card-body">
                <div class="ka-form-grid">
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
            <button type="button" class="ka-btn primary" :disabled="saving" @click="submit">{{ saving ? t("common.saving") : t("common.save") }}</button>
          </div>
        </footer>
      </template>
    </section>
  </div>
</template>
