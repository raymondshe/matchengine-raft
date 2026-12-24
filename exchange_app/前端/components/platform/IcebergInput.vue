<template>
  <view class="ice-editor">
    <button
      class="ice-toggle"
      :aria-pressed="modelValue !== null"
      @click="set(modelValue === null ? '' : null)"
    >
      <text class="ice-box" :class="{ checked: modelValue !== null }">{{
        modelValue === null ? '' : '✓'
      }}</text
      ><text>冰山委托</text
      ><text class="ice-hint">{{ modelValue === null ? '分段展示' : '最多 ' + limit + ' 段' }}</text>
    </button>
    <view v-if="modelValue !== null" class="ice-body">
      <view class="field">
        <input
          aria-label="单次展示量"
          class="ice-display"
          type="digit"
          :value="modelValue"
          placeholder="单次展示量"
          @input="set($event.detail.value)"
        />
        <text class="field-unit">{{ symbol }}</text>
      </view>
      <view class="ice-options"
        ><button
          v-for="n in [2, 5, 10]"
          :key="n"
          class="chip"
          :disabled="!preset(n)"
          :class="{ on: summary.plan?.parts === n }"
          @click="set(preset(n))"
        >
          {{ n }} 段
        </button></view
      >
      <view v-if="summary.plan" class="ice-preview">
        <view class="ice-track" aria-hidden="true"
          ><view
            v-for="n in summary.plan.parts"
            :key="n"
            :class="{ lit: n === 1 }"
            :style="{
              flexGrow:
                n === summary.plan.parts ? Number(summary.plan.tail) / Number(summary.plan.icebergQty) : 1
            }"
        /></view>
        <text
          >共 {{ summary.plan.parts }} 段 · 首段 {{ summary.plan.icebergQty }} · 末段
          {{ summary.plan.tail }}</text
        >
      </view>
      <text v-else class="small block" :class="modelValue ? 'down' : 'muted'">{{ summary.notice }}</text>
      <text class="form-tip block"
        >按总量冻结。每段成交后，下一段在同价队尾重新排队。调整价格或展示量需撤单重下。</text
      >
    </view>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import { icebergPlan, splitPeak } from '../../utils/iceberg.js'
const p = defineProps({
  modelValue: { type: String, default: null },
  symbol: String,
  price: String,
  quantity: String,
  limit: Number
})
const emit = defineEmits(['update:modelValue'])
function set(v) {
  emit('update:modelValue', v)
}
function preset(n) {
  return n <= p.limit ? splitPeak(p.symbol, p.quantity, p.price, n) : ''
}
const summary = computed(() => {
  try {
    return { plan: icebergPlan(p.symbol, p.quantity, p.price, p.modelValue, p.limit) }
  } catch (e) {
    return { notice: !p.quantity || !p.price ? '先填限价和委托总量，再选段数或输入展示量。' : e.message }
  }
})
</script>
<style scoped>
.ice-editor {
  min-width: 0;
  margin: 3px 0 7px;
}
.ice-toggle {
  background: transparent;
  color: #1e2632;
  display: flex;
  gap: 6px;
  align-items: center;
  width: 100%;
  padding: 5px 0;
  min-height: 34px;
  margin: 0;
  line-height: 1.45;
  font-size: 13px;
  font-weight: 600;
  text-align: left;
}
.ice-box {
  border: 1px solid #b3bbc5;
  box-sizing: border-box;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 15px;
  height: 15px;
  line-height: 1;
  border-radius: 3px;
  font-size: 12px;
  color: #151b25;
}
.ice-box.checked {
  background: #fcd535;
  border-color: #fcd535;
}
.ice-hint {
  color: #707a8a;
  margin-left: auto;
  font-size: 11px;
  font-weight: 400;
}
.ice-body {
  display: grid;
  gap: 7px;
  min-width: 0;
  grid-template-columns: minmax(0, 1fr);
  padding: 2px 0 7px;
}
.ice-options,
.ice-track {
  display: flex;
  gap: 5px;
}
.ice-options button {
  flex: 1;
  min-width: 0;
  height: 30px;
  padding: 0 4px;
  margin: 0;
  font-size: 12px;
}
.ice-options button[disabled] {
  opacity: 0.52;
}
.ice-preview {
  font-size: 12px;
  line-height: 1.45;
  overflow-wrap: anywhere;
}
.ice-track {
  margin: 3px 0 8px;
  gap: 3px;
}
.ice-track > view {
  background: #e6e9ed;
  height: 5px;
  border-radius: 2px;
  min-width: 3px;
}
.ice-track > .lit {
  background: #e8b500;
}
</style>
