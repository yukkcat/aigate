<script setup>
import { ref, computed, watch } from "vue";
import CustomSelect from "./CustomSelect.vue";
import SegmentedTabs from "./SegmentedTabs.vue";
import { store, postRuleAction, toast } from "../state/store";
import { formatRuleName, formatRuleDesc } from "../utils/format";
import { t } from "../i18n";

const saving = ref(false);
const isEditExisting = ref(false);
const isBuiltinRule = ref(false);
const activeTab = ref("general"); // "general" | "mapping" | "failover"
const activeTplKey = ref("");
const ruleBaseline = ref("");
const confirmDeleteArmed = ref(false);

const protocolOptions = computed(() => [
  { value: "openai", label: t("channelModal.protoOaiImage") },
  { value: "gemini_dual", label: t("channelModal.protoGemDual") },
  { value: "openai_video", label: t("ruleModal.protoOaiVideo") },
  { value: "gemini_video", label: t("ruleModal.protoGemVideo") },
  { value: "openai_standard", label: t("channelModal.protoOaiStd") },
  { value: "gemini_standard", label: t("channelModal.protoGemStd") },
]);

const isImageProto = computed(() => form.value.protocol === "openai" || form.value.protocol === "gemini_dual");
const isVideoProto = computed(() => form.value.protocol === "openai_video" || form.value.protocol === "gemini_video");
const isGeminiProto = computed(() => form.value.protocol === "gemini_dual" || form.value.protocol === "gemini_standard");

const inputMediaOptions = computed(() => [
  { value: "multipart", label: t("ruleModal.mediaMultipart") },
  { value: "json_url", label: t("ruleModal.mediaJsonUrl") },
  { value: "inline_base64", label: t("ruleModal.mediaInlineB64") },
]);

const sizeModeOptions = computed(() => [
  { value: "openai_standard", label: t("ruleModal.sizeOaiStd") },
  { value: "passthrough", label: t("ruleModal.sizePassthrough") },
  { value: "aspect_ratio", label: t("ruleModal.sizeAspectRatio") },
  { value: "prompt_inject", label: t("ruleModal.sizePromptInject") },
  { value: "gemini_nested", label: t("ruleModal.sizeGeminiNested") },
]);

const deliveryOptions = computed(() => [
  { value: "r2_url", label: t("ruleModal.delivR2Url") },
  { value: "protocol_adaptive", label: t("ruleModal.delivAdaptive") },
  { value: "base64", label: t("ruleModal.delivBase64") },
  { value: "passthrough", label: t("ruleModal.delivPassthrough") },
]);

const videoDeliveryOptions = computed(() => [
  { value: "r2_url", label: t("ruleModal.vidDelivR2Url") },
  { value: "force_r2", label: t("ruleModal.vidDelivForceR2") },
  { value: "passthrough", label: t("ruleModal.vidDelivPassthrough") },
]);

const videoPollMethodOptions = computed(() => [
  { value: "GET", label: t("ruleModal.pollMethodGet") },
  { value: "POST", label: t("ruleModal.pollMethodPost") },
]);

const videoInputMediaOptions = computed(() => [
  { value: "url_string", label: t("ruleModal.vidMediaUrlStr") },
  { value: "url_array", label: t("ruleModal.vidMediaUrlArr") },
  { value: "object_array", label: t("ruleModal.vidMediaObjArr") },
  { value: "passthrough", label: t("ruleModal.vidMediaPassthrough") },
]);

const builtinTemplates = computed(() => {
  const list = Array.isArray(store.settings.data?.availableRules) ? store.settings.data.availableRules : [];
  return list.filter((r) => r && r.builtin);
});

const exampleTemplates = computed(() => {
  const list = Array.isArray(store.settings.data?.ruleTemplates) ? store.settings.data.ruleTemplates : [];
  return list.filter((r) => r && r.id);
});

const allCloneTemplates = computed(() => [
  ...builtinTemplates.value.map((r) => ({ ...r, _tplKind: "builtin" })),
  ...exampleTemplates.value.map((r) => ({ ...r, _tplKind: "example" })),
]);

const templateSelectOptions = computed(() =>
  allCloneTemplates.value.map((rl) => ({
    value: rl.id,
    label: formatRuleName(rl),
    badges: [
      { text: rl._tplKind === "builtin" ? t("ruleModal.tplTagBuiltin") : t("ruleModal.tplTagExample"), tone: rl._tplKind === "builtin" ? "ok" : "info" },
      { text: rl.id, tone: "muted" },
    ],
  }))
);

function onPickTemplateId(rid) {
  const found = allCloneTemplates.value.find((rl) => rl.id === rid);
  if (found) applyBuiltinTemplate(found);
}

const form = ref({
  id: "",
  name: "",
  description: "",
  protocol: "openai",
  upstream_input_media: "multipart",
  single_image_field: "",
  multi_image_field: "images",
  image_object_key: "",
  size_mode: "openai_standard",
  prompt_template: "",
  delivery_mode: "r2_url",
  video_delivery_mode: "r2_url",
  fanout_multi_n: true,
  bridge_chat_to_images: false,
  gemini_extended_config: false,
  accept_oai_image_aliases: false,
  custom_endpoint: "",
  strip_fields: "",
  model_map_text: "",
  size_map_text: "",
  rename_fields_text: "",
  inject_fields_text: "",
  extra_headers_text: "",
  response_image_paths: "",
  response_video_paths: "",
  image_async_enabled: false,
  ia_submit_endpoint: "",
  ia_i2i_submit_endpoint: "",
  ia_poll_endpoint: "",
  ia_poll_method: "GET",
  ia_task_id_paths: "",
  ia_status_paths: "",
  ia_progress_paths: "",
  ia_image_url_paths: "",
  ia_grid_url_paths: "",
  ia_error_paths: "",
  ia_status_map_text: "",
  video_async_enabled: false,
  va_submit_endpoint: "",
  va_i2v_submit_endpoint: "",
  va_poll_endpoint: "",
  va_poll_method: "GET",
  va_input_media_mode: "url_string",
  va_media_target_field: "",
  va_media_object_key: "url",
  va_task_id_paths: "",
  va_status_paths: "",
  va_progress_paths: "",
  va_video_url_paths: "",
  va_error_paths: "",
  va_status_map_text: "",
  retry_status: "429, 500, 502, 503, 504",
  abort_status: "400, 401, 403, 413, 422, 451",
  retry_keywords: "",
  abort_keywords: "",
  shrink_policy: "audit",
  shrink_exclude_models: "",
  exclude_models: "",
  max_retries: 2,
});

const ruleRetryOptions = computed(() => [
  { value: 1, label: t("common.times", { n: 1 }) },
  { value: 2, label: t("common.times", { n: 2 }) },
  { value: 3, label: t("common.times", { n: 3 }) },
  { value: 4, label: t("common.times", { n: 4 }) },
]);

function mapToLines(obj, stringifyJson = false) {
  if (!obj || typeof obj !== "object") return "";
  return Object.entries(obj)
    .map(([k, v]) => `${k} = ${stringifyJson && typeof v !== "string" ? JSON.stringify(v) : String(v)}`)
    .join("\n");
}

function parseKvLines(text, parseScalar = false) {
  const out = {};
  for (const raw of String(text || "").split(/\r?\n/)) {
    const line = raw.trim();
    if (!line || line.startsWith("#")) continue;
    const eqIdx = line.indexOf("=");
    const colonIdx = eqIdx === -1 ? line.indexOf(":") : -1;
    const sep = eqIdx !== -1 ? eqIdx : colonIdx;
    if (sep <= 0) continue;
    const k = line.slice(0, sep).trim();
    const rawV = line.slice(sep + 1).trim();
    if (!k || !rawV) continue;
    if (!parseScalar) {
      out[k] = rawV.replace(/^["']|["']$/g, "");
    } else {
      if (rawV === "true") out[k] = true;
      else if (rawV === "false") out[k] = false;
      else if (/^-?\d+(\.\d+)?$/.test(rawV)) out[k] = Number(rawV);
      else if ((rawV.startsWith("{") && rawV.endsWith("}")) || (rawV.startsWith("[") && rawV.endsWith("]")) || (rawV.startsWith('"') && rawV.endsWith('"'))) {
        try { out[k] = JSON.parse(rawV); } catch (e) { out[k] = rawV; }
      } else {
        out[k] = rawV;
      }
    }
  }
  return out;
}

function parseCsvStrings(text) {
  return String(text || "")
    .split(/[,\n]/)
    .map((s) => s.trim())
    .filter(Boolean);
}

function parseCsvCodes(text, fallback) {
  const nums = String(text || "")
    .split(/[,\s]+/)
    .map((s) => Number(s.trim()))
    .filter((n) => Number.isInteger(n) && n >= 100 && n <= 599);
  return nums.length > 0 ? nums : fallback;
}

function normalizeRuleProtocol(r) {
  const p = String(r?.protocol || "").trim().toLowerCase();
  if (p === "gemini_video" || p === "gemini-video") {
    return "gemini_video";
  }
  if (p === "openai_video" || p === "video" || r?.video_async?.enabled) {
    return "openai_video";
  }
  if (p === "openai_standard") return "openai_standard";
  if (p === "gemini_standard") return "gemini_standard";
  if (p === "gemini_dual" || p === "gemini") return "gemini_dual";
  return "openai";
}

function loadFromRuleObj(r, cloneAsNew) {
  const c = r.compat || {};
  const ia = r.image_async || {};
  const va = r.video_async || {};
  const f = r.failover || {};
  isEditExisting.value = !r.builtin && !cloneAsNew;
  activeTplKey.value = (r.builtin || r._tplKind === "example") ? r.id : "";
  const hasDeclMedia = Boolean(
    (c.single_image_field && c.single_image_field.trim())
    || (c.multi_image_field && c.multi_image_field.trim())
    || (c.image_object_key && c.image_object_key.trim())
  );
  const legacySingle = !hasDeclMedia && String(c.json_url_field || "").toLowerCase() === "image";
  const legacyObjArr = !hasDeclMedia && !legacySingle && String(c.upstream_input_media || "").toLowerCase() === "json_url";
  const baseName = formatRuleName(r) || r.id;
  const isExampleTpl = r._tplKind === "example";
  const defaultNewId = isExampleTpl ? r.id : `${r.id}-custom`;

  form.value = {
    id: isEditExisting.value ? r.id : defaultNewId,
    name: isEditExisting.value ? (r.name || r.id) : (isExampleTpl ? baseName : t("ruleModal.customSuffix", { name: baseName })),
    description: isEditExisting.value ? (r.description || "") : formatRuleDesc(r, r.description || ""),
    protocol: normalizeRuleProtocol(r),
    upstream_input_media: c.upstream_input_media || "multipart",
    single_image_field: hasDeclMedia ? (c.single_image_field || "") : (legacySingle ? "image" : ""),
    multi_image_field: hasDeclMedia ? (c.multi_image_field || "images") : (legacySingle ? "reference_images" : "images"),
    image_object_key: hasDeclMedia ? (c.image_object_key || "") : (legacyObjArr ? "image_url" : ""),
    size_mode: c.size_mode || "openai_standard",
    prompt_template: c.prompt_template || "",
    delivery_mode: c.delivery_mode || "r2_url",
    video_delivery_mode: c.video_delivery_mode || "r2_url",
    fanout_multi_n: c.fanout_multi_n !== false,
    bridge_chat_to_images: Boolean(c.bridge_chat_to_images),
    gemini_extended_config: Boolean(c.gemini_extended_config),
    accept_oai_image_aliases: Boolean(c.accept_oai_image_aliases),
    custom_endpoint: c.custom_endpoint || "",
    strip_fields: Array.isArray(c.strip_fields) ? c.strip_fields.join(", ") : "",
    model_map_text: mapToLines(c.model_map, false),
    size_map_text: mapToLines(c.size_map, false),
    rename_fields_text: mapToLines(c.rename_fields, false),
    inject_fields_text: mapToLines(c.inject_fields, true),
    extra_headers_text: mapToLines(c.extra_headers, false),
    response_image_paths: Array.isArray(c.response_image_paths) ? c.response_image_paths.join(", ") : "",
    response_video_paths: Array.isArray(c.response_video_paths) ? c.response_video_paths.join(", ") : "",
    image_async_enabled: Boolean(ia.enabled),
    ia_submit_endpoint: ia.submit_endpoint || "",
    ia_i2i_submit_endpoint: ia.i2i_submit_endpoint || "",
    ia_poll_endpoint: ia.poll_endpoint || "",
    ia_poll_method: (ia.poll_method || "GET").toUpperCase() === "POST" ? "POST" : "GET",
    ia_task_id_paths: Array.isArray(ia.task_id_paths) ? ia.task_id_paths.join(", ") : "",
    ia_status_paths: Array.isArray(ia.status_paths) ? ia.status_paths.join(", ") : "",
    ia_progress_paths: Array.isArray(ia.progress_paths) ? ia.progress_paths.join(", ") : "",
    ia_image_url_paths: Array.isArray(ia.image_url_paths) ? ia.image_url_paths.join(", ") : "",
    ia_grid_url_paths: Array.isArray(ia.grid_url_paths) ? ia.grid_url_paths.join(", ") : "",
    ia_error_paths: Array.isArray(ia.error_paths) ? ia.error_paths.join(", ") : "",
    ia_status_map_text: mapToLines(ia.status_map, false),
    video_async_enabled: Boolean(va.enabled),
    va_submit_endpoint: va.submit_endpoint || "",
    va_i2v_submit_endpoint: va.i2v_submit_endpoint || "",
    va_poll_endpoint: va.poll_endpoint || "",
    va_poll_method: (va.poll_method || "GET").toUpperCase() === "POST" ? "POST" : "GET",
    va_input_media_mode: va.input_media_mode || "url_string",
    va_media_target_field: va.media_target_field || "",
    va_media_object_key: va.media_object_key || "url",
    va_task_id_paths: Array.isArray(va.task_id_paths) ? va.task_id_paths.join(", ") : "",
    va_status_paths: Array.isArray(va.status_paths) ? va.status_paths.join(", ") : "",
    va_progress_paths: Array.isArray(va.progress_paths) ? va.progress_paths.join(", ") : "",
    va_video_url_paths: Array.isArray(va.video_url_paths) ? va.video_url_paths.join(", ") : "",
    va_error_paths: Array.isArray(va.error_paths) ? va.error_paths.join(", ") : "",
    va_status_map_text: mapToLines(va.status_map, false),
    retry_status: Array.isArray(f.retry_status) && f.retry_status.length ? f.retry_status.join(", ") : "429, 500, 502, 503, 504",
    abort_status: Array.isArray(f.abort_status) && f.abort_status.length ? f.abort_status.join(", ") : "400, 401, 403, 413, 422, 451",
    retry_keywords: Array.isArray(f.retry_keywords) ? f.retry_keywords.join(", ") : "",
    abort_keywords: Array.isArray(f.abort_keywords) ? f.abort_keywords.join(", ") : "",
    shrink_policy: f.shrink_policy || "audit",
    shrink_exclude_models: Array.isArray(f.shrink_exclude_models) ? f.shrink_exclude_models.join(", ") : "",
    exclude_models: Array.isArray(f.exclude_models) ? f.exclude_models.join(", ") : "",
    max_retries: Number.isInteger(f.max_retries) && f.max_retries >= 1 ? Math.min(f.max_retries, 5) : 2,
  };
  isBuiltinRule.value = Boolean(!cloneAsNew && r.builtin);
}

function applyBuiltinTemplate(ruleObj) {
  if (!ruleObj) return;
  loadFromRuleObj(ruleObj, true);
  ruleBaseline.value = JSON.stringify(form.value);
}

function pickInitialBuiltinRule(pref) {
  const list = builtinTemplates.value;
  if (!list.length) return null;
  const targetProto = pref === "openai_image" || !pref ? "openai" : pref;
  if (targetProto === "openai_video") {
    return list.find((r) => normalizeRuleProtocol(r) === "openai_video" && r.video_async?.enabled)
      || list.find((r) => normalizeRuleProtocol(r) === "openai_video")
      || list[0];
  }
  return list.find((r) => normalizeRuleProtocol(r) === targetProto) || list[0];
}

watch(
  () => [store.modals.ruleEditor, store.settings.editingRule, store.settings.ruleCloneMode],
  ([open, r, cloneMode]) => {
    if (!open) return;
    saving.value = false;
    confirmDeleteArmed.value = false;
    activeTab.value = "general";
    if (r) {
      loadFromRuleObj(r, Boolean(cloneMode));
    } else {
      isEditExisting.value = false;
      isBuiltinRule.value = false;
      const initial = pickInitialBuiltinRule(store.settings.preferredRuleCategory);
      if (initial) {
        applyBuiltinTemplate(initial);
      }
    }
    ruleBaseline.value = JSON.stringify(form.value);
  }
);

const isDirty = computed(() => Boolean(ruleBaseline.value) && JSON.stringify(form.value) !== ruleBaseline.value);

watch(
  () => [store.modals.ruleEditor, isDirty.value],
  ([open, dirty]) => {
    store.modalDirty.ruleEditor = Boolean(open && dirty);
  },
  { immediate: true }
);

const ruleTabOptions = computed(() => {
  const mapCnt = [
    form.value.custom_endpoint,
    form.value.strip_fields,
    form.value.model_map_text,
    form.value.size_map_text,
    form.value.rename_fields_text,
    form.value.inject_fields_text,
    form.value.extra_headers_text,
    form.value.response_image_paths,
    form.value.response_video_paths,
  ].filter((v) => String(v || "").trim()).length;
  return [
    { value: "general", label: t("ruleModal.tabGeneral") },
    { value: "mapping", label: t("ruleModal.tabMapping"), count: mapCnt || "" },
    { value: "failover", label: t("ruleModal.tabFailover") },
  ];
});

function onRuleBackdropClick() {
  if (isDirty.value) {
    toast(t("common.unsavedBackdropHint"), "warn");
    return;
  }
  store.modals.ruleEditor = false;
}

async function clickDeleteRule() {
  if (!isEditExisting.value || isBuiltinRule.value) return;
  const id = form.value.id.trim();
  if (!id) return;
  if (!confirmDeleteArmed.value) {
    confirmDeleteArmed.value = true;
    setTimeout(() => { confirmDeleteArmed.value = false; }, 3500);
    return;
  }
  confirmDeleteArmed.value = false;
  saving.value = true;
  const ok = await postRuleAction({ action: "delete", id }, t("routes.ruleDeletedToast"));
  saving.value = false;
  if (ok) {
    store.modals.ruleEditor = false;
  }
}

watch(builtinTemplates, (list) => {
  if (store.modals.ruleEditor && !isEditExisting.value && !form.value.id && list.length) {
    const initial = pickInitialBuiltinRule(store.settings.preferredRuleCategory);
    if (initial) applyBuiltinTemplate(initial);
  }
});

async function submit() {
  const id = form.value.id.trim();
  if (!id || !/^[A-Za-z0-9][A-Za-z0-9_-]{0,47}$/.test(id)) {
    activeTab.value = "general";
    toast(t("ruleModal.errInvalidId"), "warn");
    return;
  }
  const name = form.value.name.trim() || id;
  const payloadRule = {
    id,
    name,
    description: form.value.description.trim(),
    protocol: form.value.protocol,
    compat: {
      upstream_input_media: form.value.upstream_input_media,
      single_image_field: form.value.upstream_input_media === "json_url" ? form.value.single_image_field.trim() : "",
      multi_image_field: form.value.upstream_input_media === "json_url" ? (form.value.multi_image_field.trim() || "images") : "",
      image_object_key: form.value.upstream_input_media === "json_url" ? form.value.image_object_key.trim() : "",
      size_mode: form.value.size_mode,
      prompt_template: form.value.size_mode === "prompt_inject" ? form.value.prompt_template.trim() : "",
      strip_fields: parseCsvStrings(form.value.strip_fields),
      fanout_multi_n: isImageProto.value ? Boolean(form.value.fanout_multi_n) : false,
      bridge_chat_to_images: isImageProto.value ? Boolean(form.value.bridge_chat_to_images) : false,
      gemini_extended_config: isGeminiProto.value ? Boolean(form.value.gemini_extended_config) : false,
      accept_oai_image_aliases: isImageProto.value ? Boolean(form.value.accept_oai_image_aliases) : false,
      delivery_mode: form.value.delivery_mode,
      video_delivery_mode: form.value.video_delivery_mode || "r2_url",
      model_map: parseKvLines(form.value.model_map_text, false),
      size_map: parseKvLines(form.value.size_map_text, false),
      rename_fields: parseKvLines(form.value.rename_fields_text, false),
      inject_fields: parseKvLines(form.value.inject_fields_text, true),
      extra_headers: parseKvLines(form.value.extra_headers_text, false),
      custom_endpoint: form.value.custom_endpoint.trim(),
      response_image_paths: parseCsvStrings(form.value.response_image_paths),
      response_video_paths: parseCsvStrings(form.value.response_video_paths),
    },
    image_async: {
      enabled: Boolean(form.value.protocol === "openai" && form.value.image_async_enabled),
      submit_endpoint: form.value.ia_submit_endpoint.trim(),
      i2i_submit_endpoint: form.value.ia_i2i_submit_endpoint.trim(),
      poll_endpoint: form.value.ia_poll_endpoint.trim(),
      poll_method: form.value.ia_poll_method === "POST" ? "POST" : "GET",
      task_id_paths: parseCsvStrings(form.value.ia_task_id_paths),
      status_paths: parseCsvStrings(form.value.ia_status_paths),
      progress_paths: parseCsvStrings(form.value.ia_progress_paths),
      image_url_paths: parseCsvStrings(form.value.ia_image_url_paths),
      grid_url_paths: parseCsvStrings(form.value.ia_grid_url_paths),
      error_paths: parseCsvStrings(form.value.ia_error_paths),
      status_map: parseKvLines(form.value.ia_status_map_text, false),
    },
    video_async: {
      enabled: Boolean(form.value.protocol === "openai_video" && form.value.video_async_enabled),
      submit_endpoint: form.value.va_submit_endpoint.trim(),
      i2v_submit_endpoint: form.value.va_i2v_submit_endpoint.trim(),
      poll_endpoint: form.value.va_poll_endpoint.trim(),
      poll_method: form.value.va_poll_method === "POST" ? "POST" : "GET",
      input_media_mode: form.value.va_input_media_mode || "url_string",
      media_target_field: form.value.va_media_target_field.trim(),
      media_object_key: form.value.va_media_object_key.trim() || "url",
      task_id_paths: parseCsvStrings(form.value.va_task_id_paths),
      status_paths: parseCsvStrings(form.value.va_status_paths),
      progress_paths: parseCsvStrings(form.value.va_progress_paths),
      video_url_paths: parseCsvStrings(form.value.va_video_url_paths),
      error_paths: parseCsvStrings(form.value.va_error_paths),
      status_map: parseKvLines(form.value.va_status_map_text, false),
    },
    failover: {
      retry_status: parseCsvCodes(form.value.retry_status, [429, 500, 502, 503, 504]),
      abort_status: parseCsvCodes(form.value.abort_status, [400, 401, 403, 413, 422, 451]),
      retry_keywords: parseCsvStrings(form.value.retry_keywords),
      abort_keywords: parseCsvStrings(form.value.abort_keywords),
      shrink_policy: form.value.shrink_policy || (isImageProto.value ? "audit" : "off"),
      shrink_exclude_models: parseCsvStrings(form.value.shrink_exclude_models),
      exclude_models: parseCsvStrings(form.value.exclude_models),
      max_retries: Math.max(1, Math.min(5, Number(form.value.max_retries) || 2)),
    },
  };

  saving.value = true;
  const ok = await postRuleAction(
    { action: "save", rule: payloadRule },
    isEditExisting.value ? t("ruleModal.updatedToast") : t("ruleModal.createdToast")
  );
  saving.value = false;
  if (ok) {
    if (typeof store.settings.onRuleSavedCallback === "function") {
      store.settings.onRuleSavedCallback(id);
    }
    store.modals.ruleEditor = false;
  }
}
</script>

<template>
  <div class="ka-backdrop modal-top-2" :class="{ open: store.modals.ruleEditor }" @click.self="onRuleBackdropClick">
    <section class="ka-modal editor-wide" role="dialog" aria-modal="true" :aria-label="t('ruleModal.ariaLabel')">
      <header class="ka-modal-head">
        <div class="ka-modal-head-left">
          <strong class="ka-modal-title">{{ isEditExisting ? t("ruleModal.titleEdit") : t("ruleModal.titleAdd") }}</strong>
          <span v-if="form.id" class="ka-badge mono" style="height:20px;padding:0 7px;font-size:10.5px">{{ form.id }}</span>
          <span v-if="isEditExisting && isDirty" class="ka-badge warn" style="height:20px;padding:0 8px;font-size:10.5px">
            <span class="tag-dot"></span>{{ t("common.unsavedChanges") }}
          </span>
        </div>
        <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="store.modals.ruleEditor = false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
        </button>
      </header>

      <template v-if="store.modals.ruleEditor">
        <div class="ka-modal-subbar">
          <div class="ka-subbar-tabs">
            <SegmentedTabs v-model="activeTab" :options="ruleTabOptions" size="sm" />
          </div>
        </div>

        <div class="ka-modal-body-scroll">
          <!-- TAB 1: PROTOCOL & BEHAVIOR SWITCHES -->
          <div v-if="activeTab === 'general'" class="cfg-pane">
            <div v-if="!isEditExisting && allCloneTemplates.length" class="ka-switch-group">
              <div class="cfg-compact-block">
                <div class="cfg-inline-row" style="gap:12px">
                  <span style="font-size:12px;color:var(--st-text-2);font-weight:580;white-space:nowrap">{{ t("ruleModal.templateLabel") }}</span>
                  <div style="flex:1;min-width:220px;max-width:420px">
                    <CustomSelect :modelValue="activeTplKey" :options="templateSelectOptions" @update:modelValue="onPickTemplateId" />
                  </div>
                </div>
              </div>
            </div>

            <div class="ka-switch-group">
              <div class="cfg-card-body">
                <div class="ka-form-grid">
                  <div class="ka-field">
                    <label>{{ t("ruleModal.idLabel") }}</label>
                    <input v-model="form.id" class="ka-input mono" type="text" :disabled="isEditExisting" :placeholder="t('ruleModal.idPh')" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.nameLabel") }}</label>
                    <input v-model="form.name" class="ka-input" type="text" :placeholder="t('ruleModal.namePh')" />
                  </div>
                  <div class="ka-field" :class="{ full: !isImageProto && !isVideoProto }">
                    <label>{{ t("channelModal.protocolLabel") }}</label>
                    <CustomSelect v-model="form.protocol" :options="protocolOptions" />
                  </div>
                  <div v-if="isImageProto" class="ka-field">
                    <label>{{ t("ruleModal.imgDeliveryLabel") }}</label>
                    <CustomSelect v-model="form.delivery_mode" :options="deliveryOptions" mono />
                  </div>
                  <div v-if="isVideoProto" class="ka-field">
                    <label>{{ t("ruleModal.vidDeliveryLabel") }}</label>
                    <CustomSelect v-model="form.video_delivery_mode" :options="videoDeliveryOptions" mono />
                  </div>
                  <template v-if="isImageProto">
                    <div class="ka-field">
                      <label>{{ t("ruleModal.inputMediaLabel") }}</label>
                      <CustomSelect v-model="form.upstream_input_media" :options="inputMediaOptions" mono />
                    </div>
                    <div class="ka-field">
                      <label>{{ t("ruleModal.sizeModeLabel") }}</label>
                      <CustomSelect v-model="form.size_mode" :options="sizeModeOptions" mono />
                    </div>
                    <template v-if="form.upstream_input_media === 'json_url'">
                      <div class="ka-field">
                        <label>{{ t("ruleModal.singleImgFieldLabel") }}</label>
                        <input v-model="form.single_image_field" class="ka-input mono" type="text" :placeholder="t('ruleModal.singleImgFieldPh')" />
                      </div>
                      <div class="ka-field">
                        <label>{{ t("ruleModal.multiImgFieldLabel") }}</label>
                        <input v-model="form.multi_image_field" class="ka-input mono" type="text" :placeholder="t('ruleModal.multiImgFieldPh')" />
                      </div>
                      <div class="ka-field full">
                        <label>{{ t("ruleModal.imgObjKeyLabel") }}</label>
                        <input v-model="form.image_object_key" class="ka-input mono" type="text" :placeholder="t('ruleModal.imgObjKeyPh')" />
                      </div>
                    </template>
                    <div v-if="form.size_mode === 'prompt_inject'" class="ka-field full">
                      <label>{{ t("ruleModal.promptTplLabel") }}</label>
                      <input v-model="form.prompt_template" class="ka-input" type="text" :placeholder="t('ruleModal.promptTplPh')" />
                    </div>
                  </template>
                  <div class="ka-field full">
                    <label>{{ t("ruleModal.descLabel") }}</label>
                    <input v-model="form.description" class="ka-input" type="text" :placeholder="t('ruleModal.descPh')" />
                  </div>
                </div>
              </div>
            </div>

            <div v-if="isImageProto || isGeminiProto" class="ka-switch-group">
              <template v-if="isImageProto">
                <label class="ka-switch-card">
                  <div class="ka-switch-info">
                    <strong>{{ t("ruleModal.fanoutTitle") }}</strong>
                    <small>{{ t("ruleModal.fanoutDesc") }}</small>
                  </div>
                  <input v-model="form.fanout_multi_n" type="checkbox" class="ka-toggle" />
                </label>

                <label class="ka-switch-card cfg-divider">
                  <div class="ka-switch-info">
                    <strong>{{ t("ruleModal.bridgeTitle", { target: form.protocol === "gemini_dual" ? "Gemini :generateContent" : "/v1/images/*" }) }}</strong>
                    <small>{{ t("ruleModal.bridgeDesc") }}</small>
                  </div>
                  <input v-model="form.bridge_chat_to_images" type="checkbox" class="ka-toggle" />
                </label>

                <label class="ka-switch-card cfg-divider">
                  <div class="ka-switch-info">
                    <strong>{{ t("ruleModal.oaiAliasTitle") }}</strong>
                    <small>{{ t("ruleModal.oaiAliasDesc") }}</small>
                  </div>
                  <input v-model="form.accept_oai_image_aliases" type="checkbox" class="ka-toggle" />
                </label>
              </template>

              <label v-if="isGeminiProto" class="ka-switch-card" :class="{ 'cfg-divider': isImageProto }">
                <div class="ka-switch-info">
                  <strong>{{ t("ruleModal.geminiExtTitle") }}</strong>
                  <small>{{ t("ruleModal.geminiExtDesc") }}</small>
                </div>
                <input v-model="form.gemini_extended_config" type="checkbox" class="ka-toggle" />
              </label>
            </div>

            <div v-if="form.protocol === 'openai'" class="ka-switch-group">
              <label class="ka-switch-card">
                <div class="ka-switch-info">
                  <strong>{{ t("ruleModal.imgAsyncTitle") }}</strong>
                  <small>{{ t("ruleModal.imgAsyncDesc") }}</small>
                </div>
                <input v-model="form.image_async_enabled" type="checkbox" class="ka-toggle" />
              </label>

              <div v-if="form.image_async_enabled" class="cfg-card-body cfg-divider">
                <div class="ka-form-grid">
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaSubmitLabel") }}</label>
                    <input v-model="form.ia_submit_endpoint" class="ka-input mono" type="text" placeholder="/v1/images/async/generations" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.iaI2iLabel") }}</label>
                    <input v-model="form.ia_i2i_submit_endpoint" class="ka-input mono" type="text" :placeholder="t('ruleModal.vaI2vPh')" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaPollLabel") }}</label>
                    <input v-model="form.ia_poll_endpoint" class="ka-input mono" type="text" placeholder="/v1/images/async/{id}" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaPollMethodLabel") }}</label>
                    <CustomSelect v-model="form.ia_poll_method" :options="videoPollMethodOptions" mono />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaTaskIdLabel") }}</label>
                    <input v-model="form.ia_task_id_paths" class="ka-input mono" type="text" placeholder="task_id, id, data.task_id" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaStatusLabel") }}</label>
                    <input v-model="form.ia_status_paths" class="ka-input mono" type="text" placeholder="status, state, data.status" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaProgressLabel") }}</label>
                    <input v-model="form.ia_progress_paths" class="ka-input mono" type="text" placeholder="progress, data.progress" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.iaGridUrlLabel") }}</label>
                    <input v-model="form.ia_grid_url_paths" class="ka-input mono" type="text" placeholder="grid_image_url, data.grid_image_url" />
                  </div>
                  <div class="ka-field full">
                    <label>{{ t("ruleModal.respImgPathsLabel") }}</label>
                    <input v-model="form.ia_image_url_paths" class="ka-input mono" type="text" placeholder="image_urls.*, data.image_urls.*, result.images.*.url" />
                  </div>
                  <div class="ka-field full">
                    <label>{{ t("ruleModal.vaErrorLabel") }}</label>
                    <input v-model="form.ia_error_paths" class="ka-input mono" type="text" placeholder="fail_reason, error.message, message" />
                  </div>
                  <div class="ka-field full">
                    <label>{{ t("ruleModal.vaStatusMapLabel") }}</label>
                    <textarea v-model="form.ia_status_map_text" class="ka-input mono" rows="2" placeholder="SUCCESS = completed&#10;IN_PROGRESS = in_progress"></textarea>
                  </div>
                </div>
              </div>
            </div>

            <div v-if="form.protocol === 'openai_video'" class="ka-switch-group">
              <label class="ka-switch-card">
                <div class="ka-switch-info">
                  <strong>{{ t("ruleModal.vidAsyncTitle") }}</strong>
                  <small>{{ t("ruleModal.vidAsyncDesc") }}</small>
                </div>
                <input v-model="form.video_async_enabled" type="checkbox" class="ka-toggle" />
              </label>

              <div v-if="form.video_async_enabled" class="cfg-card-body cfg-divider">
                <div class="ka-form-grid">
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaSubmitLabel") }}</label>
                    <input v-model="form.va_submit_endpoint" class="ka-input mono" type="text" placeholder="/v1/video/generations" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaI2vLabel") }}</label>
                    <input v-model="form.va_i2v_submit_endpoint" class="ka-input mono" type="text" :placeholder="t('ruleModal.vaI2vPh')" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaPollLabel") }}</label>
                    <input v-model="form.va_poll_endpoint" class="ka-input mono" type="text" placeholder="/v1/video/generations/{id}" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaPollMethodLabel") }}</label>
                    <CustomSelect v-model="form.va_poll_method" :options="videoPollMethodOptions" mono />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaMediaModeLabel") }}</label>
                    <CustomSelect v-model="form.va_input_media_mode" :options="videoInputMediaOptions" mono />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaMediaFieldLabel") }}</label>
                    <input v-model="form.va_media_target_field" class="ka-input mono" type="text" :placeholder="t('ruleModal.vaMediaFieldPh')" />
                  </div>
                  <div v-if="form.va_input_media_mode === 'object_array'" class="ka-field full">
                    <label>{{ t("ruleModal.vaObjKeyLabel") }}</label>
                    <input v-model="form.va_media_object_key" class="ka-input mono" type="text" placeholder="url" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaTaskIdLabel") }}</label>
                    <input v-model="form.va_task_id_paths" class="ka-input mono" type="text" placeholder="id, task_id, data.task_id" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaStatusLabel") }}</label>
                    <input v-model="form.va_status_paths" class="ka-input mono" type="text" placeholder="status, task_status, data.status" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaProgressLabel") }}</label>
                    <input v-model="form.va_progress_paths" class="ka-input mono" type="text" placeholder="progress, data.progress" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.vaErrorLabel") }}</label>
                    <input v-model="form.va_error_paths" class="ka-input mono" type="text" placeholder="error.message, fail_reason" />
                  </div>
                  <div class="ka-field full">
                    <label>{{ t("ruleModal.vaVideoUrlLabel") }}</label>
                    <input v-model="form.va_video_url_paths" class="ka-input mono" type="text" placeholder="video_url, data.videos.*.url, output.video_url" />
                  </div>
                  <div class="ka-field full">
                    <label>{{ t("ruleModal.vaStatusMapLabel") }}</label>
                    <textarea v-model="form.va_status_map_text" class="ka-input mono" rows="2" placeholder="SUCCEED = completed&#10;GENERATING = in_progress"></textarea>
                  </div>
                </div>
              </div>
            </div>
          </div>

          <!-- TAB 2: FIELD MAPPING & PATH TRANSFORMS -->
          <div v-else-if="activeTab === 'mapping'" class="cfg-pane">
            <div class="cfg-endpoint-banner">
              <span>{{ t("ruleModal.modelMapOwnerHint") }}</span>
            </div>
            <div class="ka-switch-group">
              <div class="cfg-card-body">
                <div class="ka-form-grid">
                  <div v-if="isImageProto" class="ka-field">
                    <label>{{ t("ruleModal.customEndpointLabel") }}</label>
                    <input v-model="form.custom_endpoint" class="ka-input mono" type="text" placeholder="/api/v1/images/synthesis" />
                  </div>
                  <div class="ka-field" :class="{ full: !isImageProto }">
                    <label>{{ t("ruleModal.stripFieldsLabel") }}</label>
                    <input v-model="form.strip_fields" class="ka-input mono" type="text" placeholder="quality, style, aspect_ratio" />
                  </div>
                  <div class="ka-field full">
                    <label>{{ t("ruleModal.modelMapLabel") }}</label>
                    <textarea v-model="form.model_map_text" class="ka-input mono" rows="2" placeholder="image-fast = gpt-image-1-mini&#10;image-hd = gemini-3-pro-image-preview"></textarea>
                  </div>
                  <div v-if="isImageProto" class="ka-field">
                    <label>{{ t("ruleModal.sizeMapLabel") }}</label>
                    <textarea v-model="form.size_map_text" class="ka-input mono" rows="2" placeholder="2K = 2048*2048&#10;16:9 = landscape_16_9"></textarea>
                  </div>
                  <div class="ka-field" :class="{ full: !isImageProto }">
                    <label>{{ t("ruleModal.renameFieldsLabel") }}</label>
                    <textarea v-model="form.rename_fields_text" class="ka-input mono" rows="2" placeholder="prompt = input.prompt&#10;aspect_ratio = parameters.ratio"></textarea>
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.injectFieldsLabel") }}</label>
                    <textarea v-model="form.inject_fields_text" class="ka-input mono" rows="2" placeholder="watermark = false&#10;parameters.n = 1"></textarea>
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.extraHeadersLabel") }}</label>
                    <textarea v-model="form.extra_headers_text" class="ka-input mono" rows="2" placeholder="X-Api-Version = 2026-01"></textarea>
                  </div>
                  <div v-if="isImageProto" class="ka-field full">
                    <label>{{ t("ruleModal.respImgPathsLabel") }}</label>
                    <input v-model="form.response_image_paths" class="ka-input mono" type="text" placeholder="output.results.*.url, images.*.url" />
                  </div>
                  <div v-if="isVideoProto && !form.video_async_enabled" class="ka-field full">
                    <label>{{ t("ruleModal.respVidPathsLabel") }}</label>
                    <input v-model="form.response_video_paths" class="ka-input mono" type="text" placeholder="output.video_url, data.results.*.mp4_url" />
                  </div>
                </div>
              </div>
            </div>
          </div>

          <!-- TAB 3: FAILOVER & EXCLUSION PREDICATES -->
          <div v-else class="cfg-pane">
            <div class="ka-switch-group">
              <div class="cfg-card-body">
                <div class="ka-form-grid">
                  <div class="ka-field">
                    <label>{{ t("ruleModal.retryStatusLabel") }}</label>
                    <input v-model="form.retry_status" class="ka-input mono" type="text" placeholder="429, 500, 502, 503, 504" />
                  </div>
                  <div class="ka-field">
                    <label>{{ t("ruleModal.abortStatusLabel") }}</label>
                    <input v-model="form.abort_status" class="ka-input mono" type="text" placeholder="400, 401, 403, 413, 422, 451" />
                  </div>
                  <div class="ka-field full">
                    <label>{{ t("ruleModal.retryKeywordsLabel") }}</label>
                    <input v-model="form.retry_keywords" class="ka-input" type="text" :placeholder="t('ruleModal.retryKeywordsPh')" />
                  </div>
                  <div class="ka-field full">
                    <label>{{ t("ruleModal.abortKeywordsLabel") }}</label>
                    <input v-model="form.abort_keywords" class="ka-input" type="text" placeholder="unsafe, safety, policy, nudity, prohibited" />
                  </div>
                  <div v-if="isImageProto" class="ka-field full">
                    <label>{{ t("ruleModal.shrinkExcludeModelsLabel") }}</label>
                    <input v-model="form.shrink_exclude_models" class="ka-input mono" type="text" :placeholder="t('ruleModal.shrinkExcludeModelsPh')" />
                  </div>
                  <div class="ka-field full">
                    <label>{{ t("ruleModal.excludeModelsLabel") }}</label>
                    <input v-model="form.exclude_models" class="ka-input mono" type="text" :placeholder="t('ruleModal.excludeModelsPh')" />
                  </div>
                </div>
                <div class="cfg-inline-row" style="padding-top:6px;border-top:1px solid var(--st-border)">
                  <span style="font-size:11.5px;color:var(--st-text-2);font-weight:560">{{ t("ruleModal.maxRetriesLabel") }}</span>
                  <SegmentedTabs v-model="form.max_retries" :options="ruleRetryOptions" size="xs" />
                </div>
              </div>
            </div>
          </div>
        </div>

        <footer class="ka-modal-foot-bar">
          <button
            v-if="isEditExisting && !isBuiltinRule"
            type="button"
            class="ka-btn danger"
            :disabled="saving"
            @click="clickDeleteRule"
          >
            {{ confirmDeleteArmed ? t("channelModal.confirmDeleteBtn") : t("ruleModal.deleteRuleBtn") }}
          </button>
          <div class="ka-modal-foot-actions">
            <button type="button" class="ka-btn" @click="store.modals.ruleEditor = false">{{ t("common.cancel") }}</button>
            <button type="button" class="ka-btn primary" :disabled="saving" @click="submit">{{ saving ? t("common.saving") : t("ruleModal.saveRuleBtn") }}</button>
          </div>
        </footer>
      </template>
    </section>
  </div>
</template>
