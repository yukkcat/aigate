import { ref } from "vue";
import zhCN from "./zh-CN.js";
import zhTW from "./zh-TW.js";
import en from "./en.js";
import ja from "./ja.js";
import ko from "./ko.js";
import fr from "./fr.js";
import de from "./de.js";
import ru from "./ru.js";
import vi from "./vi.js";

const STORAGE_KEY = "aigate-locale";

export const LOCALE_LIST = [
  { code: "zh-CN", label: "简体中文", short: "简" },
  { code: "zh-TW", label: "繁體中文", short: "繁" },
  { code: "en", label: "English", short: "EN" },
  { code: "ja", label: "日本語", short: "JA" },
  { code: "ko", label: "한국어", short: "KO" },
  { code: "fr", label: "Français", short: "FR" },
  { code: "de", label: "Deutsch", short: "DE" },
  { code: "ru", label: "Русский", short: "RU" },
  { code: "vi", label: "Tiếng Việt", short: "VI" },
];

const MESSAGES = {
  "zh-CN": zhCN,
  "zh-TW": zhTW,
  en,
  ja,
  ko,
  fr,
  de,
  ru,
  vi,
};

export function matchLocaleTag(tag) {
  if (!tag || typeof tag !== "string") return undefined;
  const lower = tag.trim().toLowerCase().replace(/_/g, "-");
  if (!lower) return undefined;
  if (lower === "zh-tw" || lower === "zh-hk" || lower === "zh-mo" || lower.startsWith("zh-hant")) {
    return "zh-TW";
  }
  if (lower === "zh" || lower.startsWith("zh-")) {
    return "zh-CN";
  }
  const primary = lower.split("-")[0];
  return Object.prototype.hasOwnProperty.call(MESSAGES, primary) ? primary : undefined;
}

function detectInitialLocale() {
  try {
    const saved = localStorage.getItem(STORAGE_KEY);
    if (saved) {
      const m = matchLocaleTag(saved);
      if (m) return m;
    }
  } catch (e) {}
  try {
    const langs = Array.isArray(navigator.languages) && navigator.languages.length
      ? navigator.languages
      : (navigator.language ? [navigator.language] : []);
    for (let i = 0; i < langs.length; i++) {
      const m = matchLocaleTag(langs[i]);
      if (m) return m;
    }
  } catch (e) {}
  return "en";
}

export const locale = ref(detectInitialLocale());

function syncHtmlLang(loc) {
  try {
    document.documentElement.lang = loc;
  } catch (e) {}
}
syncHtmlLang(locale.value);

export function setLocale(next) {
  const clean = matchLocaleTag(next) || "en";
  locale.value = clean;
  syncHtmlLang(clean);
  try {
    localStorage.setItem(STORAGE_KEY, clean);
  } catch (e) {}
}

export function getLocaleMeta(code = locale.value) {
  return LOCALE_LIST.find((item) => item.code === code) || LOCALE_LIST[2];
}

function resolvePath(obj, path) {
  const parts = path.split(".");
  let cur = obj;
  for (let i = 0; i < parts.length; i++) {
    if (cur == null || typeof cur !== "object") return undefined;
    cur = cur[parts[i]];
  }
  return typeof cur === "string" ? cur : undefined;
}

export function t(key, params) {
  const dict = MESSAGES[locale.value] || en;
  let tpl = resolvePath(dict, key) ?? resolvePath(en, key) ?? resolvePath(zhCN, key) ?? key;
  if (params && typeof params === "object") {
    for (const [k, v] of Object.entries(params)) {
      tpl = tpl.replaceAll(`{${k}}`, String(v ?? ""));
    }
  }
  return tpl;
}
