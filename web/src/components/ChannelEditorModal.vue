<script setup>
import { ref, computed, watch, nextTick, onBeforeUnmount } from "vue";
import CustomSelect from "./CustomSelect.vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import { store, toast, postSettingsSection, openRuleEditorModal } from "../state/store";
import { formatRuleName, formatRuleDesc } from "../utils/format";
import { clampPoolWeight } from "../utils/form";
import { t } from "../i18n";

const isEdit = ref(false);
const editIdx = ref(-1);
const saving = ref(false);
const showRouteAdv = ref(false);
const formBaseline = ref("");
const selectedHopKey = ref("");
const addPickerVal = ref("");

const chainListRef = ref(null);
let flipAnimToken = 0;
let flipCleanupTimer = null;
let cleanupDragListeners = null;
let settleTimer = null;

const dragState = ref({
  active: false,
  settling: false,
  fromIdx: -1,
  overIdx: -1,
  dy: 0,
  stepPx: 0,
});

const pendingNewPoolMode = ref(""); // "" | "append" | "replace"
const knownPoolIdsBeforeCreate = ref(new Set());

const confirmDialog = ref({
  open: false,
  kind: "", // "remove_ups" | "delete_route"
  rowIdx: -1,
  title: "",
  body: "",
  okText: "",
});

const form = ref({
  id: "",
  label: "",
  prefix: "/openai",
  protoMode: "openai_image",
  kind: "openai",
  rule: "openai-image",
  upstreams: [],
  size_intercept_enabled: false,
  fallback_retries: 0,
  fallback_group: "",
  folder: "oai",
  oss_origin: "",
  direct_fallback_models_str: "",
});

function clampPriority(val) {
  const n = Math.floor(Number(val));
  if (!Number.isFinite(n) || n < 1) return 1;
  return Math.min(99, n);
}

function clampInflight(val) {
  if (val === "" || val === null || val === undefined) return 0;
  const n = Math.floor(Number(val));
  if (!Number.isFinite(n) || n <= 0) return 0;
  return Math.min(2000, n);
}

function clampHopTimeout(val) {
  if (val === "" || val === null || val === undefined) return 0;
  const n = Math.floor(Number(val));
  if (!Number.isFinite(n) || n <= 0) return 0;
  return Math.max(15, Math.min(1800, n));
}

function normalizeHopTimeoutInput(row) {
  if (!row) return;
  const c = clampHopTimeout(row.timeout_sec);
  row.timeout_sec = c > 0 ? String(c) : "";
}

function normalizeOriginKey(raw) {
  return String(raw || "").trim().replace(/\/+$/, "").toLowerCase();
}

const availablePools = computed(() =>
  Array.isArray(store.settings.data?.pools) ? store.settings.data.pools : []
);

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

function matchPoolIdByOrigin(rawOrigin) {
  const key = normalizeOriginKey(rawOrigin);
  if (!key) return "";
  for (const p of availablePools.value) {
    if (!p || !p.id) continue;
    if (
      normalizeOriginKey(p.relayOrigin) === key
      || normalizeOriginKey(p.origin) === key
    ) {
      return p.id;
    }
  }
  return "";
}

const mpCbModeOptions = computed(() => [
  { value: "inherit", label: t("channelModal.mrCbInherit") },
  { value: "on", label: t("channelModal.mrCbOn") },
  { value: "off", label: t("channelModal.mrCbOff") },
]);

function makeModelPolicyRow(mp = {}) {
  const hasCap = mp.max_inflight !== undefined && mp.max_inflight !== null && mp.max_inflight !== "";
  const hasTo = mp.timeout_sec !== undefined && mp.timeout_sec !== null && Number(mp.timeout_sec) > 0;
  const hasTh = mp.circuit_breaker_threshold !== undefined && mp.circuit_breaker_threshold !== null && Number(mp.circuit_breaker_threshold) > 0;
  const hasCd = mp.circuit_breaker_cooldown_sec !== undefined && mp.circuit_breaker_cooldown_sec !== null && Number(mp.circuit_breaker_cooldown_sec) > 0;
  const cbMode = mp.circuit_breaker_enabled === true
    ? "on"
    : (mp.circuit_breaker_enabled === false ? "off" : "inherit");
  return {
    _k: "mp_" + Math.random().toString(36).slice(2, 9),
    model: String(mp.model || ""),
    max_inflight: hasCap ? String(Math.min(2000, Math.max(0, Math.floor(Number(mp.max_inflight))))) : "",
    timeout_sec: hasTo ? String(clampHopTimeout(mp.timeout_sec)) : "",
    cb_mode: cbMode,
    threshold: hasTh ? String(Math.min(50, Math.max(1, Math.floor(Number(mp.circuit_breaker_threshold))))) : "",
    cooldown_sec: hasCd ? String(Math.min(86400, Math.max(15, Math.floor(Number(mp.circuit_breaker_cooldown_sec))))) : "",
  };
}

function addRowModelPolicy(row) {
  if (!row) return;
  if (!Array.isArray(row.model_policies)) row.model_policies = [];
  row.model_policies.push(makeModelPolicyRow());
}

function removeRowModelPolicy(row, idx) {
  if (!row || !Array.isArray(row.model_policies)) return;
  row.model_policies.splice(idx, 1);
}

function normalizeMpTimeoutInput(mp) {
  const c = clampHopTimeout(mp.timeout_sec);
  mp.timeout_sec = c > 0 ? String(c) : "";
}

function normalizeMpCapInput(mp) {
  const raw = String(mp.max_inflight ?? "").trim();
  if (!raw) {
    mp.max_inflight = "";
    return;
  }
  const n = Math.floor(Number(raw));
  if (!Number.isFinite(n) || n < 0) {
    mp.max_inflight = "";
    return;
  }
  mp.max_inflight = String(Math.min(2000, n));
}

function normalizeMpThreshInput(mp) {
  const raw = String(mp.threshold ?? "").trim();
  if (!raw) {
    mp.threshold = "";
    return;
  }
  const n = Math.floor(Number(raw));
  if (!Number.isFinite(n) || n <= 0) {
    mp.threshold = "";
    return;
  }
  mp.threshold = String(Math.min(50, Math.max(1, n)));
}

function normalizeMpCoolInput(mp) {
  const raw = String(mp.cooldown_sec ?? "").trim();
  if (!raw) {
    mp.cooldown_sec = "";
    return;
  }
  const n = Math.floor(Number(raw));
  if (!Number.isFinite(n) || n <= 0) {
    mp.cooldown_sec = "";
    return;
  }
  mp.cooldown_sec = String(Math.min(86400, Math.max(15, n)));
}

function recomputePriorities(list = form.value.upstreams) {
  if (!Array.isArray(list)) return;
  let cur = 1;
  for (let i = 0; i < list.length; i++) {
    const row = list[i];
    if (!row) continue;
    if (i === 0) {
      row.same_tier_prev = false;
      cur = 1;
    } else if (!row.same_tier_prev) {
      cur = Math.min(99, cur + 1);
    }
    row.priority = cur;
  }
}

function makeUpstreamRow(u = {}, fallbackPri = 1, sameTierPrev = false) {
  const explicitPoolId = String(u.pool_id || "").trim();
  const matchedPoolId = explicitPoolId || matchPoolIdByOrigin(u.origin);
  const defaultPoolId = availablePools.value.length > 0 ? availablePools.value[0].id : "";
  const resolvedPoolId = matchedPoolId || defaultPoolId;
  const rawHopTo = clampHopTimeout(u.timeout_sec);
  const rawTh = Number(u.circuit_breaker_threshold || 0);
  const rawCd = Number(u.circuit_breaker_cooldown_sec || 0);
  return {
    _key: "u_" + Math.random().toString(36).slice(2, 9),
    id: String(u.id || ""),
    priority: clampPriority(u.priority ?? fallbackPri),
    same_tier_prev: Boolean(sameTierPrev),
    weight: clampPoolWeight(u.weight ?? 1),
    pool_id: resolvedPoolId,
    max_inflight: clampInflight(u.max_inflight) > 0 ? String(clampInflight(u.max_inflight)) : "",
    timeout_sec: rawHopTo > 0 ? String(rawHopTo) : "",
    circuit_breaker_enabled: Boolean(u.circuit_breaker_enabled),
    circuit_breaker_threshold: rawTh >= 1 ? Math.min(50, Math.floor(rawTh)) : 5,
    circuit_breaker_cooldown_sec: rawCd >= 15 ? Math.min(86400, Math.floor(rawCd)) : 300,
    model_policies: Array.isArray(u.model_policies) ? u.model_policies.map((mp) => makeModelPolicyRow(mp)) : [],
    models_str: Array.isArray(u.models) ? u.models.join(", ") : "",
    enabled: u.enabled !== false,
  };
}

function hydrateUpstreamsFromRoute(ch) {
  if (Array.isArray(ch.upstreams) && ch.upstreams.length > 0) {
    const sorted = ch.upstreams
      .map((u, idx) => ({ u, idx, pri: clampPriority(u?.priority ?? idx + 1) }))
      .sort((a, b) => (a.pri - b.pri) || (a.idx - b.idx));
    const rows = sorted.map((item, pos) => {
      const samePrev = pos > 0 && item.pri === sorted[pos - 1].pri;
      return makeUpstreamRow(item.u, pos + 1, samePrev);
    });
    recomputePriorities(rows);
    return rows;
  }
  const single = [makeUpstreamRow({}, 1, false)];
  recomputePriorities(single);
  return single;
}

const selectedHopIdx = computed(() => {
  const list = form.value.upstreams || [];
  if (!list.length) return -1;
  const idx = list.findIndex((r) => r._key === selectedHopKey.value);
  return idx >= 0 ? idx : 0;
});

const selectedHop = computed(() => {
  const list = form.value.upstreams || [];
  const idx = selectedHopIdx.value;
  return idx >= 0 && idx < list.length ? list[idx] : null;
});

function ensureValidSelection() {
  const list = form.value.upstreams || [];
  if (!list.length) {
    selectedHopKey.value = "";
    return;
  }
  if (!list.some((r) => r._key === selectedHopKey.value)) {
    selectedHopKey.value = list[0]._key;
  }
}

function onPickAddChannel(poolId) {
  addPickerVal.value = "";
  const cleanId = String(poolId || "").trim();
  if (!cleanId) return;
  const list = form.value.upstreams || [];
  const nextPri = list.length + 1;
  const created = makeUpstreamRow({ priority: nextPri, pool_id: cleanId }, nextPri, false);
  list.push(created);
  recomputePriorities(list);
  selectedHopKey.value = created._key;
}

function openQuickCreatePool(mode = "append") {
  knownPoolIdsBeforeCreate.value = new Set(availablePools.value.map((p) => p.id));
  pendingNewPoolMode.value = mode;
  store.settings.editingPool = null;
  store.modals.poolEditor = true;
}

watch(
  () => availablePools.value.map((p) => p.id).join(","),
  () => {
    if (!store.modals.channelEditor || !pendingNewPoolMode.value) return;
    const prevSet = knownPoolIdsBeforeCreate.value;
    const created = availablePools.value.find((p) => p && p.id && !prevSet.has(p.id));
    if (!created) return;
    const mode = pendingNewPoolMode.value;
    pendingNewPoolMode.value = "";
    if (mode === "replace" && selectedHop.value) {
      selectedHop.value.pool_id = created.id;
    } else {
      const list = form.value.upstreams || [];
      const emptyRow = list.find((r) => !r.pool_id);
      if (emptyRow) {
        emptyRow.pool_id = created.id;
        selectedHopKey.value = emptyRow._key;
      } else {
        onPickAddChannel(created.id);
      }
    }
  }
);

function rowDisplayName(row) {
  if (!row) return "";
  if (row.pool_id) {
    return resolvePoolById(row.pool_id).name || row.pool_id;
  }
  return "";
}

function resetHopPolicies(row) {
  if (!row) return;
  const list = form.value.upstreams || [];
  row.max_inflight = "";
  row.timeout_sec = "";
  row.circuit_breaker_enabled = false;
  row.circuit_breaker_threshold = 5;
  row.circuit_breaker_cooldown_sec = 300;
  row.model_policies = [];
  row.models_str = "";
  row.same_tier_prev = false;
  row.weight = 1;
  if (list[0] === row && list[1]?.same_tier_prev) {
    list[1].same_tier_prev = false;
  }
  recomputePriorities(list);
}

function executeRemoveUpstreamRow(idx) {
  const list = form.value.upstreams || [];
  if (list.length <= 1 || idx < 0 || idx >= list.length) return;
  list.splice(idx, 1);
  recomputePriorities(list);
  const nextFocus = list[Math.min(idx, list.length - 1)];
  selectedHopKey.value = nextFocus ? nextFocus._key : "";
}

function requestRemoveUpstreamRow(idx) {
  const list = form.value.upstreams || [];
  if (list.length <= 1 || idx < 0 || idx >= list.length) return;
  const row = list[idx];
  if (!row.pool_id) {
    executeRemoveUpstreamRow(idx);
    return;
  }
  confirmDialog.value = {
    open: true,
    kind: "remove_ups",
    rowIdx: idx,
    title: t("channelModal.confirmRemoveUpsTitle"),
    body: t("channelModal.confirmRemoveUpsBody", {
      tier: `#${row.priority}`,
      name: rowDisplayName(row),
    }),
    okText: t("channelModal.confirmRemoveUpsOk"),
  };
}

function toggleSameTierPrev(idx) {
  const list = form.value.upstreams || [];
  if (idx <= 0 || idx >= list.length) return;
  list[idx].same_tier_prev = !list[idx].same_tier_prev;
  recomputePriorities(list);
}

function clearInlineFlipTransforms() {
  if (flipCleanupTimer) {
    clearTimeout(flipCleanupTimer);
    flipCleanupTimer = null;
  }
  const root = chainListRef.value;
  if (!root) return;
  for (const el of root.querySelectorAll(".wb-hop-item")) {
    el.style.transition = "";
    el.style.transform = "";
  }
}

async function moveUpstreamRow(idx, delta) {
  if (dragState.value.active) return;
  const arr = form.value.upstreams;
  if (!Array.isArray(arr)) return;
  const target = idx + delta;
  if (target < 0 || target >= arr.length) return;

  const root = chainListRef.value;
  const prevTops = new Map();
  if (root) {
    for (const el of root.querySelectorAll(".wb-hop-item")) {
      const k = el.getAttribute("data-ups-key");
      if (k) prevTops.set(k, el.getBoundingClientRect().top);
    }
  }

  const moved = arr[idx];
  arr.splice(idx, 1);
  arr.splice(target, 0, moved);
  recomputePriorities(arr);

  await nextTick();
  if (!root || !prevTops.size) return;

  const token = ++flipAnimToken;
  if (flipCleanupTimer) {
    clearTimeout(flipCleanupTimer);
    flipCleanupTimer = null;
  }

  const animatedEls = [];
  for (const el of root.querySelectorAll(".wb-hop-item")) {
    const k = el.getAttribute("data-ups-key");
    if (!k || !prevTops.has(k)) continue;
    const dy = prevTops.get(k) - el.getBoundingClientRect().top;
    if (Math.abs(dy) > 0.5) {
      el.style.transition = "none";
      el.style.transform = `translate3d(0, ${dy}px, 0)`;
      animatedEls.push(el);
    } else {
      el.style.transition = "";
      el.style.transform = "";
    }
  }

  if (!animatedEls.length) return;
  void root.offsetHeight;

  // Critically-damped spring curve matching Framer Motion Reorder
  for (const el of animatedEls) {
    el.style.transition = "transform 230ms cubic-bezier(0.22, 1, 0.36, 1)";
    el.style.transform = "translate3d(0, 0, 0)";
  }

  flipCleanupTimer = setTimeout(() => {
    if (flipAnimToken !== token) return;
    clearInlineFlipTransforms();
  }, 245);
}

function onDragKeyDown(e, idx) {
  if (e.key === "ArrowUp") {
    e.preventDefault();
    moveUpstreamRow(idx, -1);
  } else if (e.key === "ArrowDown") {
    e.preventDefault();
    moveUpstreamRow(idx, 1);
  }
}

function stopActiveDrag() {
  if (cleanupDragListeners) {
    cleanupDragListeners();
    cleanupDragListeners = null;
  }
  if (settleTimer) {
    clearTimeout(settleTimer);
    settleTimer = null;
  }
  dragState.value = {
    active: false,
    settling: false,
    fromIdx: -1,
    overIdx: -1,
    dy: 0,
    stepPx: 0,
  };
}

function onDragHandlePointerDown(e, startIdx) {
  if (e.button !== 0 && e.pointerType === "mouse") return;
  const arr = form.value.upstreams || [];
  if (arr.length <= 1 || startIdx < 0 || startIdx >= arr.length) return;
  e.preventDefault();
  e.stopPropagation();
  stopActiveDrag();
  clearInlineFlipTransforms();

  selectedHopKey.value = arr[startIdx]._key;

  const root = chainListRef.value;
  if (!root) return;
  void root.offsetHeight;

  const cards = Array.from(root.querySelectorAll(".wb-hop-item"));
  if (cards.length !== arr.length || !cards[startIdx]) return;

  const rects = cards.map((el) => el.getBoundingClientRect());
  const gap = rects.length >= 2
    ? Math.max(0, rects[1].top - (rects[0].top + rects[0].height))
    : 6;
  const stepPx = rects[startIdx].height + gap;
  const minDy = (0 - startIdx) * stepPx - 6;
  const maxDy = (rects.length - 1 - startIdx) * stepPx + 6;
  const startY = e.clientY;
  const maxIdx = rects.length - 1;

  dragState.value = {
    active: true,
    settling: false,
    fromIdx: startIdx,
    overIdx: startIdx,
    dy: 0,
    stepPx,
  };

  // Symmetrical hysteresis slot collision (matches Framer Motion Reorder bi-directional feel)
  const onMove = (ev) => {
    if (!dragState.value.active || dragState.value.settling) return;
    const clampedDy = Math.max(minDy, Math.min(maxDy, ev.clientY - startY));
    const rawSlotFloat = startIdx + clampedDy / stepPx;
    let curOver = dragState.value.overIdx;
    while (curOver < maxIdx && rawSlotFloat > curOver + 0.56) {
      curOver += 1;
    }
    while (curOver > 0 && rawSlotFloat < curOver - 0.56) {
      curOver -= 1;
    }
    dragState.value.dy = clampedDy;
    dragState.value.overIdx = curOver;
  };

  const onEnd = () => {
    if (!dragState.value.active || dragState.value.settling) return;
    if (cleanupDragListeners) {
      cleanupDragListeners();
      cleanupDragListeners = null;
    }
    const { fromIdx, overIdx } = dragState.value;
    const targetDy = (overIdx - fromIdx) * dragState.value.stepPx;
    dragState.value.settling = true;
    dragState.value.dy = targetDy;

    settleTimer = setTimeout(() => {
      settleTimer = null;
      const list = form.value.upstreams;
      if (
        Array.isArray(list)
        && fromIdx >= 0
        && overIdx >= 0
        && fromIdx !== overIdx
        && fromIdx < list.length
        && overIdx < list.length
      ) {
        const [moved] = list.splice(fromIdx, 1);
        list.splice(overIdx, 0, moved);
        recomputePriorities(list);
      }
      stopActiveDrag();
    }, 170);
  };

  window.addEventListener("pointermove", onMove);
  window.addEventListener("pointerup", onEnd);
  window.addEventListener("pointercancel", onEnd);
  cleanupDragListeners = () => {
    window.removeEventListener("pointermove", onMove);
    window.removeEventListener("pointerup", onEnd);
    window.removeEventListener("pointercancel", onEnd);
  };
}

function getRowDragStyle(rIdx) {
  const st = dragState.value;
  if (!st.active) return null;
  if (rIdx === st.fromIdx) {
    return {
      transform: st.settling
        ? `translate3d(0, ${st.dy}px, 0) scale(1)`
        : `translate3d(0, ${st.dy}px, 0) scale(1.012)`,
      transition: st.settling
        ? "transform 170ms cubic-bezier(0.22, 1, 0.36, 1), box-shadow 170ms ease"
        : "box-shadow 150ms ease, border-color 150ms ease",
      zIndex: 25,
    };
  }
  let shift = 0;
  if (st.fromIdx < st.overIdx && rIdx > st.fromIdx && rIdx <= st.overIdx) {
    shift = -st.stepPx;
  } else if (st.fromIdx > st.overIdx && rIdx >= st.overIdx && rIdx < st.fromIdx) {
    shift = st.stepPx;
  }
  return {
    transform: shift ? `translate3d(0, ${shift}px, 0)` : "translate3d(0, 0, 0)",
    transition: "transform 220ms cubic-bezier(0.22, 1, 0.36, 1)",
  };
}

const dragPreviewPriorities = computed(() => {
  const st = dragState.value;
  const list = form.value.upstreams || [];
  if (!st.active || st.fromIdx < 0 || st.overIdx < 0 || st.fromIdx >= list.length || st.overIdx >= list.length) {
    return null;
  }
  const order = list.slice();
  const [moved] = order.splice(st.fromIdx, 1);
  order.splice(st.overIdx, 0, moved);
  const priByKey = new Map();
  let cur = 1;
  for (let i = 0; i < order.length; i++) {
    const item = order[i];
    if (!item) continue;
    if (i === 0) {
      cur = 1;
    } else if (!item.same_tier_prev) {
      cur = Math.min(99, cur + 1);
    }
    priByKey.set(item._key, cur);
  }
  return priByKey;
});

function displayHopBadgeNum(row) {
  const map = dragPreviewPriorities.value;
  if (map && row && map.has(row._key)) return map.get(row._key);
  return row.priority;
}

onBeforeUnmount(() => {
  stopActiveDrag();
  clearInlineFlipTransforms();
});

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

const allTierStatsMap = computed(() => {
  const map = new Map();
  for (const row of form.value.upstreams || []) {
    if (!row) continue;
    const p = clampPriority(row.priority);
    if (!map.has(p)) map.set(p, []);
    map.get(p).push(row);
  }
  return map;
});

const isFirstHopLinkedNext = computed(() => {
  const list = form.value.upstreams || [];
  return list.length >= 2 && Boolean(list[1]?.same_tier_prev);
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

function tierRowCount(priority) {
  return (allTierStatsMap.value.get(clampPriority(priority)) || []).length;
}

function sameTierRatioBadge(priority) {
  const activeRows = sameTierRows(priority);
  const rows = activeRows.length >= 2 ? activeRows : (allTierStatsMap.value.get(clampPriority(priority)) || []);
  if (rows.length < 2) return "";
  return rows.map((r) => String(clampPoolWeight(r.weight))).join(":");
}

function normalizeRowIdentityTarget(row) {
  if (!row || !row.pool_id) return "";
  const p = resolvePoolById(row.pool_id);
  const orig = normalizeOriginKey(p.relayOrigin || p.origin);
  return orig ? `orig:${orig}` : `pool:${row.pool_id}`;
}

function isReturnFallbackRow(rIdx) {
  const list = form.value.upstreams || [];
  const cur = list[rIdx];
  if (!cur || !cur.enabled) return false;
  const curKey = normalizeRowIdentityTarget(cur);
  if (!curKey) return false;
  const curPri = clampPriority(cur.priority);
  for (let i = 0; i < rIdx; i++) {
    const prev = list[i];
    if (!prev || !prev.enabled) continue;
    if (clampPriority(prev.priority) < curPri && normalizeRowIdentityTarget(prev) === curKey) {
      return true;
    }
  }
  return false;
}

function rowCbSummaryText(row) {
  const th = Number(row.circuit_breaker_threshold || 0) >= 1
    ? Math.min(50, Math.floor(Number(row.circuit_breaker_threshold)))
    : 5;
  const cdSec = Number(row.circuit_breaker_cooldown_sec || 0) >= 15
    ? Math.min(86400, Math.floor(Number(row.circuit_breaker_cooldown_sec)))
    : 300;
  const cdStr = cdSec >= 3600 && cdSec % 3600 === 0
    ? `${cdSec / 3600}h`
    : (cdSec >= 60 && cdSec % 60 === 0 ? `${cdSec / 60}m` : `${cdSec}s`);
  return `${th}x/${cdStr}`;
}

function validModelPoliciesCount(row) {
  if (!row || !Array.isArray(row.model_policies)) return 0;
  return row.model_policies.filter((mp) => {
    const m = String(mp?.model || "").trim();
    if (!m) return false;
    const hasCap = String(mp?.max_inflight ?? "").trim() !== "";
    const hasTo = clampHopTimeout(mp?.timeout_sec) > 0;
    const hasCb = mp?.cb_mode === "on" || mp?.cb_mode === "off";
    const hasTh = Number(mp?.threshold) >= 1;
    const hasCd = Number(mp?.cooldown_sec) >= 15;
    return hasCap || hasTo || hasCb || hasTh || hasCd;
  }).length;
}

function rowCompactSubText(row, rIdx) {
  if (!row) return "";
  if (!row.enabled) return t("channelModal.wbPausedTag");
  const parts = [];
  const p = resolvePoolById(row.pool_id);
  const tag = poolProviderTag(p);
  if (tag) parts.push(tag);

  const cap = clampInflight(row.max_inflight);
  if (cap > 0) parts.push(`${t("channelModal.upsCapShort")} ${cap}`);

  const toSec = clampHopTimeout(row.timeout_sec);
  if (toSec > 0) parts.push(`${toSec}s`);

  if (row.circuit_breaker_enabled) {
    parts.push(`${t("routes.cbShortTag")} ${rowCbSummaryText(row)}`);
  }

  const mpCnt = validModelPoliciesCount(row);
  if (mpCnt > 0) {
    parts.push(t("channelModal.hopModelRuleBadge", { n: mpCnt }));
  }

  if (row.models_str && row.models_str.trim()) {
    parts.push(t("channelModal.modelsFilterBadge", { models: row.models_str.trim() }));
  }

  if (tierRowCount(row.priority) >= 2) {
    parts.push(`${t("channelModal.upsWeightShort")} ${clampPoolWeight(row.weight)}`);
  }

  if (isReturnFallbackRow(rIdx)) {
    parts.push(t("channelModal.returnFallbackBadge"));
  }

  if (!parts.length) {
    parts.push(t("channelModal.wbDefaultPolicyHint"));
  }
  return parts.join(" / ");
}

function rowHasCustomPolicy(row) {
  if (!row) return false;
  const list = form.value.upstreams || [];
  return (
    clampInflight(row.max_inflight) > 0
    || clampHopTimeout(row.timeout_sec) > 0
    || row.circuit_breaker_enabled
    || validModelPoliciesCount(row) > 0
    || Boolean(String(row.models_str || "").trim())
    || row.same_tier_prev
    || clampPoolWeight(row.weight) !== 1
    || (list[0] === row && isFirstHopLinkedNext.value)
  );
}

const routeAdvFilledCount = computed(() =>
  [
    Boolean(form.value.protoMode === "gemini_dual" && form.value.size_intercept_enabled),
    Number(form.value.fallback_retries || 0) >= 1,
    Boolean(form.value.fallback_group?.trim()),
    Boolean(form.value.oss_origin?.trim()),
    Boolean(form.value.direct_fallback_models_str?.trim()),
  ].filter(Boolean).length
);

const retryCountOptions = computed(() => [
  { value: 0, label: t("channelModal.retryFollowRule") },
  { value: 1, label: t("common.times", { n: 1 }) },
  { value: 2, label: t("common.times", { n: 2 }) },
  { value: 3, label: t("common.times", { n: 3 }) },
  { value: 4, label: t("common.times", { n: 4 }) },
]);

const cbCooldownPresets = [
  { val: 60, lbl: "1m" },
  { val: 300, lbl: "5m" },
  { val: 900, lbl: "15m" },
  { val: 1800, lbl: "30m" },
];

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
  const rid = String(ch?.rule || "").trim();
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

const allRules = computed(() =>
  Array.isArray(store.settings.data?.availableRules) ? store.settings.data.availableRules : []
);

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

const selectedRuleObj = computed(() =>
  allRules.value.find((r) => r.id === form.value.rule) || null
);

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

function poolProviderTag(p) {
  if (!p) return "";
  if (p.provider === "new-api") return "New-API";
  if (p.provider === "sub2api") return "Sub2API";
  if (p.provider === "relay-only") return "Relay";
  if (p.provider === "pool") return t("channelModal.poolTag");
  return "";
}

function poolModelMapCount(p) {
  if (!p || !p.modelMap || typeof p.modelMap !== "object") return 0;
  return Object.keys(p.modelMap).length;
}

const targetSelectOptions = computed(() =>
  availablePools.value.map((p) => {
    const tag = poolProviderTag(p);
    const mmCnt = poolModelMapCount(p);
    const badges = [];
    if (tag) {
      badges.push({
        text: tag,
        tone: p.provider === "sub2api" ? "purple" : (p.provider === "new-api" ? "info" : "muted"),
      });
    }
    if (Number(p.maxInflight || 0) > 0) {
      badges.push({ text: t("channelModal.poolCapMeta", { n: Number(p.maxInflight) }), tone: "muted" });
    }
    if (mmCnt > 0) {
      badges.push({ text: t("channelModal.mapBadgeShort", { n: mmCnt }), tone: "ok" });
    }
    return {
      value: p.id,
      label: p.name || p.id,
      dot: p.enabled === false ? "var(--st-text-3)" : "var(--st-ok)",
      badges,
    };
  })
);

const addChannelOptions = computed(() => {
  const usedSet = new Set((form.value.upstreams || []).map((r) => r.pool_id).filter(Boolean));
  return availablePools.value.map((p) => {
    const tag = poolProviderTag(p);
    const badges = [];
    if (tag) {
      badges.push({
        text: tag,
        tone: p.provider === "sub2api" ? "purple" : (p.provider === "new-api" ? "info" : "muted"),
      });
    }
    if (usedSet.has(p.id)) {
      badges.push({ text: t("channelModal.wbAlreadyInChain"), tone: "muted" });
    }
    return {
      value: p.id,
      label: p.name || p.id,
      dot: p.enabled === false ? "var(--st-text-3)" : "var(--st-ok)",
      badges,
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
    if (!open) {
      stopActiveDrag();
      clearInlineFlipTransforms();
      confirmDialog.value.open = false;
      pendingNewPoolMode.value = "";
      addPickerVal.value = "";
      return;
    }
    const wasOpen = Boolean(prev && prev[0]);
    saving.value = false;
    confirmDialog.value.open = false;
    addPickerVal.value = "";
    if (ch && idx >= 0) {
      isEdit.value = true;
      editIdx.value = idx;
      const pMode = inferChannelProtoMode(ch);
      const k = kindForProtoMode(pMode);
      const dfm = Array.isArray(ch.direct_fallback_models) ? ch.direct_fallback_models.join(", ") : "";
      form.value = {
        id: ch.id || "",
        label: ch.label || "",
        prefix: ch.prefix || "/openai",
        protoMode: pMode,
        kind: k,
        rule: String(ch.rule || "").trim() || defaultRuleForProtoMode(pMode),
        upstreams: hydrateUpstreamsFromRoute(ch),
        size_intercept_enabled: Boolean(ch.size_intercept_enabled),
        fallback_retries: Number.isInteger(ch.fallback_retries) && ch.fallback_retries >= 1 ? ch.fallback_retries : 0,
        fallback_group: ch.fallback_group || "",
        folder: ch.folder || defaultFolderForProtoMode(pMode),
        oss_origin: ch.oss_origin || "",
        direct_fallback_models_str: dfm,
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
        upstreams: [makeUpstreamRow({ priority: 1 }, 1, false)],
        size_intercept_enabled: false,
        fallback_retries: 0,
        fallback_group: "",
        folder: "oai",
        oss_origin: "",
        direct_fallback_models_str: "",
      };
    }
    ensureValidSelection();
    if (!wasOpen) {
      showRouteAdv.value = false;
      selectedHopKey.value = form.value.upstreams[0]?._key || "";
    }
    formBaseline.value = JSON.stringify(form.value);
  },
  { immediate: true }
);

const isDirty = computed(() => {
  if (!formBaseline.value) return false;
  return JSON.stringify(form.value) !== formBaseline.value;
});

const hasNonEmptyNewDraft = computed(() => {
  const f = form.value;
  if (!f) return false;
  if (String(f.label || "").trim()) return true;
  if (Array.isArray(f.upstreams) && f.upstreams.length > 1) return true;
  return false;
});

const hasUnsavedChanges = computed(() => (isEdit.value ? isDirty.value : hasNonEmptyNewDraft.value));

watch(
  () => [store.modals.channelEditor, hasUnsavedChanges.value],
  ([open, dirty]) => {
    store.modalDirty.channelEditor = Boolean(open && dirty);
  },
  { immediate: true }
);

const gatewayOrigin = typeof window !== "undefined" && window.location?.origin
  ? window.location.origin
  : "http://127.0.0.1:18787";

const fullEndpointUrl = computed(() => {
  let pfx = String(form.value.prefix || "/openai").trim();
  if (!pfx.startsWith("/")) pfx = "/" + pfx;
  return `${gatewayOrigin}${pfx}`;
});

async function copyRouteEndpoint() {
  const url = fullEndpointUrl.value;
  try {
    await navigator.clipboard.writeText(url);
    toast(t("channelModal.copiedEndpointToast", { url }), "ok");
  } catch {
    toast(url, "info");
  }
}

function onBackdropClick() {
  if (confirmDialog.value.open) {
    confirmDialog.value.open = false;
    return;
  }
  if (hasUnsavedChanges.value) {
    toast(t("common.unsavedBackdropHint"), "warn");
    return;
  }
  store.modals.channelEditor = false;
}

async function submit() {
  recomputePriorities(form.value.upstreams);
  const label = form.value.label.trim();
  let prefix = form.value.prefix.trim();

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

  const builtUpstreams = (form.value.upstreams || [])
    .map((row, idx) => {
      const poolId = String(row.pool_id || "").trim();
      const models = String(row.models_str || "").split(/[,;\n，；]+/).map((s) => s.trim()).filter(Boolean);
      const hopTo = clampHopTimeout(row.timeout_sec);
      const builtModelPolicies = (row.model_policies || [])
        .map((mp) => {
          const m = String(mp?.model || "").trim();
          if (!m) return null;
          const out = { model: m };
          const rawCap = String(mp?.max_inflight ?? "").trim();
          if (rawCap !== "" && Number.isFinite(Number(rawCap)) && Number(rawCap) >= 0) {
            out.max_inflight = Math.min(2000, Math.floor(Number(rawCap)));
          }
          const mpTo = clampHopTimeout(mp?.timeout_sec);
          if (mpTo > 0) {
            out.timeout_sec = mpTo;
          }
          if (mp?.cb_mode === "on") out.circuit_breaker_enabled = true;
          else if (mp?.cb_mode === "off") out.circuit_breaker_enabled = false;
          if (mp?.cb_mode !== "off") {
            const rawTh = String(mp?.threshold ?? "").trim();
            if (rawTh !== "" && Number.isFinite(Number(rawTh)) && Number(rawTh) >= 1) {
              out.circuit_breaker_threshold = Math.min(50, Math.max(1, Math.floor(Number(rawTh))));
            }
            const rawCd = String(mp?.cooldown_sec ?? "").trim();
            if (rawCd !== "" && Number.isFinite(Number(rawCd)) && Number(rawCd) >= 1) {
              out.circuit_breaker_cooldown_sec = Math.min(86400, Math.max(15, Math.floor(Number(rawCd))));
            }
          }
          if (
            out.max_inflight === undefined
            && out.timeout_sec === undefined
            && out.circuit_breaker_enabled === undefined
            && out.circuit_breaker_threshold === undefined
            && out.circuit_breaker_cooldown_sec === undefined
          ) {
            return null;
          }
          return out;
        })
        .filter(Boolean);

      return {
        id: row.id && row.id.trim() ? row.id.trim() : `u_${idx + 1}`,
        priority: clampPriority(row.priority),
        weight: clampPoolWeight(row.weight),
        pool_id: poolId,
        origin: "",
        api_key: "",
        has_api_key: false,
        label: "",
        max_inflight: clampInflight(row.max_inflight),
        timeout_sec: hopTo > 0 ? hopTo : null,
        circuit_breaker_enabled: Boolean(row.circuit_breaker_enabled),
        circuit_breaker_threshold: row.circuit_breaker_enabled
          ? (Number(row.circuit_breaker_threshold || 0) >= 1 ? Math.min(50, Math.floor(Number(row.circuit_breaker_threshold))) : 5)
          : 0,
        circuit_breaker_cooldown_sec: row.circuit_breaker_enabled
          ? (Number(row.circuit_breaker_cooldown_sec || 0) >= 15 ? Math.min(86400, Math.floor(Number(row.circuit_breaker_cooldown_sec))) : 300)
          : 0,
        circuit_breaker_status: [],
        model_policies: builtModelPolicies,
        models,
        model_map: {},
        retry_status: [],
        abort_status: [],
        retry_keywords: [],
        abort_keywords: [],
        self_pool_semantics: true,
        enabled: row.enabled !== false,
      };
    })
    .filter((u) => u.pool_id.length > 0);

  if (builtUpstreams.length === 0) {
    toast(t("channelModal.errUpstreamsRequired"), "warn");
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
  delete baseObj.timeout_sec;
  delete baseObj.circuit_breaker_threshold;
  delete baseObj.circuit_breaker_cooldown_sec;
  delete baseObj.circuit_breaker_status;
  delete baseObj.model_resilience;

  const directModels = form.value.direct_fallback_models_str
    .split(",")
    .map((s) => s.trim())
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
    enable_fallback: hasMultiUpstreams,
    size_intercept_enabled: Boolean(form.value.protoMode === "gemini_dual" && form.value.size_intercept_enabled && hasMultiUpstreams),
    fallback_retries: hasMultiUpstreams && form.value.fallback_retries >= 1 ? form.value.fallback_retries : null,
    dual_protocol: form.value.protoMode === "gemini_dual",
    fallback_group: form.value.fallback_group.trim(),
    folder: form.value.folder.trim() || "img",
    oss_origin: form.value.oss_origin.trim(),
    direct_fallback_models: directModels,
    model_map: {},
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

function requestDeleteRoute() {
  if (!isEdit.value) return;
  const list = Array.isArray(store.settings.draftRoutes) ? store.settings.draftRoutes : [];
  if (list.length <= 1) {
    toast(t("channelModal.errKeepOneRoute"), "warn");
    return;
  }
  const routeName = form.value.label.trim() || form.value.prefix.trim();
  const pfx = form.value.prefix.trim() || "/";
  confirmDialog.value = {
    open: true,
    kind: "delete_route",
    rowIdx: -1,
    title: t("channelModal.confirmDeleteRouteTitle"),
    body: t("channelModal.confirmDeleteRouteBody", { name: routeName, prefix: pfx }),
    okText: t("channelModal.confirmDeleteRouteOk"),
  };
}

async function confirmDialogProceed() {
  const kind = confirmDialog.value.kind;
  const rowIdx = confirmDialog.value.rowIdx;
  confirmDialog.value.open = false;

  if (kind === "remove_ups") {
    executeRemoveUpstreamRow(rowIdx);
    return;
  }

  if (kind === "delete_route") {
    const list = Array.isArray(store.settings.draftRoutes) ? store.settings.draftRoutes : [];
    if (list.length <= 1) {
      toast(t("channelModal.errKeepOneRoute"), "warn");
      return;
    }
    saving.value = true;
    const nextList = list.filter((_, i) => i !== editIdx.value);
    const ok = await postSettingsSection({ section: "routes", routes: nextList }, t("channelModal.deletedToast"));
    saving.value = false;
    if (ok) {
      store.modals.channelEditor = false;
    }
  }
}
</script>

<template>
  <div class="ka-backdrop modal-top" :class="{ open: store.modals.channelEditor }" @click.self="onBackdropClick">
    <section class="ka-modal editor-wide" role="dialog" aria-modal="true" :aria-label="t('channelModal.ariaLabel')">
      <header class="ka-modal-head">
        <div class="ka-modal-head-left">
          <strong class="ka-modal-title">{{ isEdit ? t("channelModal.titleEdit") : t("channelModal.titleAdd") }}</strong>
          <button
            type="button"
            class="route-ep-copy mono"
            :title="t('channelModal.copyEndpointTip')"
            @click="copyRouteEndpoint"
          >
            <span class="route-ep-copy-txt">{{ fullEndpointUrl }}</span>
            <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <rect x="9" y="9" width="13" height="13" rx="2" ry="2" />
              <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
            </svg>
          </button>
          <span v-if="isEdit && isDirty" class="ka-badge warn" style="height:20px;padding:0 8px;font-size:10.5px">
            <span class="tag-dot"></span>{{ t("common.unsavedChanges") }}
          </span>
        </div>
        <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="store.modals.channelEditor = false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
        </button>
      </header>

      <template v-if="store.modals.channelEditor">
        <div class="ka-modal-body-scroll">
          <div class="cfg-pane">
            <!-- Single-Row Compact Route Identity Bar -->
            <div class="wb-top-grid">
              <div class="ka-field">
                <div class="ka-field-head">
                  <label>{{ t("channelModal.nameLabel") }}</label>
                </div>
                <input v-model="form.label" class="ka-input" type="text" :placeholder="t('channelModal.namePh')" />
              </div>

              <div class="ka-field">
                <div class="ka-field-head">
                  <label>{{ t("channelModal.prefixLabel") }}</label>
                </div>
                <input v-model="form.prefix" class="ka-input mono" type="text" placeholder="/openai-main" />
              </div>

              <div class="ka-field">
                <div class="ka-field-head">
                  <label>{{ t("channelModal.protocolLabel") }}</label>
                </div>
                <CustomSelect :modelValue="form.protoMode" :options="protocolOptions" @update:modelValue="onProtocolChange" />
              </div>

              <div class="ka-field" :title="selectedRuleDesc">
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
            </div>

            <!-- 2-Column Master-Detail Workbench: Left Pure kl-api Sortable Chain | Right Focused Hop Policy -->
            <div class="wb-split">
              <!-- LEFT PANE: Pure Flat Reorder List (No Inner Dropdowns, No Toggle Clutter) -->
              <div class="wb-left-pane">
                <div class="wb-pane-head">
                  <div class="wb-pane-title">
                    <strong>{{ t("channelModal.wbChainTitle") }}</strong>
                    <span class="wb-cnt-tag mono">{{ t("channelModal.wbChainCount", { n: form.upstreams.length }) }}</span>
                  </div>
                  <button type="button" class="ka-btn xs" @click="openQuickCreatePool('append')">
                    {{ t("channelModal.quickNewPoolBtn") }}
                  </button>
                </div>

                <!-- kl-api Style Add-Channel Combobox -->
                <div class="wb-add-picker">
                  <CustomSelect
                    :modelValue="addPickerVal"
                    :options="addChannelOptions"
                    :placeholder="t('channelModal.wbAddChannelPh')"
                    @update:modelValue="onPickAddChannel"
                  />
                </div>

                <!-- Pure Flat Sortable Hop Items -->
                <div ref="chainListRef" class="ups-sort-list" :class="{ 'is-reordering': dragState.active }">
                  <div
                    v-for="(row, rIdx) in form.upstreams"
                    :key="row._key"
                    :data-ups-key="row._key"
                    class="wb-hop-item"
                    :class="{
                      'is-selected': selectedHop && selectedHop._key === row._key,
                      'is-off': !row.enabled,
                      'is-dragging': dragState.active && dragState.fromIdx === rIdx,
                      'is-same-tier': rIdx > 0 && row.same_tier_prev,
                    }"
                    :style="getRowDragStyle(rIdx)"
                    @click="selectedHopKey = row._key"
                  >
                    <button
                      type="button"
                      class="ups-drag-btn"
                      :disabled="form.upstreams.length <= 1"
                      :title="t('channelModal.dragToReorderTip')"
                      @pointerdown="onDragHandlePointerDown($event, rIdx)"
                      @keydown="onDragKeyDown($event, rIdx)"
                      @click.stop
                    >
                      <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                        <circle cx="9" cy="6" r="1.6" /><circle cx="15" cy="6" r="1.6" />
                        <circle cx="9" cy="12" r="1.6" /><circle cx="15" cy="12" r="1.6" />
                        <circle cx="9" cy="18" r="1.6" /><circle cx="15" cy="18" r="1.6" />
                      </svg>
                    </button>

                    <span
                      class="wb-hop-num mono"
                      :class="{ 'is-off': !row.enabled }"
                    >
                      {{ displayHopBadgeNum(row, rIdx) }}
                    </span>

                    <div class="wb-hop-body">
                      <div class="wb-hop-title-row">
                        <span class="wb-hop-name" :title="rowDisplayName(row)">
                          {{ rowDisplayName(row) || t("channelModal.selectOnePoolPh") }}
                        </span>
                      </div>
                      <div class="wb-hop-sub mono" :class="{ 'is-active-pol': row.enabled && rowHasCustomPolicy(row) }">
                        {{ rowCompactSubText(row, rIdx) }}
                      </div>
                    </div>

                    <div class="wb-hop-acts" @click.stop>
                      <button
                        type="button"
                        class="ups-icon-act"
                        :disabled="rIdx === 0 || dragState.active"
                        :title="t('common.moveUp')"
                        @click="moveUpstreamRow(rIdx, -1)"
                      >
                        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                          <path d="m18 15-6-6-6 6" />
                        </svg>
                      </button>
                      <button
                        type="button"
                        class="ups-icon-act"
                        :disabled="rIdx === form.upstreams.length - 1 || dragState.active"
                        :title="t('common.moveDown')"
                        @click="moveUpstreamRow(rIdx, 1)"
                      >
                        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                          <path d="m6 9 6 6 6-6" />
                        </svg>
                      </button>
                      <button
                        type="button"
                        class="ups-icon-act is-danger"
                        :disabled="form.upstreams.length <= 1"
                        :title="t('common.remove')"
                        @click="requestRemoveUpstreamRow(rIdx)"
                      >
                        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                          <path d="M18 6 6 18" /><path d="m6 6 12 12" />
                        </svg>
                      </button>
                    </div>
                  </div>
                </div>

                <div class="wb-left-hint">{{ t("channelModal.upstreamsTableSub") }}</div>
              </div>

              <!-- RIGHT PANE: Focused Hop Policy Editor (Flat Sections, Zero Nested Boxes) -->
              <div v-if="selectedHop" class="wb-right-pane">
                <div class="wb-detail-head">
                  <div class="wb-detail-head-left">
                    <span
                      class="wb-hop-num is-active mono"
                      :class="{ 'is-off': !selectedHop.enabled }"
                    >
                      {{ selectedHop.priority }}
                    </span>
                    <strong>{{ t("channelModal.wbRightTitle", { tier: selectedHop.priority }) }}</strong>
                  </div>

                  <div class="wb-detail-head-right">
                    <button
                      v-if="rowHasCustomPolicy(selectedHop)"
                      type="button"
                      class="ka-btn xs"
                      @click="resetHopPolicies(selectedHop)"
                    >
                      {{ t("channelModal.wbResetHopBtn") }}
                    </button>
                    <label class="wb-inline-toggle">
                      <span>{{ t("channelModal.wbHopEnabledLabel") }}</span>
                      <input v-model="selectedHop.enabled" type="checkbox" class="ka-toggle" />
                    </label>
                  </div>
                </div>

                <!-- Bound Channel Selector (Clean In-Place Swap Without Cluttering Left List) -->
                <div class="wb-sec">
                  <div class="ka-field">
                    <div class="ka-field-head">
                      <label>{{ t("channelModal.wbSwapChannelLabel") }}</label>
                    </div>
                    <CustomSelect
                      v-model="selectedHop.pool_id"
                      :options="targetSelectOptions"
                      :placeholder="t('channelModal.selectOnePoolPh')"
                    />
                  </div>
                </div>

                <!-- Section 1: Hop Concurrency, Timeout, Model Allowlist & Same-Tier Peer -->
                <div class="wb-sec">
                  <div class="wb-3col">
                    <div class="ka-field">
                      <label>{{ t("channelModal.hopCapField") }}</label>
                      <input
                        v-model="selectedHop.max_inflight"
                        class="ka-input mono"
                        type="number"
                        min="0"
                        max="2000"
                        :placeholder="t('channelModal.hopCapPh')"
                        @blur="selectedHop.max_inflight = clampInflight(selectedHop.max_inflight) > 0 ? String(clampInflight(selectedHop.max_inflight)) : ''"
                      />
                    </div>
                    <div class="ka-field">
                      <label>{{ t("channelModal.hopTimeoutField") }}</label>
                      <input
                        v-model="selectedHop.timeout_sec"
                        class="ka-input mono"
                        type="number"
                        min="0"
                        max="1800"
                        :placeholder="t('channelModal.hopTimeoutPh')"
                        @blur="normalizeHopTimeoutInput(selectedHop)"
                      />
                    </div>
                    <div class="ka-field">
                      <label>{{ t("channelModal.hopModelsShortLabel") }}</label>
                      <input
                        v-model="selectedHop.models_str"
                        class="ka-input mono"
                        type="text"
                        :placeholder="t('channelModal.stepModelsPh')"
                      />
                    </div>
                  </div>

                  <div v-if="form.upstreams.length >= 2" class="wb-peer-row">
                    <button
                      v-if="selectedHopIdx > 0"
                      type="button"
                      class="choice-chip is-compact"
                      :class="{ 'is-on': selectedHop.same_tier_prev }"
                      :title="t('channelModal.sameAsPrevTip')"
                      @click="toggleSameTierPrev(selectedHopIdx)"
                    >
                      <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                      <span>{{ t("channelModal.sameAsPrevToggle") }}</span>
                    </button>
                    <button
                      v-else
                      type="button"
                      class="choice-chip is-compact"
                      :class="{ 'is-on': isFirstHopLinkedNext }"
                      :title="t('channelModal.sameAsNextTip')"
                      @click="toggleSameTierPrev(1)"
                    >
                      <span class="choice-check"><svg width="9" height="9" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg></span>
                      <span>{{ t("channelModal.sameAsNextToggle") }}</span>
                    </button>

                    <label v-if="tierRowCount(selectedHop.priority) >= 2" class="ups-inline-num">
                      <span>{{ t("channelModal.upsWeightShort") }}</span>
                      <input
                        v-model.number="selectedHop.weight"
                        type="number"
                        min="1"
                        max="100"
                        class="ups-mini-input mono"
                        @blur="selectedHop.weight = clampPoolWeight(selectedHop.weight)"
                      />
                      <span class="mono">({{ sameTierRatioBadge(selectedHop.priority) }})</span>
                    </label>
                  </div>
                </div>

                <!-- Section 2: Independent Circuit Breaker -->
                <div class="wb-sec">
                  <label class="wb-sec-head is-clickable" :title="t('channelModal.upsCbTip')">
                    <div class="wb-sec-title">
                      <strong>{{ t("channelModal.hopCbField") }}</strong>
                    </div>
                    <input v-model="selectedHop.circuit_breaker_enabled" type="checkbox" class="ka-toggle" />
                  </label>

                  <div v-if="selectedHop.circuit_breaker_enabled" class="wb-cb-controls">
                    <label class="ups-inline-num">
                      <span>{{ t("channelModal.hopCbThreshShort") }}</span>
                      <input
                        v-model.number="selectedHop.circuit_breaker_threshold"
                        type="number"
                        min="1"
                        max="50"
                        class="ups-mini-input mono"
                      />
                      <span>×</span>
                    </label>
                    <label class="ups-inline-num">
                      <span>{{ t("channelModal.hopCbCoolShort") }}</span>
                      <input
                        v-model.number="selectedHop.circuit_breaker_cooldown_sec"
                        type="number"
                        min="15"
                        max="86400"
                        class="ups-mini-input is-wide mono"
                      />
                      <span class="mono">s</span>
                    </label>
                    <div class="ups-cd-presets">
                      <button
                        v-for="cd in cbCooldownPresets"
                        :key="cd.val"
                        type="button"
                        class="ups-cd-pill mono"
                        :class="{ 'is-on': Number(selectedHop.circuit_breaker_cooldown_sec) === cd.val }"
                        @click="selectedHop.circuit_breaker_cooldown_sec = cd.val"
                      >
                        {{ cd.lbl }}
                      </button>
                    </div>
                  </div>
                </div>

                <!-- Section 3: Per-Model Independent Concurrency & Timeout -->
                <div class="wb-sec">
                  <div class="wb-sec-head">
                    <div class="wb-sec-title">
                      <strong>{{ t("channelModal.hopModelPoliciesTitle") }}</strong>
                    </div>
                    <button type="button" class="ka-btn xs" @click="addRowModelPolicy(selectedHop)">
                      {{ t("channelModal.hopAddModelPolicyBtn") }}
                    </button>
                  </div>

                  <div v-if="selectedHop.model_policies && selectedHop.model_policies.length" class="ups-mp-table">
                    <div class="ups-mp-cols">
                      <span>{{ t("channelModal.hopMpColModel") }}</span>
                      <span class="is-center">{{ t("channelModal.hopMpColCap") }}</span>
                      <span class="is-center">{{ t("channelModal.hopMpColTimeout") }}</span>
                      <span class="is-center">{{ t("channelModal.hopMpColThresh") }}</span>
                      <span class="is-center">{{ t("channelModal.hopMpColCool") }}</span>
                      <span class="is-center">{{ t("channelModal.hopMpColCb") }}</span>
                      <span></span>
                    </div>
                    <div v-for="(mp, mpIdx) in selectedHop.model_policies" :key="mp._k" class="ups-mp-row">
                      <input
                        v-model="mp.model"
                        class="ka-input mono"
                        type="text"
                        placeholder="*banana-3* / gemini-3-pro*"
                      />
                      <input
                        v-model="mp.max_inflight"
                        class="ka-input is-num mono"
                        type="number"
                        min="0"
                        max="2000"
                        :placeholder="t('channelModal.mrInheritPh')"
                        @blur="normalizeMpCapInput(mp)"
                      />
                      <input
                        v-model="mp.timeout_sec"
                        class="ka-input is-num mono"
                        type="number"
                        min="0"
                        max="1800"
                        :placeholder="t('channelModal.mrInheritPh')"
                        @blur="normalizeMpTimeoutInput(mp)"
                      />
                      <input
                        v-model="mp.threshold"
                        class="ka-input is-num mono"
                        type="number"
                        min="1"
                        max="50"
                        :disabled="mp.cb_mode === 'off'"
                        :placeholder="t('channelModal.mrInheritPh')"
                        @blur="normalizeMpThreshInput(mp)"
                      />
                      <input
                        v-model="mp.cooldown_sec"
                        class="ka-input is-num mono"
                        type="number"
                        min="15"
                        max="86400"
                        :disabled="mp.cb_mode === 'off'"
                        :placeholder="t('channelModal.mrInheritPh')"
                        @blur="normalizeMpCoolInput(mp)"
                      />
                      <div class="ups-mp-cb-cell">
                        <CustomSelect v-model="mp.cb_mode" :options="mpCbModeOptions" :minWidth="74" />
                      </div>
                      <button
                        type="button"
                        class="ups-icon-act is-danger"
                        :title="t('common.remove')"
                        @click="removeRowModelPolicy(selectedHop, mpIdx)"
                      >
                        ×
                      </button>
                    </div>
                  </div>
                </div>
              </div>
            </div>

            <!-- Collapsible Bottom Route-Level Advanced Options -->
            <div class="route-adv-accordion">
              <button
                type="button"
                class="route-adv-head"
                @click="showRouteAdv = !showRouteAdv"
              >
                <div class="route-adv-head-left">
                  <strong>{{ t("channelModal.routeAdvSectionTitle") }}</strong>
                  <span>{{ t("channelModal.routeAdvSectionSub") }}</span>
                  <span v-if="!showRouteAdv && routeAdvFilledCount > 0" class="step-adv-badge mono">{{ routeAdvFilledCount }}</span>
                </div>
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" :style="showRouteAdv ? 'transform:rotate(180deg)' : ''"><path d="m6 9 6 6 6-6"/></svg>
              </button>

              <div v-if="showRouteAdv" class="route-adv-body">
                <label v-if="form.protoMode === 'gemini_dual'" class="route-adv-switch">
                  <div>
                    <strong>{{ t("channelModal.shrinkRedrawTitle") }}</strong>
                    <small>{{ t("channelModal.shrinkRedrawDesc") }}</small>
                  </div>
                  <input v-model="form.size_intercept_enabled" type="checkbox" class="ka-toggle" />
                </label>

                <div class="cfg-inline-row" style="padding:2px 0 6px">
                  <span style="font-size:12px;color:var(--st-text);font-weight:560">{{ t("channelModal.retryCountLabel") }}</span>
                  <SegmentedTabs v-model="form.fallback_retries" :options="retryCountOptions" size="xs" />
                </div>

                <div class="ka-form-grid">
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
            @click="requestDeleteRoute"
          >
            {{ t("channelModal.deleteRouteBtn") }}
          </button>
          <div class="ka-modal-foot-actions">
            <button type="button" class="ka-btn" @click="store.modals.channelEditor = false">{{ t("common.cancel") }}</button>
            <button type="button" class="ka-btn primary" :disabled="saving" @click="submit">{{ saving ? t("common.saving") : t("common.save") }}</button>
          </div>
        </footer>

        <!-- Explicit Confirmation Dialog for Removing Hop or Deleting Route -->
        <div
          v-if="confirmDialog.open"
          class="ka-confirm-overlay"
          role="alertdialog"
          aria-modal="true"
          @click.self="confirmDialog.open = false"
          @keydown.esc.stop="confirmDialog.open = false"
        >
          <div class="ka-confirm-box">
            <strong class="ka-confirm-title">{{ confirmDialog.title }}</strong>
            <p class="ka-confirm-desc">{{ confirmDialog.body }}</p>
            <div class="ka-confirm-actions">
              <button type="button" class="ka-btn" @click="confirmDialog.open = false">{{ t("common.cancel") }}</button>
              <button type="button" class="ka-btn danger" :disabled="saving" @click="confirmDialogProceed">{{ confirmDialog.okText }}</button>
            </div>
          </div>
        </div>
      </template>
    </section>
  </div>
</template>
