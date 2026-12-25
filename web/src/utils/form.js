export const INVALID_KEY_RE = /[^\x21-\x7e]/;

export function hasInvalidKeyChars(raw) {
  const s = String(raw || "").trim();
  return Boolean(s && INVALID_KEY_RE.test(s));
}

export function sanitizeKeyValue(raw) {
  return String(raw || "").trim().replace(/^bearer\s+/i, "").replace(/[^\x21-\x7e]+/g, "");
}

export function serializeModelMap(mm) {
  if (!mm || typeof mm !== "object") return "";
  return Object.entries(mm)
    .filter(([k, v]) => k && v)
    .map(([k, v]) => `${k}=${v}`)
    .join(", ");
}

export function parseModelMapStr(raw) {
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

export function parseStatusListStr(raw) {
  const out = [];
  for (const seg of String(raw || "").split(/[,;\s，；]+/)) {
    const n = Math.floor(Number(seg.trim()));
    if (Number.isFinite(n) && n >= 400 && n <= 599 && !out.includes(n)) {
      out.push(n);
    }
  }
  return out;
}

export function normalizeLbMode(raw) {
  const clean = String(raw || "").trim().toLowerCase().replace(/-/g, "_");
  if (clean === "weighted" || clean === "weight") return "weighted";
  if (clean === "round_robin" || clean === "rr" || clean === "roundrobin") return "round_robin";
  return "slot";
}

export function clampPoolWeight(val) {
  const n = Math.floor(Number(val));
  if (!Number.isFinite(n) || n < 1) return 1;
  return Math.min(100, n);
}
