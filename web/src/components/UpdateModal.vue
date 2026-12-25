<script setup>
import { ref, computed, watch, onBeforeUnmount } from "vue";
import CustomSelect from "./CustomSelect.vue";
import { store, BOOT_VERSION, BOOT_IMAGE_REPO, buildUrl, toast } from "../state/store";
import { t } from "../i18n";

const selectedTag = ref("");
const triggering = ref(false);
const confirmArmed = ref(false);
const manualOpen = ref(false);
const spinningCheck = ref(false);
const job = ref(null);
let pollTimer = null;
let confirmTimer = null;
let reloadTimer = null;
let spinTimer = null;

const info = computed(() => store.updater.info || null);
const currentVer = computed(() => {
  const v = store.data?.buildId || store.data?.version || BOOT_VERSION || info.value?.currentVersion || "";
  return v ? `v${String(v).replace(/^v/i, "")}` : "--";
});
const hasUpdate = computed(() => Boolean(info.value?.ok && info.value?.hasUpdate));
const releases = computed(() => (Array.isArray(info.value?.releases) ? info.value.releases : []));
const selfCap = computed(() => info.value?.selfUpdate || null);
const isSelfUpdateReady = computed(() => Boolean(selfCap.value?.ready));
const isJobActive = computed(() => {
  const st = job.value?.state || "";
  return ["pulling", "preparing", "renaming", "starting_new", "verifying", "draining"].includes(st);
});

const effectiveSelectedTag = computed(() => selectedTag.value || tagOptions.value[0]?.value || "");
const isSameAsCurrent = computed(() => {
  const curKey = semverId(currentVer.value);
  const selKey = semverId(effectiveSelectedTag.value);
  return Boolean(curKey && selKey && curKey === selKey);
});
const isRollbackTarget = computed(() => {
  const curKey = semverId(currentVer.value);
  const selKey = semverId(effectiveSelectedTag.value);
  if (!curKey || !selKey || curKey === selKey) return false;
  return compareSemverDesc(effectiveSelectedTag.value, currentVer.value) > 0;
});

function parseSemverKey(raw) {
  const clean = String(raw || "").trim().replace(/^v/i, "").split("-")[0];
  const parts = clean.split(".");
  if (parts.length !== 3 || parts.some((p) => !/^\d+$/.test(p))) return null;
  return parts.map((p) => Number(p));
}

function semverId(raw) {
  const p = parseSemverKey(raw);
  return p ? p.join(".") : "";
}

function compareSemverDesc(a, b) {
  const pa = parseSemverKey(a);
  const pb = parseSemverKey(b);
  if (pa && pb) {
    for (let i = 0; i < 3; i += 1) {
      if (pb[i] !== pa[i]) return pb[i] - pa[i];
    }
    return 0;
  }
  if (pa) return -1;
  if (pb) return 1;
  return 0;
}

function normalizeTagDisplay(raw) {
  const clean = String(raw || "").trim();
  if (!clean) return "";
  return clean.startsWith("v") || clean.startsWith("V") ? `v${clean.slice(1)}` : `v${clean}`;
}

function formatDateOnly(iso) {
  if (!iso) return "";
  const s = String(iso).trim();
  if (/^\d{4}-\d{2}-\d{2}/.test(s)) return s.slice(0, 10);
  try {
    const d = new Date(s);
    if (!Number.isNaN(d.getTime())) return d.toISOString().slice(0, 10);
  } catch (_) {}
  return s.slice(0, 10);
}

const tagOptions = computed(() => {
  const semverPool = [];
  const seenKey = new Set();
  const addSemver = (raw) => {
    const clean = String(raw || "").trim();
    if (!clean || clean.toLowerCase() === "latest") return;
    const key = semverId(clean);
    if (!key || seenKey.has(key)) return;
    seenKey.add(key);
    semverPool.push(normalizeTagDisplay(clean));
  };

  if (info.value?.latestTag) addSemver(info.value.latestTag);
  for (const r of releases.value) {
    if (r?.tag) addSemver(r.tag);
  }
  const localTags = Array.isArray(info.value?.localTags) ? info.value.localTags : [];
  for (const lt of localTags) {
    addSemver(lt);
  }
  if (currentVer.value && currentVer.value !== "--") {
    addSemver(currentVer.value);
  }

  semverPool.sort(compareSemverDesc);
  const curKey = semverId(currentVer.value);
  const curNorm = currentVer.value && currentVer.value !== "--" ? normalizeTagDisplay(currentVer.value) : "";
  const recent = semverPool.slice(0, 3);
  if (curKey && curNorm && !recent.some((tg) => semverId(tg) === curKey)) {
    if (recent.length >= 3) {
      recent[2] = curNorm;
    } else {
      recent.push(curNorm);
    }
    recent.sort(compareSemverDesc);
  }
  const remoteLatestKey = info.value?.ok ? semverId(info.value.latestTag || info.value.latestVersion) : "";
  const localKeySet = new Set(localTags.map((lt) => semverId(lt)).filter(Boolean));

  if (recent.length > 0) {
    return recent.map((tg) => {
      const key = semverId(tg);
      const badges = [];
      if (remoteLatestKey) {
        if (key === remoteLatestKey) {
          badges.push({ text: "latest", tone: "ok" });
        } else if (
          localKeySet.has(key) &&
          compareSemverDesc(tg, info.value.latestTag || info.value.latestVersion) < 0
        ) {
          badges.push({ text: "local", tone: "info" });
        }
      } else if (localKeySet.has(key) && (!curKey || key !== curKey)) {
        badges.push({ text: "local", tone: "info" });
      }
      if (curKey && key === curKey) {
        badges.push({ text: "current", tone: "muted" });
      }
      return { value: tg, label: tg, badges };
    });
  }

  return [{ value: "latest", label: "latest", badges: [] }];
});

const latestVerDisplay = computed(() => {
  if (info.value?.ok && info.value?.latestVersion) {
    return normalizeTagDisplay(info.value.latestVersion);
  }
  return "--";
});

function classifyChangeLine(rawLine, defaultType = "change") {
  let text = String(rawLine || "").trim();
  if (!text) return null;
  // Strip trailing GitHub auto-release attribution (" by @user in https://...")
  text = text.replace(/\s+by\s+@[\w-]+\s+in\s+https?:\/\/\S+$/i, "").trim();
  // Skip noisy boilerplate or pure release bump commits
  if (
    /^full changelog\s*:/i.test(text) ||
    /^\*\*full changelog\*\*/i.test(text) ||
    /^chore\(release\)\s*:/i.test(text) ||
    /^release\s+v?\d+\.\d+\.\d+/i.test(text)
  ) {
    return null;
  }

  let type = defaultType;
  const conv = text.match(/^([a-zA-Z]+)(?:\([^)]*\))?!?:\s*(.+)$/);
  if (conv) {
    const kind = conv[1].toLowerCase();
    const rest = conv[2].trim();
    if (kind === "feat" || kind === "add" || kind === "feature") {
      type = "feat";
    } else if (kind === "fix" || kind === "bugfix" || kind === "hotfix") {
      type = "fix";
    } else if (kind === "security" || kind === "sec") {
      type = "security";
    } else {
      type = "change";
    }
    text = rest;
  } else if (/^(新增|添加|支持|add|added|new)\b/i.test(text)) {
    type = "feat";
  } else if (/^(修复|修正|解决|fix|fixed)\b/i.test(text)) {
    type = "fix";
  } else if (/^(安全|加固|security|harden)\b/i.test(text)) {
    type = "security";
  }

  // Remove bold prefix labels like "**Web UI**:" only if boilerplate
  if (/^(web ui|cli)\s*:/i.test(text) && /zero-drop-deploy\.sh|self_update_enabled/i.test(text)) {
    return null;
  }
  return text ? { type, text } : null;
}

const CHANGE_TYPE_ORDER = { feat: 0, fix: 1, security: 2, change: 3 };

function sortChangeItems(items) {
  return items
    .map((item, idx) => ({ item, idx }))
    .sort((a, b) => {
      const oa = CHANGE_TYPE_ORDER[a.item.type] ?? 99;
      const ob = CHANGE_TYPE_ORDER[b.item.type] ?? 99;
      return oa !== ob ? oa - ob : a.idx - b.idx;
    })
    .map((x) => x.item);
}

function parseReleaseBodyToItems(body) {
  const raw = String(body || "").replace(/\r\n/g, "\n");
  if (!raw.trim()) return [];
  const items = [];
  let inCode = false;
  let skipSection = false;
  let sectionType = "feat";
  for (const rawLine of raw.split("\n")) {
    const line = rawLine.trim();
    if (line.startsWith("```")) {
      inCode = !inCode;
      continue;
    }
    if (inCode || !line) continue;

    const hMatch = line.match(/^#{1,4}\s+(.+)$/);
    if (hMatch) {
      const heading = hMatch[1].trim().toLowerCase();
      skipSection =
        heading.includes("docker image") ||
        heading.includes("zero-drop upgrade") ||
        heading.includes("new contributors");
      if (/修复|fix|bug/i.test(heading)) {
        sectionType = "fix";
      } else if (/安全|security/i.test(heading)) {
        sectionType = "security";
      } else if (/^(调整|变更|changes|changed|breaking)/i.test(heading)) {
        sectionType = "change";
      } else {
        sectionType = "feat";
      }
      continue;
    }
    if (skipSection) continue;

    const liMatch = line.match(/^[-*]\s+(.+)$/);
    if (liMatch) {
      const parsed = classifyChangeLine(liMatch[1], sectionType);
      if (parsed) items.push(parsed);
      continue;
    }
    if (!line.startsWith("**Full Changelog**")) {
      const parsed = classifyChangeLine(line, sectionType);
      if (parsed) items.push(parsed);
    }
  }
  return sortChangeItems(items);
}

function escapeHtml(s) {
  return String(s || "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function formatEntryHtml(raw) {
  let s = escapeHtml(raw);
  s = s.replace(/`([^`]+)`/g, '<code class="upd-code">$1</code>');
  s = s.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
  s = s.replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/g, '<a href="$2" target="_blank" rel="noopener noreferrer">$1</a>');
  return s;
}

function badgeClassForType(type) {
  if (type === "feat") return "ok";
  if (type === "fix") return "danger";
  if (type === "security") return "warn";
  return "info";
}

function badgeLabelForType(type) {
  if (type === "feat") return t("updater.typeFeat");
  if (type === "fix") return t("updater.typeFix");
  if (type === "security") return t("updater.typeSecurity");
  return t("updater.typeChange");
}

const timelineEntries = computed(() => {
  const curKey = semverId(currentVer.value);
  const remoteLatestKey = info.value?.ok ? semverId(info.value.latestTag || info.value.latestVersion) : "";
  if (releases.value.length === 0) return [];

  return releases.value.slice(0, 3).map((rel, idx) => {
    const tag = normalizeTagDisplay(rel.tag || rel.name || "");
    const key = semverId(tag);
    const items = sortChangeItems(parseReleaseBodyToItems(rel.body));
    return {
      tag,
      date: formatDateOnly(rel.publishedAt),
      htmlUrl: rel.htmlUrl || info.value?.releaseUrl || "",
      isLatest: remoteLatestKey ? key === remoteLatestKey : idx === 0,
      isCurrent: Boolean(curKey && key === curKey),
      items,
    };
  });
});

function selectTimelineTag(tag) {
  if (tagOptions.value.some((o) => o.value === tag)) {
    selectedTag.value = tag;
  }
}

const reasonText = computed(() => {
  const code = selfCap.value?.reasonCode || "disabled";
  if (code === "ok") return "";
  if (code === "weak_password") return t("updater.reasonWeakPassword");
  if (code === "no_socket") return t("updater.reasonNoSocket");
  if (code === "not_host_network") return t("updater.reasonNotHost", { mode: selfCap.value?.networkMode || "bridge" });
  if (code === "not_docker") return t("updater.reasonNotDocker");
  return t("updater.reasonDisabled");
});

const zeroDropCmd = computed(() => {
  const chosen = selectedTag.value || tagOptions.value[0]?.value || "latest";
  const ver = chosen.replace(/^v/i, "");
  const img = `${selfCap.value?.imageRepo || BOOT_IMAGE_REPO || "aigate"}:${chosen}`;
  const cname = selfCap.value?.containerName || "aigate";
  const tagEnv = chosen && chosen !== "latest" ? ` AIGATE_IMAGE_TAG=${chosen}` : "";
  const expPart = ver && ver !== "latest" ? ` EXPECTED_VERSION=${ver}` : "";
  return `docker pull ${img} && CONTAINER_NAME=${cname} SERVICE_NAME=${cname}${tagEnv}${expPart} ./scripts/zero-drop-deploy.sh`;
});

const composeSnippet = `environment:\n  - SELF_UPDATE_ENABLED=true\nvolumes:\n  - /var/run/docker.sock:/var/run/docker.sock`;

const stepLabels = computed(() => [
  t("updater.stepPull"),
  t("updater.stepPrepare"),
  t("updater.stepRename"),
  t("updater.stepStartNew"),
  t("updater.stepVerify"),
  t("updater.stepDrain"),
]);

async function fetchUpdateInfo(force = false, manual = false) {
  store.updater.loading = true;
  if (manual) {
    spinningCheck.value = true;
    if (spinTimer) clearTimeout(spinTimer);
  }
  const startedAt = Date.now();
  try {
    const r = await fetch(buildUrl("/ops/check-update" + (force ? "?force=1" : "")), { cache: "no-store" });
    const d = await r.json().catch(() => null);
    if (d && typeof d === "object") {
      store.updater.info = d;
      if (d.selfUpdateJob && d.selfUpdateJob.state && d.selfUpdateJob.state !== "idle") {
        job.value = d.selfUpdateJob;
      }
      if (!selectedTag.value || !tagOptions.value.some((o) => o.value === selectedTag.value)) {
        selectedTag.value = tagOptions.value[0]?.value || "latest";
      }
      if (isJobActive.value) startStatusPolling();
    }
  } catch (e) {
    toast(t("nav.updateUnavailable"), "warn");
  } finally {
    store.updater.loading = false;
    if (manual) {
      const remain = Math.max(0, 520 - (Date.now() - startedAt));
      spinTimer = setTimeout(() => {
        spinningCheck.value = false;
      }, remain);
    }
  }
}

function stopStatusPolling() {
  if (pollTimer) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
  if (reloadTimer) {
    clearTimeout(reloadTimer);
    reloadTimer = null;
  }
}

function startStatusPolling() {
  stopStatusPolling();
  pollTimer = setInterval(async () => {
    try {
      const r = await fetch(buildUrl("/ops/self-update/status"), { cache: "no-store" });
      const d = await r.json().catch(() => null);
      if (d && d.job) {
        job.value = d.job;
        if (d.selfUpdate && store.updater.info) {
          store.updater.info = { ...store.updater.info, selfUpdate: d.selfUpdate };
        }
        if (d.job.state === "completed") {
          stopStatusPolling();
          try {
            sessionStorage.removeItem("aigate_upd_check_res");
            sessionStorage.removeItem("aigate_upd_check_ts");
          } catch (_) {}
          toast(t("updater.updateDoneReload"), "ok");
          reloadTimer = setTimeout(() => {
            location.reload();
          }, 2600);
        } else if (d.job.state === "failed") {
          stopStatusPolling();
          toast(d.job.error || t("updater.updateFailed"), "danger");
        }
      }
    } catch (e) {
      try {
        const hr = await fetch("/healthz", { cache: "no-store" });
        const hd = await hr.json().catch(() => null);
        if (hd && hd.ok && hd.version && `v${hd.version}` !== currentVer.value) {
          stopStatusPolling();
          location.reload();
        }
      } catch (_) {}
    }
  }, 1100);
}

async function onClickSelfUpdate() {
  if (!isSelfUpdateReady.value || isJobActive.value || triggering.value || isSameAsCurrent.value) return;
  if (!confirmArmed.value) {
    confirmArmed.value = true;
    if (confirmTimer) clearTimeout(confirmTimer);
    confirmTimer = setTimeout(() => {
      confirmArmed.value = false;
    }, 4500);
    return;
  }
  confirmArmed.value = false;
  triggering.value = true;
  try {
    const tag = selectedTag.value || tagOptions.value[0]?.value || "latest";
    const r = await fetch(buildUrl("/ops/self-update"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ tag }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) {
      toast(d.error || ("HTTP " + r.status), "danger");
      return;
    }
    job.value = d.job;
    toast(t("updater.updateStarted", { tag }), "ok");
    startStatusPolling();
  } catch (e) {
    toast(e.message || t("common.networkError"), "danger");
  } finally {
    triggering.value = false;
  }
}

async function copyText(txt, okMsg) {
  try {
    await navigator.clipboard.writeText(txt);
    toast(okMsg);
  } catch (e) {
    toast(txt);
  }
}

watch(selectedTag, () => {
  confirmArmed.value = false;
  if (confirmTimer) {
    clearTimeout(confirmTimer);
    confirmTimer = null;
  }
});

watch(() => store.modals.updater, (open) => {
  if (open) {
    confirmArmed.value = false;
    manualOpen.value = false;
    fetchUpdateInfo(true);
  } else {
    stopStatusPolling();
    if (confirmTimer) clearTimeout(confirmTimer);
  }
});

onBeforeUnmount(() => {
  stopStatusPolling();
  if (confirmTimer) clearTimeout(confirmTimer);
  if (spinTimer) clearTimeout(spinTimer);
});
</script>

<template>
  <div class="ka-backdrop" :class="{ open: store.modals.updater }" @click.self="store.modals.updater = false">
    <section class="ka-modal upd-modal" role="dialog" aria-modal="true" :aria-label="t('updater.title')">
      <!-- Standard Unified Modal Header -->
      <header class="ka-modal-head">
        <div class="ka-modal-head-left">
          <strong class="ka-modal-title">{{ t("updater.title") }}</strong>
        </div>
        <button type="button" class="ka-icon-btn" :title="t('common.close')" @click="store.modals.updater = false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
        </button>
      </header>

      <!-- Dual Version Summary Strip -->
      <div class="upd-top-strip">
        <div class="upd-ver-grid">
          <div class="upd-ver-card">
            <div class="upd-ver-card-head">
              <span class="upd-ver-lbl">{{ t("updater.currentVersion") }}</span>
            </div>
            <strong class="upd-ver-val mono">{{ currentVer }}</strong>
          </div>
          <div class="upd-ver-card" :class="{ 'is-new': hasUpdate }">
            <div class="upd-ver-card-head">
              <span class="upd-ver-lbl">{{ t("updater.latestPublished") }}</span>
              <button
                type="button"
                class="ka-btn xs"
                :disabled="store.updater.loading || spinningCheck"
                @click="fetchUpdateInfo(true, true)"
              >
                <svg :class="{ spin: store.updater.loading || spinningCheck }" width="11.5" height="11.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16"/><path d="M16 16h5v5"/></svg>
                <span>{{ (store.updater.loading || spinningCheck) ? t("nav.checkingUpdate") : t("updater.recheckBtn") }}</span>
              </button>
            </div>
            <strong class="upd-ver-val mono">{{ latestVerDisplay }}</strong>
          </div>
        </div>
      </div>

      <!-- Vertical Timeline Changelog (GitHub Releases only) -->
      <div class="ka-modal-body-scroll upd-timeline-scroll">
        <div v-if="timelineEntries.length === 0" class="upd-empty-box">
          <span>{{ store.updater.loading ? t("nav.checkingUpdate") : t("updater.noRemoteReleases") }}</span>
        </div>
        <div v-else class="upd-timeline">
          <article v-for="entry in timelineEntries" :key="entry.tag" class="upd-tl-node">
            <span class="upd-tl-dot"></span>
            <div class="upd-tl-head">
              <button
                v-if="tagOptions.some((o) => o.value === entry.tag)"
                type="button"
                class="upd-tl-ver mono is-pickable"
                @click="selectTimelineTag(entry.tag)"
              >{{ entry.tag }}</button>
              <span v-else class="upd-tl-ver mono">{{ entry.tag }}</span>
              <span v-if="entry.date" class="upd-tl-date mono">{{ entry.date }}</span>
              <span v-if="entry.isLatest" class="ka-badge ok upd-sm-badge">{{ t("updater.tagLatest") }}</span>
              <span v-if="entry.isCurrent" class="ka-badge upd-sm-badge">{{ t("updater.tagCurrent") }}</span>
            </div>

            <div v-if="entry.items.length > 0" class="upd-tl-items">
              <div v-for="(item, idx) in entry.items" :key="idx" class="upd-tl-row">
                <span class="ka-badge upd-type-badge" :class="badgeClassForType(item.type)">{{ badgeLabelForType(item.type) }}</span>
                <span class="upd-tl-text" v-html="formatEntryHtml(item.text)"></span>
              </div>
            </div>
            <div v-else class="upd-tl-empty">
              {{ t("updater.noReleaseNotesBody") }}
            </div>
          </article>
        </div>
      </div>

      <!-- Live Zero-Drop Progress (only visible while upgrading or finished) -->
      <div v-if="job && job.state !== 'idle'" class="upd-live-drawer">
        <div class="upd-progress-box">
          <div class="upd-prog-head">
            <strong style="font-size:12px;color:var(--st-text)">{{ job.message || job.state }}</strong>
            <span class="mono" style="font-size:11.5px;color:var(--st-text-2)">{{ job.progressPct || 0 }}%</span>
          </div>
          <div class="upd-prog-bar">
            <div
              class="upd-prog-fill"
              :class="{ 'is-err': job.state === 'failed', 'is-ok': job.state === 'completed' }"
              :style="{ width: (job.progressPct || 4) + '%' }"
            ></div>
          </div>
          <div class="upd-steps-row">
            <span
              v-for="(lbl, idx) in stepLabels"
              :key="lbl"
              class="upd-step-chip"
              :class="{
                'is-done': (job.stepIndex || 0) > idx + 1 || job.state === 'completed',
                'is-now': (job.stepIndex || 0) === idx + 1 && job.state !== 'completed' && job.state !== 'failed',
                'is-err': (job.stepIndex || 0) === idx + 1 && job.state === 'failed',
              }"
            >
              {{ idx + 1 }}. {{ lbl }}
            </span>
          </div>
          <div v-if="job.logs && job.logs.length" class="upd-log-tail mono">
            <div v-for="(ln, idx) in job.logs.slice(-6)" :key="idx">{{ ln }}</div>
          </div>
        </div>
      </div>

      <!-- Optional Manual CLI Drawer (only when self-update not ready and expanded) -->
      <div v-if="!isSelfUpdateReady && manualOpen" class="upd-live-drawer">
        <div class="upd-cmd-card">
          <div class="upd-cmd-head">
            <span>{{ t("updater.enableComposeTitle") }}</span>
            <button type="button" class="ka-btn xs" @click="copyText(composeSnippet, t('updater.copied'))">
              {{ t("updater.copyBtn") }}
            </button>
          </div>
          <pre class="upd-pre mono">{{ composeSnippet }}</pre>
        </div>
        <div class="upd-cmd-card">
          <div class="upd-cmd-head">
            <span>{{ t("updater.manualCmdTitle") }}</span>
            <button type="button" class="ka-btn xs" @click="copyText(zeroDropCmd, t('updater.copied'))">
              {{ t("updater.copyBtn") }}
            </button>
          </div>
          <pre class="upd-pre mono">{{ zeroDropCmd }}</pre>
        </div>
      </div>

      <!-- Integrated Bottom Zero-Drop Action Bar -->
      <footer class="ka-modal-foot-bar upd-dock">
        <template v-if="isSelfUpdateReady">
          <div class="upd-dock-left">
            <div class="upd-dock-select">
              <CustomSelect v-model="selectedTag" :options="tagOptions" :disabled="isJobActive" mono />
            </div>
            <span class="ka-badge ok upd-ready-badge" :title="t('updater.selfUpdateDesc')">
              <span class="tag-dot"></span>{{ t("updater.readyBadge") }}
            </span>
          </div>
          <div class="upd-dock-actions">
            <button
              type="button"
              class="ka-btn"
              :class="{ primary: !isSameAsCurrent && !isRollbackTarget }"
              :disabled="isJobActive || triggering || isSameAsCurrent"
              @click="onClickSelfUpdate"
            >
              <template v-if="isJobActive">{{ t("updater.updatingBtn") }}</template>
              <template v-else-if="isSameAsCurrent">{{ t("updater.alreadyCurrentBtn") }}</template>
              <template v-else-if="confirmArmed">
                {{ isRollbackTarget ? t("updater.confirmRollbackBtn", { tag: effectiveSelectedTag }) : t("updater.confirmUpdateBtn", { tag: effectiveSelectedTag || "latest" }) }}
              </template>
              <template v-else-if="isRollbackTarget">{{ t("updater.rollbackToBtn", { tag: effectiveSelectedTag }) }}</template>
              <template v-else>{{ t("updater.startUpdateBtn") }}</template>
            </button>
          </div>
        </template>

        <template v-else>
          <div class="upd-dock-reason">
            <span class="ka-badge warn wrap"><span class="tag-dot"></span>{{ reasonText }}</span>
          </div>
          <div class="upd-dock-actions">
            <button type="button" class="ka-btn" @click="manualOpen = !manualOpen">
              {{ manualOpen ? t("updater.hideManualCmds") : t("updater.showManualCmds") }}
            </button>
          </div>
        </template>
      </footer>
    </section>
  </div>
</template>
