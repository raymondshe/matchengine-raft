<template>
  <view class="stp-choice">
    <button class="stp-toggle" :aria-expanded="open" @click="open = !open">
      <text>自成交保护</text><text>{{ preventionNames[modelValue] }} {{ open ? '▴' : '▾' }}</text>
    </button>
    <view v-if="open" class="stp-options">
      <button
        v-for="item in preventionModes(venue)"
        :key="item"
        :class="['chip', { on: item === modelValue }]"
        :aria-pressed="item === modelValue"
        @click="$emit('update:modelValue', item)"
      >
        {{ preventionNames[item] }}
      </button>
      <text class="small muted">{{ preventionDescriptions[modelValue] }}</text>
    </view>
  </view>
</template>
<script setup>
import { ref } from 'vue'
import {
  preventionModes,
  preventionNames,
  preventionDescriptions,
  defaultPrevention
} from '../../utils/selfTrade.js'
defineProps({
  venue: { type: String, required: true },
  modelValue: { type: String, default: defaultPrevention }
})
defineEmits(['update:modelValue'])
const open = ref(false)
</script>
<style scoped>
.stp-choice {
  margin: 10px 0;
}
.stp-toggle {
  padding: 8px 0;
  width: 100%;
  display: flex;
  justify-content: space-between;
  gap: 6px;
  background: #fff;
  font-size: 12px;
  color: var(--text);
  border-bottom: 1px solid var(--line);
}
.stp-options {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  padding: 8px 0;
}
.stp-options .small {
  width: 100%;
}
</style>
