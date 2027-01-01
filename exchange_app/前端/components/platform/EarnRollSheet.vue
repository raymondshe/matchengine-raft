<template>
  <Sheet :title="p.asset + ' · ' + title" @close="emit('close')">
    <view class="roll-body">
      <view class="pair"
        ><text>本期截止</text><text>{{ when(p.ends) }}</text></view
      >
      <view class="pair"
        ><text>当前本金</text><text>{{ p.position.principal }} {{ p.asset }}</text></view
      >
      <view v-if="once" class="pair"
        ><text>待领奖励</text><text>{{ p.position.pending }} {{ p.asset }}</text></view
      >
      <view v-if="once" class="pair"
        ><text>可用申购额度</text><text>{{ p.position.available }} {{ p.asset }}</text></view
      >
      <template v-if="stop">
        <view class="pair"
          ><text>本次已复投</text><text>{{ p.roll.used }} {{ p.asset }}</text></view
        >
        <view class="pair"
          ><text>剩余授权</text><text>{{ p.roll.left }} {{ p.asset }}</text></view
        >
        <text>关闭后，后续奖励将留在现货。已经复投的本金仍在本期持仓，可按需赎回。</text>
      </template>
      <template v-else>
        <text class="strong">{{ once ? '本次复投数量' : '本次授权累计上限' }} · {{ p.asset }}</text>
        <view v-if="!review" class="control">
          <input
            v-model="amount"
            type="digit"
            maxlength="21"
            class="roll-amount"
            :aria-label="once ? '复投数量' : '累计复投上限'"
            placeholder="输入数量"
          />
          <button v-if="once" class="text-btn roll-max" @click="amount = maximum">全部</button>
        </view>
        <text v-if="!review" class="muted small">最多 {{ maximum }} {{ p.asset }} · 支持 8 位小数</text>
        <text v-else class="amount">{{ body?.amount || body?.limit }} {{ p.asset }}</text>
        <view v-if="once && review" class="pair"
          ><text>复投后本金</text><text>{{ total }} {{ p.asset }}</text></view
        >
        <text v-if="once" class="hint"
          >只用本次奖励，不动用原有现货余额。提交时结清待领奖励，按确认数量增加本金，多出的部分留在现货。新本金从本次入账起计奖。</text
        >
        <template v-else>
          <text class="hint">开启时不扣款、不锁定额度。{{ rollNote }}</text>
          <text class="muted">{{ rollExpiry }} 复投后增加的本金从实际入账时间起计奖。</text>
        </template>
      </template>
      <text v-if="error || expired" class="down small">{{ expired ? '本期已截止，请返回刷新' : error }}</text>
      <button
        v-if="!review"
        class="btn primary wide roll-review"
        :disabled="!body || busy || expired"
        @click="review = true"
      >
        核对{{ once ? '复投数量' : '授权' }}
      </button>
      <view v-else class="tools">
        <button class="btn outline" :disabled="busy" @click="back">{{ stop ? '取消' : '修改' }}</button>
        <button
          class="btn primary roll-confirm"
          :disabled="busy || expired || !body"
          @click="emit('submit', body)"
        >
          {{ busy ? '提交中' : stop ? '确认关闭' : once ? '确认复投' : '确认开启' }}
        </button>
      </view>
    </view>
  </Sheet>
</template>
<script setup>
import { ref, computed } from 'vue'
import Decimal from 'decimal.js'
import Sheet from '../Sheet.vue'
import { rollNote, rollExpiry } from '../../../shared/security/earn-reinvest.js'
import { rollBody, rollLimit } from '../../utils/earn.js'
const props = defineProps({
  p: Object,
  mode: String,
  when: Function,
  busy: Boolean,
  expired: Boolean,
  error: String
})
const emit = defineEmits(['close', 'submit'])
const once = props.mode === 'reinvest',
  stop = !once && props.p.roll.state === 'enabled'
const title = stop ? '关闭自动复投' : once ? '本次复投' : '开启自动复投'
const amount = ref(''),
  review = ref(stop)
const maximum = rollLimit(props.p, props.mode)
const body = computed(() => rollBody(props.p, props.mode, amount.value))
const total = computed(() => new Decimal(props.p.position.principal).plus(body.value?.amount || 0).toFixed())
function back() {
  if (stop) emit('close')
  else review.value = false
}
</script>
<style scoped>
.roll-body {
  display: flex;
  flex-direction: column;
  gap: 10px;
  font-size: 13px;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
  line-height: 1.55;
}
.pair,
.control,
.tools {
  display: flex;
  gap: 8px;
  align-items: center;
  justify-content: space-between;
}
.pair > text:first-child {
  color: #667784;
  flex-shrink: 0;
}
.pair > text:last-child {
  text-align: right;
  min-width: 0;
}
.control,
.hint {
  padding: 10px;
  border-radius: 6px;
  background: #f5f6f8;
}
.control input {
  font-size: 16px;
  min-width: 0;
  flex: 1;
}
.amount {
  font-weight: 650;
  font-size: 21px;
}
.tools .btn {
  flex: 1;
}
</style>
