<template>
  <view class="position-margin">
    <view v-if="snapshot" class="margin-summary">
      <view class="row-between">
        <text class="h3"
          >{{ snapshot.symbol }} / USDT · {{ snapshot.side === 'long' ? '多仓' : '空仓' }}</text
        >
        <text class="badge">{{ snapshot.leverage ? snapshot.leverage + '× 逐仓' : '逐仓' }}</text>
      </view>
      <text class="small muted"
        >持仓 {{ snapshot.quantity }} {{ snapshot.symbol }} · 开仓 {{ snapshot.entry }}</text
      >
      <view class="list-row"
        ><text>仓位保证金</text><text class="strong">{{ snapshot.margin }} USDT</text></view
      >
      <view class="list-row"
        ><text>合约钱包可用</text><text>{{ snapshot.free }} USDT</text></view
      >
      <view class="list-row"
        ><text>本站标记价</text><text>{{ snapshot.mark?.price || '—' }} USDT</text></view
      >
      <text v-if="snapshot.legacyFloor !== null" class="tiny muted"
        >原仓保留额度 {{ snapshot.legacyFloor }} USDT</text
      >
      <text v-if="snapshot.blocked" class="small down" role="status">{{ snapshot.blocked }}</text>
    </view>
    <text v-if="error" class="small down" role="alert">{{ error }}</text>
    <view v-if="receipt" class="margin-result" role="status">
      <text class="strong"
        >{{ receipt.direction === 'add' ? '已追加' : '已取回' }} {{ receipt.amount }} USDT</text
      >
      <text class="small block">调整后仓位保证金 {{ receipt.marginAfter }} USDT</text>
      <text class="tiny muted block" selectable>流水号 {{ receipt.id }}</text>
    </view>
    <view v-if="pending" class="margin-result">
      <text class="small">{{ missing ? '暂未查到这次调整的回执。' : '正在核对上次提交的调整结果。' }}</text>
      <view class="margin-buttons">
        <button class="chip" :disabled="busy" @click="reload">查询原回执</button>
        <button v-if="missing && proposed" class="chip" :disabled="busy" @click="submit">按原方案重试</button>
        <button v-if="missing" class="chip" :disabled="busy" @click="resetPending">重新核对仓位</button>
      </view>
    </view>
    <template v-else-if="snapshot && !snapshot.blocked">
      <text v-if="cooling" class="small gold margin-cooling">开仓冷静期内可以追加保证金，暂不能取回。</text>
      <view class="tabs">
        <button
          v-for="d in ['add', 'remove']"
          :key="d"
          :class="['tab', { on: direction === d }]"
          :disabled="busy || (d==='remove' && !!cooling)"
          @click="choose(d)"
        >
          {{ d === 'add' ? '追加保证金' : '取回保证金' }}
        </button>
      </view>
      <view class="field">
        <input
          v-model="amount"
          type="digit"
          maxlength="32"
          :disabled="busy"
          placeholder="调整数量"
          @input="edited"
        />
        <text class="field-unit">USDT</text>
        <button class="text-btn" :disabled="busy" @click="maximum">最大</button>
      </view>
      <text class="small muted"
        >{{ direction === 'add' ? '最多可追加' : '最多可取回' }} {{ limit }} USDT</text
      >
      <template v-if="proposed">
        <view class="margin-preview">
          <text class="strong"
            >核对本次{{ direction === 'add' ? '追加' : '取回' }} {{ proposed.amount }} USDT</text
          >
          <view class="list-row"
            ><text>仓位保证金</text><text>{{ snapshot.margin }} → {{ proposed.marginAfter }}</text></view
          >
          <view class="list-row"
            ><text>合约钱包可用</text><text>{{ snapshot.free }} → {{ proposed.freeAfter }}</text></view
          >
          <view class="list-row"
            ><text>本方强平触发价</text
            ><text>{{ boundary(snapshot.ownTrigger) }} → {{ boundary(proposed.triggerAfter) }}</text></view
          >
        </view>
        <button class="btn primary" :disabled="busy" @click="submit">
          确认{{ direction === 'add' ? '追加' : '取回' }}
        </button>
      </template>
      <button v-else class="btn primary" :disabled="busy || !amount" @click="preview">核对调整</button>
    </template>
    <button v-if="!pending" class="text-btn" :disabled="busy" @click="reload">刷新仓位</button>
    <PositionMarginHistory :owner="owner" :contract="contract" :revision="historyVersion" />
  </view>
</template>
<script setup>
import { command, platformApiOrigin, request, token } from '../../services/platform.js'
import {useCooling} from '../../services/cooling.js'
import { usePositionMargin } from '../../services/positionMargin.js'
import PositionMarginHistory from './PositionMarginHistory.vue'
const p = defineProps({ contract: { type: String, required: true }, owner: { type: String, required: true } })
const cooling=useCooling('futures')
const emit = defineEmits(['changed'])
const {
  snapshot,
  proposed,
  receipt,
  direction,
  amount,
  busy,
  error,
  pending,
  missing,
  historyVersion,
  limit,
  edited,
  choose,
  maximum,
  resetPending,
  preview,
  submit,
  reload
} = usePositionMargin(p, {
  token,
  request,
  command,
  origin: platformApiOrigin,
  store: {
    getStorageSync: (key) => uni.getStorageSync(key),
    setStorageSync: (key, value) => uni.setStorageSync(key, value),
    removeStorageSync: (key) => uni.removeStorageSync(key)
  },
  changed: () => emit('changed')
})
const boundary = (price) => (price === null ? '有效价内无触发点' : price)
</script>
<style scoped>
.position-margin,
.margin-summary,
.margin-preview {
  display: grid;
  gap: 10px;
}
.margin-preview,
.margin-result {
  background: #f4f7fa;
  border-radius: 10px;
  padding: 12px;
}
.margin-buttons {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 8px;
}
.position-margin .list-row {
  gap: 8px;
  padding: 7px 0;
  font-size: 12px;
}
.position-margin .list-row > :last-child {
  text-align: right;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
</style>
