<script setup>
import { ref, computed, onMounted, onBeforeUnmount } from "vue";

const props = defineProps({
  modelValue: { type: [String, Number, Array], default: "" },
  options: { type: Array, required: true },
  multiple: { type: Boolean, default: false },
  placeholder: { type: String, default: "" },
  mono: { type: Boolean, default: false },
  disabled: { type: Boolean, default: false },
  minWidth: { type: Number, default: 160 },
});

const emit = defineEmits(["update:modelValue"]);

const instanceId = `sel_${Math.random().toString(36).slice(2, 9)}`;
const open = ref(false);
const triggerEl = ref(null);
const popEl = ref(null);
const popStyle = ref({});

const selectedArray = computed(() => (Array.isArray(props.modelValue) ? props.modelValue : []));
const selectedOptions = computed(() => {
  if (!props.multiple) return [];
  const set = new Set(selectedArray.value);
  return props.options.filter((o) => set.has(o.value));
});

const currentOption = computed(() => {
  if (props.multiple) return selectedOptions.value[0] || null;
  return props.options.find((o) => o.value === props.modelValue) || props.options[0] || null;
});

const isPlaceholder = computed(() => props.multiple && selectedOptions.value.length === 0);

const currentLabel = computed(() => {
  if (props.multiple) {
    const sel = selectedOptions.value;
    if (!sel.length) return props.placeholder || "";
    if (sel.length === 1) return sel[0].label;
    return `${sel[0].label} +${sel.length - 1}`;
  }
  return currentOption.value ? currentOption.value.label : (props.placeholder || "");
});

const currentDot = computed(() => (currentOption.value?.dot ? currentOption.value.dot : ""));

const currentBadges = computed(() => {
  if (props.multiple) {
    const sel = selectedOptions.value;
    if (sel.length > 1) return [{ text: `${sel.length}`, tone: "ok" }];
    if (sel.length === 1 && Array.isArray(sel[0].badges)) return sel[0].badges;
    return [];
  }
  return Array.isArray(currentOption.value?.badges) ? currentOption.value.badges : [];
});

function isSelected(val) {
  if (props.multiple) return selectedArray.value.includes(val);
  return val === props.modelValue;
}

function toggleOpen() {
  if (props.disabled) return;
  if (open.value) {
    open.value = false;
    return;
  }
  const el = triggerEl.value;
  if (!el) return;
  window.dispatchEvent(new CustomEvent("aigate-select-open", { detail: instanceId }));
  const rect = el.getBoundingClientRect();
  const maxW = Math.max(140, window.innerWidth - 16);
  const minW = Math.max(120, Number(props.minWidth) || 160);
  const w = Math.min(Math.max(rect.width, minW), maxW);
  let left = rect.left;
  if (left + w + 8 > window.innerWidth) left = window.innerWidth - w - 8;
  const popH = Math.min(272, props.options.length * 34 + 12);
  const spaceBelow = window.innerHeight - rect.bottom - 12;
  const top = (spaceBelow < popH && rect.top > popH + 12) ? (rect.top - popH - 5) : (rect.bottom + 5);
  popStyle.value = {
    width: Math.round(w) + "px",
    left: Math.max(8, Math.round(left)) + "px",
    top: Math.round(top) + "px",
  };
  open.value = true;
}

function choose(val) {
  if (props.multiple) {
    const next = new Set(selectedArray.value);
    if (next.has(val)) next.delete(val);
    else next.add(val);
    emit("update:modelValue", Array.from(next));
    return;
  }
  open.value = false;
  if (val !== props.modelValue) emit("update:modelValue", val);
}

function onGlobalClick(e) {
  if (!open.value) return;
  if (triggerEl.value && triggerEl.value.contains(e.target)) return;
  if (popEl.value && popEl.value.contains(e.target)) return;
  open.value = false;
}

function onOtherSelectOpen(e) {
  if (open.value && e?.detail !== instanceId) {
    open.value = false;
  }
}

function onKeydown(e) {
  if (open.value && e.key === "Escape") {
    open.value = false;
  }
}

function closeOnScroll(e) {
  if (!open.value) return;
  if (e && e.target && popEl.value && popEl.value.contains(e.target)) return;
  open.value = false;
}

onMounted(() => {
  document.addEventListener("click", onGlobalClick);
  window.addEventListener("aigate-select-open", onOtherSelectOpen);
  window.addEventListener("keydown", onKeydown);
  window.addEventListener("resize", closeOnScroll);
  document.addEventListener("scroll", closeOnScroll, true);
});

onBeforeUnmount(() => {
  document.removeEventListener("click", onGlobalClick);
  window.removeEventListener("aigate-select-open", onOtherSelectOpen);
  window.removeEventListener("keydown", onKeydown);
  window.removeEventListener("resize", closeOnScroll);
  document.removeEventListener("scroll", closeOnScroll, true);
});
</script>

<template>
  <div class="ka-sel-wrap">
    <button
      ref="triggerEl"
      type="button"
      class="ka-sel-trigger"
      :class="{ 'is-open': open, mono }"
      :disabled="disabled"
      @click.stop="toggleOpen"
    >
      <span class="ka-sel-main">
        <span class="ka-sel-label-wrap">
          <span v-if="currentDot && !isPlaceholder" class="ka-sel-dot" :style="{ background: currentDot }"></span>
          <span class="ka-sel-label" :class="{ 'is-placeholder': isPlaceholder }">{{ currentLabel }}</span>
        </span>
        <span v-if="currentBadges.length" class="ka-sel-badges">
          <span
            v-for="(b, idx) in currentBadges"
            :key="idx"
            class="ka-sel-pill"
            :class="b.tone || 'muted'"
          >{{ b.text }}</span>
        </span>
      </span>
      <span class="ka-sel-arrow">
        <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>
      </span>
    </button>
    <Teleport to="body">
      <div v-if="open" ref="popEl" class="ka-sel-popover" :class="{ mono }" :style="popStyle" @click.stop>
        <button
          v-for="opt in options"
          :key="opt.value"
          type="button"
          class="ka-sel-opt"
          :class="{ 'is-selected': isSelected(opt.value) }"
          @click="choose(opt.value)"
        >
          <span class="ka-sel-opt-label">
            <span v-if="opt.dot" class="ka-sel-dot" :style="{ background: opt.dot }"></span>
            <span class="ka-sel-opt-text">{{ opt.label }}</span>
          </span>
          <span class="ka-sel-right">
            <span v-if="Array.isArray(opt.badges) && opt.badges.length" class="ka-sel-badges">
              <span
                v-for="(b, idx) in opt.badges"
                :key="idx"
                class="ka-sel-pill"
                :class="b.tone || 'muted'"
              >{{ b.text }}</span>
            </span>
            <svg v-if="isSelected(opt.value)" width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg>
          </span>
        </button>
      </div>
    </Teleport>
  </div>
</template>
