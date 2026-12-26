<template>
  <view class="date-control">
    <text class="field-label">{{ label }}</text>
    <view class="date-entry">
      <input
        :value="modelValue"
        :aria-label="label"
        :placeholder="placeholder"
        :maxlength="mode === 'date' ? 10 : 8"
        :adjust-position="true"
        confirm-type="done"
        @input="emit('update:modelValue', $event.detail.value)"
        @blur="emit('update:modelValue', $event.detail.value)"
        @confirm="emit('update:modelValue', $event.detail.value)"
      />
      <picker
        :key="pickerMode"
        :mode="pickerMode"
        :value="pickerValue"
        :range="pickerMode === 'multiSelector' ? clockColumns : undefined"
        :start="mode === 'date' ? minDay : '00:00'"
        :end="mode === 'date' ? maxDay : '23:59'"
        @change="picked"
      >
        <view class="pick-date" :aria-label="'选择' + label">
          <Icon :name="mode === 'date' ? 'calendar' : 'down'" :size="15" />
        </view>
      </picker>
    </view>
  </view>
</template>
<script setup>
import { computed } from 'vue'
import Icon from '../Icon.vue'
import { clockColumns, clockIndices, clockSelection, dateInput } from '../../utils/chart.js'
const p = defineProps({
  modelValue: String,
  label: String,
  mode: { type: String, default: 'date' },
  seconds: Boolean,
  minDay: { type: String, default: '2009-01-01' },
  maxDay: String
})
const emit = defineEmits(['update:modelValue'])
const placeholder = computed(() => (p.mode === 'date' ? 'YYYY-MM-DD' : p.seconds ? 'HH:mm:ss' : 'HH:mm'))
const pickerMode = computed(() => p.mode === 'time' && p.seconds ? 'multiSelector' : p.mode)
const pickerValue = computed(() => {
  if (pickerMode.value === 'multiSelector') return clockIndices(p.modelValue)
  if (p.mode === 'date') return Number.isFinite(dateInput(p.modelValue, 'UTC')) ? p.modelValue : p.maxDay
  return p.modelValue && Number.isFinite(dateInput('2000-01-01', 'UTC', p.modelValue)) ? p.modelValue.slice(0, 5) : '00:00'
})
function picked(e) {
  const value = pickerMode.value === 'multiSelector' ? clockSelection(e.detail.value) : e.detail.value
  if (typeof value === 'string') emit('update:modelValue', value)
}
</script>
<style scoped>
.date-control {
  min-width: 0;
}
.field-label {
  display: block;
  color: #68747e;
  font-size: 12px;
  margin: 0 0 6px;
}
.date-entry {
  display: flex;
  align-items: center;
  gap: 2px;
  border: 1px solid #dfe3e6;
  border-radius: 6px;
  background: #fff;
  overflow: hidden;
}
.date-entry:focus-within {
  border-color: #bd9c36;
}
.date-entry input {
  flex: 1;
  min-width: 0;
  height: 38px;
  padding: 0 0 0 8px;
  color: #26333d;
  font-size: 13px;
  font-variant-numeric: tabular-nums;
}
.pick-date {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 32px;
  height: 38px;
  color: #697780;
}
</style>
