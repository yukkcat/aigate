// AIGate Unified Video Task Plugin for New-API (API v1)
//
// Exposes OpenAI-standard asynchronous video endpoints:
//   POST /v1/videos
//   GET  /v1/videos/:task_id
//   GET  /v1/videos/:task_id/content
//
// Features:
// 1. Inbound local multipart file & Data-URL / Base64 bridging via AIGate `/relay` (R2 or local `/f/*`).
// 2. Automatic 24h R2 / local `/f/*` video URL solidification & upstream domain scrubbing when routed via AIGate
//    (e.g. Base URL `http://127.0.0.1:18787/openai`), so `task.Data` never stores raw upstream middleman URLs.
// 3. Full HTTP Range (`206 Partial Content`) byte-streaming support on `/v1/videos/:task_id/content`.

const MAX_IMAGE_BYTES = 30 * 1024 * 1024;
const MAX_VIDEO_BYTES = 100 * 1024 * 1024;
const MAX_AUDIO_BYTES = 20 * 1024 * 1024;
const MAX_TOTAL_UPLOAD_BYTES = 100 * 1024 * 1024;

const DEFAULT_MODELS = [
  "sora-2",
  "sora-2-pro",
  "veo-3",
  "veo-3-fast",
];

const USAGE_SCHEMA = {
  seconds: {
    type: "number",
    unit: "second",
    description: {en: "Generated video duration in seconds", zh: "生成视频时长（秒）"},
  },
  resolution: {
    enum: ["480p", "720p", "1080p", "4k"],
    enumLabels: {
      "480p": {en: "480P", zh: "480P"},
      "720p": {en: "720P", zh: "720P"},
      "1080p": {en: "1080P", zh: "1080P"},
      "4k": {en: "4K", zh: "4K"},
    },
    description: {en: "Output video resolution", zh: "输出视频分辨率档位"},
  },
};

export const meta = {
  apiVersion: 1,
  key: "aigate-async-video",
  name: {
    en: "AIGate Async Video",
    zh: "AIGate 异步视频",
  },
  icon: "Sora.Color",
  description: {
    en: "Unified OpenAI /v1/videos async video tasks and media relay via AIGate",
    zh: "通过 AIGate 提供统一 OpenAI /v1/videos 异步视频、参考图直传与自动退费",
  },
  version: "1.0.1",
  website: "https://github.com/yukkcat/aigate",
  author: {name: "AIGate", url: "https://github.com/yukkcat/aigate"},
  baseUrl: "http://127.0.0.1:18787/openai",
  models: DEFAULT_MODELS,
  allowedHosts: ["127.0.0.1", "127.0.0.1:18787"],
  upstreams: ["vendor", "new_api"],
  fetchMode: "per_task",
  auth: "api_key",
  usageSchema: USAGE_SCHEMA,
  protocols: ["openai_video"],
  routes: [
    {method: "POST", path: "/v1/videos", type: "submit", decode: "submitTask", render: "taskSubmitted"},
    {method: "GET", path: "/v1/videos/:task_id", type: "query", render: "taskStatus"},
  ],
  keyHint: {
    en: "Upstream channel API key",
    zh: "填写对应上游视频渠道密钥",
  },
  channelConfig: {
    type: "object",
    properties: {
      relayUrl: {
        type: "string",
        format: "url",
        title: {en: "AIGate Relay URL (Optional)", zh: "AIGate /relay 桥接地址 (可选)"},
        description: {
          en: "Optional AIGate /relay endpoint (e.g. https://media.example.com/relay) to convert local uploads or Base64 references into public R2 URLs before submitting.",
          zh: "可选：填写 AIGate 的 /relay 地址（如 https://media.example.com/relay），自动将本地上传文件或 Base64 参考帧落盘为 R2 外链后再提交给仅支持 JSON URL 的上游。",
        },
      },
      bridgeToken: {
        type: "string",
        title: {en: "AIGate BRIDGE_SECRET (Optional)", zh: "网关 BRIDGE_SECRET (可选)"},
        description: {
          en: "Required when relayUrl or upstreamOrigin override is configured.",
          zh: "配置 relayUrl 或动态 X-Upstream-Origin 覆盖时填写（对应 AIGate 的 BRIDGE_SECRET）。",
        },
      },
      upstreamOrigin: {
        type: "string",
        format: "url",
        title: {en: "Upstream Origin Override (Optional)", zh: "动态上游地址覆盖 (可选)"},
        description: {
          en: "Optional upstream origin forwarded as X-Upstream-Origin.",
          zh: "可选：透传给 AIGate 的 X-Upstream-Origin（留空则使用 AIGate 渠道默认主备上游）。",
        },
      },
    },
  },
};

function isObject(v) {
  return v !== null && typeof v === "object" && !Array.isArray(v);
}

function trimmed(v) {
  return typeof v === "string" ? v.trim() : "";
}

function requiredString(v, name) {
  const s = trimmed(v);
  if (!s) throw new Error(name + " must be a non-empty string");
  return s;
}

function parseHTTPURL(raw) {
  const match = /^(https?:)\/\/([^/?#\s]+)(\/[^?#\s]*)?(\?[^#\s]*)?(#.*)?$/i.exec(raw);
  if (!match) return null;
  const protocol = match[1].toLowerCase();
  const authority = match[2];
  const pathname = (match[3] || "").replace(/\/+$/, "");
  if (authority.indexOf("@") !== -1) return null;
  return {
    protocol,
    origin: protocol + "//" + authority,
    base: protocol + "//" + authority + pathname,
  };
}

function channelBase(ctx) {
  const raw = requiredString(ctx.baseUrl || "http://127.0.0.1:18787/openai", "baseUrl").replace(/\/+$/, "");
  const parsed = parseHTTPURL(raw);
  if (!parsed) throw new Error("Channel base URL is invalid");
  return parsed.base;
}

function authHeaders(ctx) {
  const key = (trimmed(ctx.apiKey) || trimmed(ctx.authHeader)).replace(/^Bearer(?:\s+|$)/i, "").trim();
  if (!key) throw new Error("Channel API key is required");
  const out = {Authorization: "Bearer " + key};
  const cfg = isObject(ctx.config) ? ctx.config : {};
  if (trimmed(cfg.upstreamOrigin)) out["X-Upstream-Origin"] = trimmed(cfg.upstreamOrigin);
  if (trimmed(cfg.bridgeToken)) out["X-Bridge-Token"] = trimmed(cfg.bridgeToken);
  return out;
}

function detectResolution(body) {
  const raw = trimmed(body.resolution || body.size).toLowerCase();
  if (raw.indexOf("4k") !== -1 || raw.indexOf("2160") !== -1) return "4k";
  if (raw.indexOf("1080") !== -1) return "1080p";
  if (raw.indexOf("480") !== -1) return "480p";
  return "720p";
}

function detectSeconds(body) {
  const n = Number(body.seconds !== undefined ? body.seconds : body.duration);
  return Number.isFinite(n) && n > 0 ? Math.min(120, Math.max(1, Math.round(n))) : 5;
}

function sanitizeErrorText(text) {
  if (typeof text !== "string" || !text.trim()) return "Video generation failed";
  return text
    .replace(/\s*\(request id:\s*[A-Za-z0-9_-]{8,80}\)/gi, "")
    .replace(/https?:\/\/[^\s\x22\x27<>]+/gi, "[url]")
    .slice(0, 500);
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
  for (const f of files) {
    const size = Number(f.size || 0);
    const field = String(f.field || "input_reference").replace(/\[\]$/, "");
    const mime = trimmed(f.mimeType).toLowerCase();
    const maxSingle = mime.indexOf("video/") === 0 ? MAX_VIDEO_BYTES : (mime.indexOf("audio/") === 0 ? MAX_AUDIO_BYTES : MAX_IMAGE_BYTES);
    if (size > maxSingle) throw new Error("Uploaded file exceeds single-file size limit");
    totalBytes += size;
    if (totalBytes > MAX_TOTAL_UPLOAD_BYTES) throw new Error("Total uploaded files cannot exceed 100 MB");
    const marker = {
      __aigate_file_ref__: f.ref,
      filename: f.filename || "ref.bin",
      mimeType: f.mimeType || "application/octet-stream",
    };
    if (Array.isArray(out[field])) {
      out[field].push(marker);
    } else if (out[field] !== undefined) {
      out[field] = [out[field], marker];
    } else {
      out[field] = marker;
    }
  }
  return out;
}

export const native = {
  submitTask(ctx) {
    const raw = decodeMultipartOrJson(ctx.body);
    const model = requiredString(raw.model, "model");
    return {
      kind: "submit",
      model,
      action: "generate",
      requestBody: raw,
    };
  },
  taskSubmitted(ctx, task) {
    return {
      id: task.task_id,
      object: "video",
      model: ctx.model || "",
      status: "queued",
      progress: 0,
      created_at: Math.floor(Date.now() / 1000),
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
      object: "video",
      model: task.model || data.model || "",
      status: statusMap[task.status] || "in_progress",
      progress: task.status === "SUCCESS" || task.status === "FAILURE" ? 100 : (Number(String(task.progress || "0").replace("%", "")) || 0),
    };
    if (task.status === "SUCCESS") {
      out.url = "/v1/videos/" + encodeURIComponent(task.task_id) + "/content";
    } else if (task.status === "FAILURE") {
      out.error = {
        code: "video_generation_failed",
        message: sanitizeErrorText(task.fail_reason || (isObject(data.error) && data.error.message) || "Video generation failed"),
      };
    }
    return out;
  },
};

export const protocols = {
  openai_video: {
    decodeRequest(ctx) {
      const raw = decodeMultipartOrJson(ctx.body);
      const model = requiredString(ctx.model || raw.model, "model");
      raw.model = model;
      return {
        kind: "submit",
        model,
        action: raw.input_reference || raw.image || raw.image_url ? "image_to_video" : "text_to_video",
        requestBody: raw,
      };
    },
    render(ctx, task) {
      return native.taskStatus(ctx, task);
    },
  },
};

export function buildSubmitRequest(ctx) {
  const cfg = isObject(ctx.config) ? ctx.config : {};
  const targetSubmitUrl = channelBase(ctx) + "/v1/videos";
  const body = Object.assign({}, ctx.requestBody || {});
  if (ctx.upstreamModel) body.model = ctx.upstreamModel;

  const fileParts = [];
  let hasDataUri = false;
  let partIdx = 0;

  function scanAndRewrite(val) {
    if (isObject(val) && val.__aigate_file_ref__) {
      const partName = "f" + partIdx++;
      fileParts.push({name: partName, fileRef: val.__aigate_file_ref__, filename: val.filename || "ref.bin"});
      return "__aigate_part__:" + partName;
    }
    if (typeof val === "string" && /^data:[a-z0-9.+-]+\/[a-z0-9.+-]+;base64,/i.test(val.trim())) {
      hasDataUri = true;
      return val;
    }
    if (Array.isArray(val)) return val.map(scanAndRewrite);
    if (isObject(val)) {
      const next = {};
      for (const k of Object.keys(val)) next[k] = scanAndRewrite(val[k]);
      return next;
    }
    return val;
  }

  const rewritten = scanAndRewrite(body);
  const relayUrl = trimmed(cfg.relayUrl);
  const bridgeTok = trimmed(cfg.bridgeToken);

  if ((fileParts.length > 0 || hasDataUri) && relayUrl && bridgeTok) {
    const hdrs = Object.assign({}, authHeaders(ctx), {
      "X-Bridge-Token": bridgeTok,
      "X-Target-Url": targetSubmitUrl,
    });
    if (fileParts.length > 0) {
      return {
        url: relayUrl,
        method: "POST",
        headers: hdrs,
        bodyType: "multipart",
        parts: [{name: "__payload", value: JSON.stringify(rewritten)}].concat(fileParts),
      };
    }
    return {
      url: relayUrl,
      method: "POST",
      headers: Object.assign(hdrs, {"Content-Type": "application/json", Accept: "application/json"}),
      body: rewritten,
    };
  }

  if (fileParts.length > 0) {
    const directParts = [];
    for (const k of Object.keys(body)) {
      const v = body[k];
      if (isObject(v) && v.__aigate_file_ref__) {
        directParts.push({name: k, fileRef: v.__aigate_file_ref__, filename: v.filename || "ref.bin"});
      } else if (Array.isArray(v)) {
        const hasFileItem = v.some((item) => isObject(item) && item.__aigate_file_ref__);
        if (hasFileItem) {
          for (const item of v) {
            if (isObject(item) && item.__aigate_file_ref__) {
              directParts.push({name: k, fileRef: item.__aigate_file_ref__, filename: item.filename || "ref.bin"});
            } else if (item !== undefined && item !== null) {
              directParts.push({name: k, value: typeof item === "string" ? item : JSON.stringify(item)});
            }
          }
        } else {
          directParts.push({name: k, value: JSON.stringify(v)});
        }
      } else if (v !== undefined && v !== null) {
        directParts.push({name: k, value: typeof v === "string" ? v : JSON.stringify(v)});
      }
    }
    return {
      url: targetSubmitUrl,
      method: "POST",
      headers: authHeaders(ctx),
      bodyType: "multipart",
      parts: directParts,
    };
  }

  return {
    url: targetSubmitUrl,
    method: "POST",
    headers: Object.assign({}, authHeaders(ctx), {"Content-Type": "application/json", Accept: "application/json"}),
    body,
  };
}

export function parseSubmitResponse(ctx, response) {
  const status = isObject(response) ? (response.statusCode !== undefined ? response.statusCode : response.status) : 200;
  if (Number.isInteger(status) && (status < 200 || status >= 300)) {
    throw new Error("Upstream video service returned HTTP " + status);
  }
  const body = isObject(response) && isObject(response.body) ? response.body : response;
  const taskId = isObject(body) ? trimmed(body.id || body.task_id) : "";
  if (!taskId) throw new Error("Upstream video service did not return a task id");
  const reqBody = ctx.requestBody || {};
  return {
    taskId,
    taskData: body,
    state: {
      aigate_video: {
        seconds: detectSeconds(reqBody),
        resolution: detectResolution(reqBody),
      },
    },
  };
}

export function buildQueryRequest(ctx) {
  const taskId = requiredString(ctx.taskId, "taskId");
  return {
    url: channelBase(ctx) + "/v1/videos/" + encodeURIComponent(taskId),
    method: "GET",
    headers: Object.assign({}, authHeaders(ctx), {Accept: "application/json"}),
  };
}

function findDirectVideoUrl(obj) {
  if (!isObject(obj)) return "";
  for (const k of ["video_url", "download_url", "mp4_url", "url"]) {
    const s = trimmed(obj[k]);
    if (/^https?:\/\//i.test(s)) return s;
  }
  if (isObject(obj.output)) {
    const ou = findDirectVideoUrl(obj.output);
    if (ou) return ou;
  }
  if (Array.isArray(obj.data) && obj.data.length > 0 && isObject(obj.data[0])) {
    const du = findDirectVideoUrl(obj.data[0]);
    if (du) return du;
  }
  return "";
}

export function parseTaskResult(ctx, value, response) {
  const httpStatus = isObject(response) ? (response.status !== undefined ? response.status : response.statusCode) : 200;
  if (Number.isInteger(httpStatus) && (httpStatus < 200 || httpStatus >= 300)) {
    throw new Error("Video task poll returned HTTP " + httpStatus);
  }
  if (!isObject(value)) return {status: "UNKNOWN", reason: "Invalid video task payload"};
  const rawSt = trimmed(value.status).toLowerCase();
  const statusMap = {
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
  const status = statusMap[rawSt] || "IN_PROGRESS";
  // Store only sanitized metadata + AIGate's solidified 24h R2/local URL inside taskData
  const directUrl = status === "SUCCESS" ? findDirectVideoUrl(value) : "";
  const cleanData = {
    id: trimmed(value.id || ctx.taskId),
    status: rawSt,
    solidified_url: directUrl,
  };
  const out = {status, taskData: cleanData, state: ctx.state};
  if (status === "SUCCESS" || status === "FAILURE") {
    out.progress = "100%";
  } else if (value.progress !== undefined && value.progress !== null && value.progress !== "") {
    const numProg = Number(String(value.progress).replace("%", "").trim());
    if (Number.isFinite(numProg)) {
      out.progress = Math.max(0, Math.min(100, Math.round(numProg))) + "%";
    }
  }
  if (status === "FAILURE") {
    const errObj = isObject(value.error) ? value.error : {};
    out.reason = sanitizeErrorText(errObj.message || value.message || "Video generation failed");
  }
  return out;
}

export function listArtifacts(task) {
  return task && task.status === "SUCCESS" ? [{key: "video", type: "video"}] : [];
}

export function buildContentRequest(ctx) {
  if (ctx.artifactKey && ctx.artifactKey !== "video") {
    throw new Error("artifact_not_found");
  }
  const taskId = requiredString(ctx.upstreamTaskId || ctx.taskId, "taskId");
  const data = isObject(ctx.taskData) ? ctx.taskData : {};
  const rangeHdrs = {};
  if (isObject(ctx.headers)) {
    if (trimmed(ctx.headers.range || ctx.headers.Range)) {
      rangeHdrs.Range = trimmed(ctx.headers.range || ctx.headers.Range);
    }
    if (trimmed(ctx.headers["if-range"] || ctx.headers["If-Range"])) {
      rangeHdrs["If-Range"] = trimmed(ctx.headers["if-range"] || ctx.headers["If-Range"]);
    }
  }
  const baseStr = channelBase(ctx);
  const parsedBase = parseHTTPURL(baseStr);
  const solidUrl = trimmed(data.solidified_url);
  if (solidUrl && /^https?:\/\//i.test(solidUrl)) {
    const parsedSolid = parseHTTPURL(solidUrl);
    // Only fetch solidified_url directly when it matches channel origin (permitted by allowedHosts);
    // otherwise stream through AIGate `/v1/videos/:id/content` so external CDNs/R2 never hit host-allowlist errors.
    if (parsedBase && parsedSolid && parsedSolid.origin === parsedBase.origin) {
      return {
        url: solidUrl,
        method: "GET",
        headers: rangeHdrs,
      };
    }
  }
  return {
    url: baseStr + "/v1/videos/" + encodeURIComponent(taskId) + "/content",
    method: "GET",
    headers: Object.assign({}, authHeaders(ctx), rangeHdrs),
  };
}

export function extractUsage(ctx) {
  const body = ctx.requestBody || {};
  return {
    seconds: detectSeconds(body),
    resolution: detectResolution(body),
  };
}

export function extractUsageOnSubmit(ctx) {
  return extractUsage(ctx);
}

export function extractUsageOnComplete(task, result) {
  const stored =
    isObject(task) && isObject(task.state) && isObject(task.state.aigate_video)
      ? task.state.aigate_video
      : {seconds: 5, resolution: "720p"};
  if (result && result.status === "FAILURE") {
    return {seconds: 0, resolution: stored.resolution || "720p"};
  }
  return {
    seconds: stored.seconds || 5,
    resolution: stored.resolution || "720p",
  };
}
