<script setup>
import { ref, watch, onMounted, onBeforeUnmount, nextTick } from "vue";

const props = defineProps({
  modelValue: { type: [String, Number], required: true },
  options: { type: Array, required: true },
  size: { type: String, default: "md" },
  block: { type: Boolean, default: false },
});

const emit = defineEmits(["update:modelValue"]);

const rootEl = ref(null);
const gliderStyle = ref({ width: "0px", height: "0px", transform: "translate3d(0,0,0)", opacity: "0" });
const ready = ref(false);
let ro = null;

function measure() {
  const root = rootEl.value;
  if (!root) return;
  const activeBtn = root.querySelector(".ka-tabs-btn.active");
  if (!activeBtn) return;
  const rootRect = root.getBoundingClientRect();
  const btnRect = activeBtn.getBoundingClientRect();
  if (btnRect.width <= 0) return;
  const cs = window.getComputedStyle(root);
  const borderL = parseFloat(cs.borderLeftWidth) || 0;
  const x = btnRect.left - rootRect.left - borderL + root.scrollLeft;
  const innerH = root.clientHeight || (rootRect.height - (parseFloat(cs.borderTopWidth) || 0) - (parseFloat(cs.borderBottomWidth) || 0));
  const y = Math.max(0, (innerH - btnRect.height) / 2) + root.scrollTop;
  gliderStyle.value = {
    width: btnRect.width.toFixed(2) + "px",
    height: btnRect.height.toFixed(2) + "px",
    transform: `translate3d(${x.toFixed(2)}px, ${y.toFixed(2)}px, 0)`,
    opacity: "1",
  };
  if (!ready.value) {
    requestAnimationFrame(() => { ready.value = true; });
  }
}

function selectVal(val) {
  if (val !== props.modelValue) {
    emit("update:modelValue", val);
  }
}

watch(() => [props.modelValue, props.options], () => {
  nextTick(measure);
}, { deep: true });

onMounted(() => {
  nextTick(measure);
  if (window.ResizeObserver && rootEl.value) {
    ro = new ResizeObserver(() => measure());
    ro.observe(rootEl.value);
  }
});

onBeforeUnmount(() => {
  if (ro) ro.disconnect();
});

defineExpose({ measure });
</script>

<template>
  <div
    ref="rootEl"
    class="ka-tabs-root variant-capsule"
    :class="[`size-${size}`, { 'is-block': block, ready }]"
    role="tablist"
  >
    <div class="ka-tabs-glider" :style="gliderStyle"></div>
    <button
      v-for="opt in options"
      :key="opt.value"
      type="button"
      role="tab"
      class="ka-tabs-btn"
      :class="{ active: String(opt.value) === String(modelValue) }"
      @click="selectVal(opt.value)"
    >
      <span v-if="opt.icon" class="ka-tabs-icon" v-html="opt.icon"></span>
      <span class="ka-tabs-lbl">{{ opt.label }}</span>
      <span v-if="opt.dirty" class="ka-tabs-dirty-dot" aria-hidden="true"></span>
      <span
        v-if="opt.count !== undefined && opt.count !== '' && opt.count !== null"
        class="ka-tabs-cnt mono"
        :class="{ 'is-warn': opt.countTone === 'warn' }"
      >
        {{ opt.count }}
      </span>
    </button>
  </div>
</template>
