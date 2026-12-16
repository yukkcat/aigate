// AIGate Unified Async Image Task Plugin for New-API (API v1)
//
// Exposes unified asynchronous endpoints:
//   POST /v1/images/tasks
//   GET  /v1/images/tasks/:task_id
// Backed by AIGate's `/async-image/submit` and `/async-image/tasks/:id` engine.

const BRIDGE_SUBMIT_PATH = "/async-image/submit";
const BRIDGE_QUERY_PREFIX = "/async-image/tasks/";

const MAX_IMAGE_BYTES = 50 * 1024 * 1024;
const MAX_TOTAL_UPLOAD_BYTES = 100 * 1024 * 1024;
const MAX_N = 20;

const DEFAULT_MODELS = [
  "gpt-image-1",
  "gpt-image-1-mini",
  "gpt-image-1.5",
  "gpt-image-2",
  "gemini-2.5-flash-image",
  "gemini-3.1-flash-image-preview",
  "gemini-3.1-flash-lite-image",
  "gemini-3-pro-image-preview",
];

const USAGE_SCHEMA = {
  image_count: {
    type: "number",
    unit: "count",
    unitLabel: {en: "image", zh: "张"},
    description: {en: "Generated image count", zh: "生成图片张数"},
  },
  resolution_tier: {
    enum: ["1k", "2k", "4k", "8k"],
    enumLabels: {
      "1k": {en: "1K", zh: "1K"},
      "2k": {en: "2K", zh: "2K"},
      "4k": {en: "4K", zh: "4K"},
      "8k": {en: "8K", zh: "8K"},
    },
    description: {en: "Output resolution tier", zh: "输出图片分辨率档位"},
  },
  text_tokens: {
    type: "number",
    unit: "token",
    description: {en: "Uncached text input tokens", zh: "文本输入 Token"},
  },
  image_input_tokens: {
    type: "number",
    unit: "token",
    description: {en: "Uncached image input tokens", zh: "参考图输入 Token"},
  },
  cached_image_tokens: {
    type: "number",
    unit: "token",
    description: {en: "Cached image input tokens", zh: "参考图缓存命中 Token"},
  },
  cached_text_tokens: {
    type: "number",
    unit: "token",
    description: {en: "Cached text input tokens", zh: "文本缓存命中 Token"},
  },
  output_tokens: {
    type: "number",
    unit: "token",
    description: {en: "Generated image output tokens", zh: "输出图片 Token"},
  },
};

export const meta = {
  apiVersion: 1,
  key: "aigate-async-image",
  name: {
    en: "AIGate Async Image",
    zh: "AIGate 异步画图",
  },
  icon: "Dalle.Color",
  description: {
    en: "Unified /v1/images/tasks async image generation and editing via AIGate",
    zh: "通过 AIGate 提供统一 /v1/images/tasks 异步生图、改图与失败自动退费",
  },
  version: "1.0.2",
  website: "https://github.com/yukkcat/aigate",
  author: {name: "AIGate", url: "https://github.com/yukkcat/aigate"},
  baseUrl: "http://127.0.0.1:18787",
  models: DEFAULT_MODELS,
  allowedHosts: ["127.0.0.1", "127.0.0.1:18787"],
  upstreams: ["vendor", "new_api"],
  fetchMode: "per_task",
  auth: "api_key",
  usageSchema: USAGE_SCHEMA,
  usageExamples: [
    {
      label: "1x Medium (1024x1024)",
      facts: {
        image_count: 1,
        resolution_tier: "1k",
        text_tokens: 200,
        image_input_tokens: 0,
        cached_image_tokens: 0,
        cached_text_tokens: 0,
        output_tokens: 1056,
      },
    },
    {
      label: "1x High (2016x1344)",
      facts: {
        image_count: 1,
        resolution_tier: "2k",
        text_tokens: 280,
        image_input_tokens: 0,
        cached_image_tokens: 0,
        cached_text_tokens: 0,
        output_tokens: 1809,
      },
    },
    {
      label: "1x High Edit (+Ref Image)",
      facts: {
        image_count: 1,
        resolution_tier: "2k",
        text_tokens: 290,
        image_input_tokens: 1988,
        cached_image_tokens: 0,
        cached_text_tokens: 0,
        output_tokens: 1809,
      },
    },
  ],
  routes: [
    {method: "POST", path: "/v1/images/tasks", type: "submit", decode: "submitTask", render: "taskSubmitted"},
    {method: "GET", path: "/v1/images/tasks/:task_id", type: "query", render: "taskStatus"},
  ],
  keyHint: {
    en: "Upstream channel API key",
    zh: "填写对应上游渠道密钥",
  },
  channelConfig: {
    type: "object",
    properties: {
      route: {
        type: "string",
        title: {en: "AIGate Channel Prefix", zh: "AIGate 渠道前缀"},
        description: {
          en: "Enter the AIGate channel prefix (e.g. /gemini or /openai), or auto to infer from BaseURL or model.",
          zh: "填写该渠道对应的 AIGate 前缀（如 /gemini、/openai；留空或填 auto 则从渠道 BaseURL 路径或模型名自动识别）。",
        },
        default: "auto",
      },
      bridgeToken: {
        type: "string",
        title: {en: "Bridge Secret (Optional)", zh: "网关 BRIDGE_SECRET (可选)"},
        description: {
          en: "Required only when overriding Upstream Origin dynamically via X-Upstream-Origin or /relay.",
          zh: "仅在配置动态 X-Upstream-Origin 覆盖或跨站点 /relay 文件桥接时需要填写（对应 AIGate 的 BRIDGE_SECRET）。",
        },
      },
      upstreamOrigin: {
        type: "string",
        format: "url",
        title: {en: "Upstream Origin Override (Optional)", zh: "动态上游地址覆盖 (可选)"},
        description: {
          en: "Optional upstream origin forwarded as X-Upstream-Origin (leave empty to use AIGate route default).",
          zh: "可选：透传给 AIGate 的 X-Upstream-Origin（留空则使用网关默认上游地址）。",
        },
      },
    },
  },
};

function isObject(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function trimmed(value) {
  return typeof value === "string" ? value.trim() : "";
}

function requiredString(value, name) {
  const s = trimmed(value);
  if (!s) throw new Error(name + " must be a non-empty string");
  return s;
}

function parseHTTPURL(raw) {
  const match = /^(https?:)\/\/([^/?#\s]+)(\/[^?#\s]*)?(\?[^#\s]*)?(#.*)?$/i.exec(raw);
  if (!match) return null;
  const protocol = match[1].toLowerCase();
  const authority = match[2];
  const pathname = match[3] || "";
  if (authority.indexOf("@") !== -1) return {protocol, hasCredentials: true};
  let hostname = authority;
  const colonIdx = hostname.indexOf(":");
  if (colonIdx !== -1) {
    const port = hostname.slice(colonIdx + 1);
    if (!/^\d+$/.test(port)) return null;
    hostname = hostname.slice(0, colonIdx);
  }
  if (!hostname) return null;
  return {
    protocol,
    origin: protocol + "//" + authority,
    hostname: hostname.toLowerCase(),
    pathname,
    hasCredentials: false,
  };
}

function endpoint(ctx, path) {
  const rawBase = requiredString(ctx.baseUrl || "http://127.0.0.1:18787", "baseUrl").replace(/\/+$/, "");
  const parsed = parseHTTPURL(rawBase);
  if (!parsed || parsed.hasCredentials) throw new Error("Channel base URL is invalid");
  if (ctx.upstream && ctx.upstream.kind === "new_api") {
    return parsed.origin + "/aigate-async-image" + path;
  }
  return parsed.origin + path;
}

function authHeaders(ctx) {
  const apiKey = trimmed(ctx.apiKey);
  const authHeader = trimmed(ctx.authHeader);
  const key = (apiKey || authHeader).replace(/^Bearer(?:\s+|$)/i, "").trim();
  if (!key) throw new Error("Channel API key is required");
  return {Authorization: "Bearer " + key};
}

function detectResolutionTier(body, modelName) {
  const m = trimmed(modelName).toLowerCase();
  if (m.endsWith("-1k")) return "1k";
  if (m.endsWith("-2k")) return "2k";
  const candidates = [body.image_size, body.imageSize, body.resolution, body.size, body.quality];
  for (const c of candidates) {
    const s = trimmed(c).toLowerCase();
    if (!s) continue;
    if (s === "8k" || s === "8192" || s === "max" || s === "xhigh" || /^([6-9]\d{3})x\d+$/.test(s) || /^\d+x([6-9]\d{3})$/.test(s)) {
      return "8k";
    }
    if (s === "4k" || s === "4096" || s === "high" || /^([3-5]\d{3})x\d+$/.test(s) || /^\d+x([3-5]\d{3})$/.test(s)) {
      return "4k";
    }
    if (s === "2k" || s === "2048" || s === "medium" || /^(2\d{3})x\d+$/.test(s) || /^\d+x(2\d{3})$/.test(s)) {
      return "2k";
    }
  }
  if (/\b8k\b/i.test(trimmed(body.prompt))) return "8k";
  if (/\b4k\b/i.test(trimmed(body.prompt))) return "4k";
  if (/\b2k\b/i.test(trimmed(body.prompt))) return "2k";
  return "1k";
}

function parseCountN(value) {
  if (value === undefined || value === null || value === "") return 1;
  const num = Number(value);
  if (!Number.isInteger(num) || num < 1 || num > MAX_N) {
    throw new Error("n must be an integer between 1 and " + MAX_N);
  }
  return num;
}

function normalizeImageRequestBody(rawBody, fallbackModel) {
  if (!isObject(rawBody)) throw new Error("Request body must be an object");
  const model = requiredString(rawBody.model || fallbackModel, "model");
  const taskLow = trimmed(rawBody.task).toLowerCase();
  const isPromptOptional = taskLow === "upscale" || taskLow === "layer_decomposition" || taskLow === "svg_layering";
  const prompt = isPromptOptional ? trimmed(rawBody.prompt) : requiredString(rawBody.prompt, "prompt");
  const n = parseCountN(rawBody.n);

  const out = isPromptOptional && !prompt ? {model, n} : {model, prompt, n};
  const passthroughKeys = [
    "size",
    "aspect_ratio",
    "aspectRatio",
    "image_size",
    "imageSize",
    "resolution",
    "quality",
    "background",
    "task",
    "thinking_level",
    "thinkingLevel",
    "reasoning_effort",
    "output_format",
    "output_compression",
    "frame_count",
    "frame_duration_ms",
    "image_roles",
    "style",
    "tools",
    "google_search",
    "image_search",
    "image",
    "images",
    "image_url",
    "reference_images",
    "file",
    "files",
    "file_url",
    "video",
    "video_url",
    "youtube_url",
    "mask",
  ];
  for (const k of passthroughKeys) {
    if (rawBody[k] !== undefined && rawBody[k] !== null && rawBody[k] !== "") {
      out[k] = rawBody[k];
    }
  }
  return out;
}

function decodeMultipartOrJson(bodyObj) {
  if (!bodyObj || (bodyObj.kind !== "json" && bodyObj.kind !== "multipart")) {
    throw new Error("JSON or multipart/form-data body is required");
  }
  if (bodyObj.kind === "json") {
    if (!isObject(bodyObj.value)) throw new Error("JSON body must be an object");
    return bodyObj.value;
  }

  const out = {};
  const fields = isObject(bodyObj.fields) ? bodyObj.fields : {};
  for (const key of Object.keys(fields)) {
    const cleanKey = key.replace(/\[\]$/, "");
    const vals = Array.isArray(fields[key]) ? fields[key] : [fields[key]];
    if (key.endsWith("[]") || vals.length > 1) {
      out[cleanKey] = (out[cleanKey] || []).concat(vals);
    } else if (vals[0] !== undefined) {
      out[cleanKey] = vals[0];
    }
  }

  const files = Array.isArray(bodyObj.files) ? bodyObj.files : [];
  let totalBytes = 0;
  const imgRefs = [];
  const docRefs = [];
  const videoRefs = [];
  for (const f of files) {
    const size = Number(f.size || 0);
    if (size > MAX_IMAGE_BYTES) throw new Error("Single uploaded file cannot exceed 50 MB");
    totalBytes += size;
    if (totalBytes > MAX_TOTAL_UPLOAD_BYTES) throw new Error("Total uploaded files cannot exceed 100 MB");
    const cleanField = String(f.field || "image").replace(/\[\]$/, "").toLowerCase();
    const defaultName = cleanField === "file" || cleanField === "files"
      ? "document.pdf"
      : (cleanField === "video" ? "clip.mp4" : "image.png");
    const defaultMime = cleanField === "file" || cleanField === "files"
      ? "application/pdf"
      : (cleanField === "video" ? "video/mp4" : "image/png");
    const refMarker = {
      __aigate_file_ref__: f.ref,
      filename: f.filename || defaultName,
      mimeType: f.mimeType || defaultMime,
    };
    if (cleanField === "mask") {
      out.mask = refMarker;
    } else if (cleanField === "file" || cleanField === "files") {
      docRefs.push(refMarker);
    } else if (cleanField === "video") {
      videoRefs.push(refMarker);
    } else {
      imgRefs.push(refMarker);
    }
  }
  if (imgRefs.length === 1 && !out.images && !out.image) {
    out.image = imgRefs[0];
  } else if (imgRefs.length > 0) {
    out.images = (Array.isArray(out.images) ? out.images : []).concat(imgRefs);
  }
  if (docRefs.length === 1 && !out.files && !out.file) {
    out.file = docRefs[0];
  } else if (docRefs.length > 0) {
    out.files = (Array.isArray(out.files) ? out.files : []).concat(docRefs);
  }
  if (videoRefs.length === 1 && !out.video) {
    out.video = videoRefs[0];
  } else if (videoRefs.length > 0) {
    out.video = (Array.isArray(out.video) ? out.video : (out.video ? [out.video] : [])).concat(videoRefs);
  }
  return out;
}

function normalizeRoutePrefix(raw) {
  const s = trimmed(raw).replace(/\/+$/, "");
  if (!s || s === "auto" || s === "/") return "";
  return s.startsWith("/") ? s : `/${s}`;
}

function resolveChannelBridgeHeaders(ctx) {
  const extra = {};
  const cfg = isObject(ctx.config) ? ctx.config : {};
  const cfgRoute = normalizeRoutePrefix(cfg.route);
  if (cfgRoute) {
    extra["X-Async-Route"] = cfgRoute;
  } else {
    const rawBase = trimmed(ctx.baseUrl).replace(/\/+$/, "");
    const parsed = rawBase ? parseHTTPURL(rawBase) : null;
    const baseRoute = parsed ? normalizeRoutePrefix(parsed.pathname) : "";
    if (baseRoute) {
      extra["X-Async-Route"] = baseRoute;
    }
  }
  const cfgOrigin = trimmed(cfg.upstreamOrigin);
  if (cfgOrigin) {
    extra["X-Upstream-Origin"] = cfgOrigin;
  }
  const bridgeTok = trimmed(cfg.bridgeToken);
  if (bridgeTok) {
    extra["X-Bridge-Token"] = bridgeTok;
  }
  return extra;
}

function buildBridgeSubmitDescriptor(ctx, normalizedBody) {
  const fileParts = [];
  let partIdx = 0;

  function rewriteNode(val) {
    if (isObject(val) && val.__aigate_file_ref__) {
      const partName = "f" + partIdx++;
      fileParts.push({
        name: partName,
        fileRef: val.__aigate_file_ref__,
        filename: val.filename || "image.png",
      });
      return "__aigate_part__:" + partName;
    }
    if (Array.isArray(val)) {
      return val.map(rewriteNode);
    }
    if (isObject(val)) {
      const copy = {};
      for (const k of Object.keys(val)) {
        copy[k] = rewriteNode(val[k]);
      }
      return copy;
    }
    return val;
  }

  const cleanPayload = rewriteNode(normalizedBody);
  if (ctx.upstreamModel && ctx.upstreamModel !== cleanPayload.model) {
    cleanPayload.model = ctx.upstreamModel;
  }

  const submitUrl = endpoint(ctx, BRIDGE_SUBMIT_PATH);
  const channelHeaders = resolveChannelBridgeHeaders(ctx);
  if (fileParts.length > 0) {
    return {
      url: submitUrl,
      method: "POST",
      headers: {
        ...authHeaders(ctx),
        ...channelHeaders,
      },
      bodyType: "multipart",
      parts: [{name: "__payload", value: JSON.stringify(cleanPayload)}].concat(fileParts),
    };
  }

  return {
    url: submitUrl,
    method: "POST",
    headers: {
      ...authHeaders(ctx),
      "Content-Type": "application/json",
      Accept: "application/json",
      ...channelHeaders,
    },
    body: cleanPayload,
  };
}

function statusName(value) {
  const s = trimmed(value).toLowerCase();
  const map = {
    queued: "QUEUED",
    pending: "QUEUED",
    submitted: "QUEUED",
    in_progress: "IN_PROGRESS",
    processing: "IN_PROGRESS",
    running: "IN_PROGRESS",
    completed: "SUCCESS",
    succeeded: "SUCCESS",
    success: "SUCCESS",
    failed: "FAILURE",
    error: "FAILURE",
    cancelled: "FAILURE",
    canceled: "FAILURE",
  };
  return Object.prototype.hasOwnProperty.call(map, s) ? map[s] : "UNKNOWN";
}

function sanitizeErrorText(text) {
  if (typeof text !== "string" || !text.trim()) return "Image generation failed";
  return text
    .replace(/\s*\(request id:\s*[A-Za-z0-9_-]{8,80}\)/gi, "")
    .replace(/https?:\/\/[^\s\x22\x27<>]+/gi, "[url]")
    .slice(0, 500);
}

function extractImageEntries(dataObj) {
  if (!isObject(dataObj) || !Array.isArray(dataObj.data)) return [];
  const out = [];
  for (const item of dataObj.data) {
    if (isObject(item) && typeof item.url === "string" && item.url.trim()) {
      const entry = {url: item.url.trim()};
      if (typeof item.revised_prompt === "string" && item.revised_prompt.trim()) {
        entry.revised_prompt = item.revised_prompt.trim();
      }
      if (typeof item.mime_type === "string" && item.mime_type.trim()) {
        entry.mime_type = item.mime_type.trim();
      }
      if (typeof item.format === "string" && item.format.trim()) {
        entry.format = item.format.trim();
      }
      if (typeof item.layer_index === "number") {
        entry.layer_index = item.layer_index;
      }
      if (typeof item.layer_name === "string" && item.layer_name.trim()) {
        entry.layer_name = item.layer_name.trim();
      }
      out.push(entry);
    }
  }
  return out;
}

export const native = {
  submitTask(ctx) {
    const raw = decodeMultipartOrJson(ctx.body);
    const normalized = normalizeImageRequestBody(raw, "");
    const hasRef = Boolean(
      normalized.image ||
      normalized.images ||
      normalized.image_url ||
      normalized.reference_images ||
      normalized.file ||
      normalized.files ||
      normalized.file_url ||
      normalized.video ||
      normalized.video_url ||
      normalized.youtube_url
    );
    return {
      kind: "submit",
      model: normalized.model,
      action: hasRef ? "edit" : "generate",
      requestBody: normalized,
    };
  },
  taskSubmitted(ctx, task) {
    return {
      id: task.task_id,
      object: "image.task",
      model: ctx.model || (isObject(task.data) && task.data.model) || "",
      status: "queued",
      progress: "0%",
      created_at: (isObject(task.data) && task.data.created_at) || Math.floor(Date.now() / 1000),
    };
  },
  taskStatus(ctx, task) {
    const statusMap = {
      NOT_START: "queued",
      SUBMITTED: "queued",
      QUEUED: "queued",
      IN_PROGRESS: "in_progress",
      SUCCESS: "completed",
      FAILURE: "failed",
    };
    const data = isObject(task.data) ? task.data : {};
    const out = {
      id: task.task_id,
      object: "image.task",
      model: task.model || data.model || "",
      status: statusMap[task.status] || "in_progress",
      progress: task.status === "SUCCESS" || task.status === "FAILURE" ? "100%" : task.progress || "10%",
    };
    if (data.created_at !== undefined) out.created_at = data.created_at;
    if (data.completed_at !== undefined) out.completed_at = data.completed_at;
    if (task.status === "SUCCESS") {
      out.data = extractImageEntries(data);
      if (isObject(data.usage)) {
        out.usage = data.usage;
      }
    } else if (task.status === "FAILURE") {
      const errObj = isObject(data.error) ? data.error : {};
      out.error = {
        code: trimmed(errObj.code) || "image_generation_failed",
        message: sanitizeErrorText(task.fail_reason || errObj.message || "Image generation failed"),
      };
    }
    return out;
  },
};

function nonNegInt(v) {
  const n = Number(v);
  return Number.isFinite(n) && n > 0 ? Math.floor(n) : 0;
}

function estimateSubmitTokenFacts(body, n) {
  const b = isObject(body) ? body : {};
  const hasRef = Boolean(
    b.image ||
    b.images ||
    b.image_url ||
    b.reference_images ||
    b.file ||
    b.files ||
    b.file_url
  );
  const qual = trimmed(b.quality).toLowerCase();
  const perImageOut = qual === "low" ? 272 : (qual === "medium" ? 1056 : 1809);
  const promptText = trimmed(b.prompt);
  const estText = Math.max(32, Math.ceil(promptText.length / 2)) * n;
  return {
    text_tokens: estText,
    image_input_tokens: hasRef ? 1500 : 0,
    cached_image_tokens: 0,
    cached_text_tokens: 0,
    output_tokens: perImageOut * n,
  };
}

function extractCompleteTokenFacts(usageObj) {
  if (!isObject(usageObj)) {
    return {
      text_tokens: 0,
      image_input_tokens: 0,
      cached_image_tokens: 0,
      cached_text_tokens: 0,
      output_tokens: 0,
    };
  }
  const totalIn = nonNegInt(usageObj.input_tokens !== undefined ? usageObj.input_tokens : usageObj.prompt_tokens);
  const totalOut = nonNegInt(usageObj.output_tokens !== undefined ? usageObj.output_tokens : usageObj.completion_tokens);
  if (totalIn === 0 && totalOut === 0) {
    return {
      text_tokens: 0,
      image_input_tokens: 0,
      cached_image_tokens: 0,
      cached_text_tokens: 0,
      output_tokens: 0,
    };
  }
  const det = isObject(usageObj.input_tokens_details)
    ? usageObj.input_tokens_details
    : (isObject(usageObj.prompt_tokens_details) ? usageObj.prompt_tokens_details : {});
  const rawImg = Math.min(totalIn, nonNegInt(det.image_tokens));
  const rawCached = Math.min(totalIn, nonNegInt(det.cached_tokens));
  const cachedDet = isObject(det.cached_tokens_details) ? det.cached_tokens_details : {};
  const imgCached = Math.min(rawImg, rawCached, nonNegInt(cachedDet.image_tokens));
  const textCached = Math.max(0, Math.min(totalIn - rawImg, rawCached - imgCached));
  const imgUncached = Math.max(0, rawImg - imgCached);
  const textUncached = Math.max(0, totalIn - rawImg - textCached);
  return {
    text_tokens: textUncached,
    image_input_tokens: imgUncached,
    cached_image_tokens: imgCached,
    cached_text_tokens: textCached,
    output_tokens: totalOut,
  };
}

export function buildSubmitRequest(ctx) {
  const model = requiredString(ctx.upstreamModel || ctx.model, "model");
  const normalized = normalizeImageRequestBody(ctx.requestBody || {}, model);
  return buildBridgeSubmitDescriptor(ctx, normalized);
}

export function parseSubmitResponse(ctx, response) {
  const status = isObject(response) ? (response.statusCode !== undefined ? response.statusCode : response.status) : 200;
  if (Number.isInteger(status) && (status < 200 || status >= 300)) {
    throw new Error("Async image service returned HTTP " + status);
  }
  const body = isObject(response) && isObject(response.body) ? response.body : response;
  if (!isObject(body)) throw new Error("Invalid async image submission response");
  const taskId = trimmed(body.id || body.task_id);
  if (!taskId) throw new Error("Async image service did not return a task id");
  const reqBody = ctx.requestBody || {};
  const countN = parseCountN(reqBody.n);
  const usage = {
    image_count: countN,
    resolution_tier: detectResolutionTier(reqBody, ctx.upstreamModel || ctx.model),
    ...estimateSubmitTokenFacts(reqBody, countN),
  };
  return {
    taskId,
    taskData: body,
    state: {aigate_image: {usage}},
  };
}

export function buildQueryRequest(ctx) {
  const taskId = requiredString(ctx.taskId, "taskId");
  const queryPath = ctx.upstream && ctx.upstream.kind === "new_api"
    ? "/v1/images/tasks/" + encodeURIComponent(taskId)
    : BRIDGE_QUERY_PREFIX + encodeURIComponent(taskId);
  return {
    url: endpoint(ctx, queryPath),
    method: "GET",
    headers: {...authHeaders(ctx), Accept: "application/json"},
  };
}

export function parseTaskResult(ctx, value, response) {
  const httpStatus = isObject(response) ? (response.status !== undefined ? response.status : response.statusCode) : 200;
  if (Number.isInteger(httpStatus) && (httpStatus < 200 || httpStatus >= 300)) {
    throw new Error("Async image query returned HTTP " + httpStatus);
  }
  if (!isObject(value)) {
    return {status: "UNKNOWN", reason: "Invalid task payload"};
  }
  const status = statusName(value.status);
  const result = {status, taskData: value, state: ctx.state};
  if (typeof value.progress === "string" && /^\d{1,3}%$/.test(value.progress)) {
    result.progress = status === "SUCCESS" || status === "FAILURE" ? "100%" : value.progress;
  }
  if (status === "FAILURE") {
    const errObj = isObject(value.error) ? value.error : {};
    result.reason = sanitizeErrorText(errObj.message || value.message || "Image generation failed");
  }
  return result;
}

export function extractUsage(ctx) {
  const body = ctx.requestBody || {};
  const countN = parseCountN(body.n);
  return {
    image_count: countN,
    resolution_tier: detectResolutionTier(body, ctx.upstreamModel || ctx.model),
    ...estimateSubmitTokenFacts(body, countN),
  };
}

export function extractUsageOnSubmit(ctx) {
  return extractUsage(ctx);
}

export function extractUsageOnComplete(task, result, data) {
  const stored =
    isObject(task) && isObject(task.state) && isObject(task.state.aigate_image) && isObject(task.state.aigate_image.usage)
      ? task.state.aigate_image.usage
      : {image_count: 1, resolution_tier: "1k"};
  const tier = stored.resolution_tier || "1k";
  if (result && result.status === "FAILURE") {
    return {
      image_count: 0,
      resolution_tier: tier,
      text_tokens: 0,
      image_input_tokens: 0,
      cached_image_tokens: 0,
      cached_text_tokens: 0,
      output_tokens: 0,
    };
  }
  const snap = isObject(data) ? data : (isObject(task) && isObject(task.data) ? task.data : {});
  const items = extractImageEntries(snap);
  const reqN = Math.max(1, Number(stored.image_count || snap.requested_n || 1));
  const rawCount =
    Number.isInteger(snap.image_count) && snap.image_count > 0
      ? snap.image_count
      : (items.length > 0 ? items.length : reqN);
  return {
    image_count: Math.min(rawCount, reqN),
    resolution_tier: tier,
    ...extractCompleteTokenFacts(snap.usage),
  };
}
