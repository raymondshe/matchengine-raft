<template>
  <view v-if="items.length || error" class="c2c-pending">
    <view v-for="e in items" :key="e.nonce" class="pending-row">
      <text class="small strong block"
        >{{ names[e.action] }} ·
        {{ e.phase === 'ready' ? '等待验证' : e.phase === 'missing' ? '尚无回执' : '待核对回执' }}</text
      >
      <text class="tiny muted block" selectable
        >{{ e.action === 'create' ? '广告' : '订单' }} {{ e.target }}</text
      >
      <view class="pending-actions">
        <button class="chip" :disabled="busy" @click="$emit('check', e)">查询原回执</button>
        <button v-if="retryable(e)" class="chip" :disabled="busy" @click="$emit('retry', e)">
          原编号重试
        </button>
        <button
          v-if="reopen && e.action === 'release' && e.phase !== 'sending'"
          class="chip"
          :disabled="busy"
          @click="$emit('resume', e)"
        >
          继续放币验证
        </button>
        <button v-if="e.phase !== 'sending'" class="text-btn" :disabled="busy" @click="$emit('abandon', e)">
          结束未提交操作
        </button>
      </view>
    </view>
    <text v-if="error" class="small down block" role="alert">{{ error }}</text>
  </view>
</template>
<script setup>
import { c2cActions as names } from '../../services/c2cOperations.js'
defineProps({ items: Array, error: String, busy: Boolean, retryable: Function, reopen: Boolean })
defineEmits(['check', 'retry', 'abandon', 'resume'])
</script>
<style scoped>
.c2c-pending {
  margin: 12px 0;
  overflow-wrap: anywhere;
}
.pending-row {
  padding: 9px 10px;
  border: 1px solid #e2e6eb;
  border-radius: 8px;
  background: #fff;
}
.pending-actions {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
  margin-top: 6px;
}
</style>
