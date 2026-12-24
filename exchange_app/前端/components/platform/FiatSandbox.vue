<template>
  <view class="sandbox-wallet">
    <view class="section-head">
      <text class="h3">联调钱包</text>
      <button v-if="!data.claimed" class="btn outline" :disabled="busy" @click="fund">
        领取测试余额
      </button>
    </view>
    <view v-if="data.claimed" class="balances">
      <view v-for="(label, code) in channelNames" :key="code">
        <text class="label">{{ label }}</text>
        <text class="strong numeric">¥ {{ data.accounts[code] || '0.00' }}</text>
      </view>
    </view>
    <text v-else class="small muted">
      每个账户可领取一次 {{ data.grantUsdt }} 测试 USDT，以及每种通道 ¥{{
        data.grantCnyPerChannel
      }}
      测试余额。
    </text>
  </view>
</template>
<script setup>
import { ref } from 'vue'
import { channelNames } from '../../utils/p2pQuote.js'
import { command, refresh, runBusy } from '../../services/platform.js'
import { toast } from '../../utils/format.js'
defineProps({ data: Object })
const emit = defineEmits(['updated'])
const busy = ref(false)
const fund = () =>
  runBusy(busy, async () => {
    await command({ kind: 'sandbox_fund' })
    await refresh()
    emit('updated')
    toast('测试余额已到账')
  })
</script>
<style scoped>
.sandbox-wallet {
  border: 1px solid var(--line);
  border-radius: 10px;
  padding: 12px 14px;
  margin: 12px 0;
}
.balances {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
}
.balances text {
  display: block;
}
.balances .numeric {
  font-size: 13px;
  margin-top: 4px;
}
</style>
