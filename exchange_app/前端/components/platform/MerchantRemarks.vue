<template>
  <view v-if="remarks" class="merchant-remarks">
    <button v-if="compact" class="text-btn disclosure" :aria-expanded="open" @click.stop="open = !open">
      {{ open ? '收起交易条款' : '查看交易条款' }}
    </button>
    <text v-else class="label">商家交易条款</text>
    <text v-if="!compact || open" selectable class="remarks-text">{{ remarks }}</text>
  </view>
</template>
<script setup>
import { ref } from 'vue'
defineProps({ remarks: String, compact: Boolean })
const open = ref(false)
</script>
<style scoped>
.merchant-remarks { min-width: 0; text-align: left; grid-column: 1 / -1; }
.disclosure { margin: 0; padding: 2px 0; font-size: 12px; }
.remarks-text { display: block; margin: 4px 0; font-size: 13px; line-height: 1.5; white-space: pre-wrap; overflow-wrap: anywhere; }
</style>
