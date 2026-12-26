<template>
  <view class="support-receipt deposit-check">
    <template v-if="valid">
      <view class="row-between">
        <text class="strong">充值未到账查询</text>
        <text class="check-badge">{{ f.network }}</text>
      </view>
      <text class="tiny muted block">{{ f.asset }} · 资金账户</text>
      <text class="block check-result" :class="{ up: f.state === 'credited' }">{{ checkSummary(f) }}</text>
      <text v-if="!f.matched" class="small block muted"
        >本账户暂无匹配的入账记录。请核对网络、币种和交易哈希，链上确认可能仍在进行。</text
      >
      <text v-else class="small block muted">共 {{ f.matched }} 笔 · 最近记录 {{ when(f.latest) }}</text>
      <text v-if="f.remainderCount" class="small block"
        >其中 {{ f.remainderCount }} 笔仅累计尾数，满最小记账单位后结转。</text
      >
      <text v-if="f.chainReview" class="small block warning-text">链上记录正在复核，相关资金受限。</text>
      <view class="row-between check-tools"
        ><text class="small muted">交易哈希</text
        ><button class="text-btn" @click="copyHash">复制</button></view
      >
      <text class="tiny block check-hash" selectable>{{ f.txid }}</text>
      <view v-if="card.initial" class="small check-initial">
        <text class="block">咨询时 · {{ checkSummary(card.initial) }}</text>
        <text v-if="card.recordedAt" class="tiny muted">{{ when(Math.floor(card.recordedAt / 1000)) }}</text>
        <text v-if="card.initial.chainReview" class="tiny muted"> 当时处于链上复核</text>
      </view>
      <button v-if="f.matched" class="text-btn check-lines" @click="expanded = !expanded">
        {{ expanded ? '收起明细' : f.matched > 6 ? '查看最近 6 笔' : '查看入账明细' }}
      </button>
      <template v-if="expanded">
        <view v-for="line in f.lines" :key="line.seq" class="check-entry">
          <text class="small strong block">{{ checkSummary(line) }}</text>
          <text class="tiny muted block">{{ checkLine(line, f.network) }} · {{ when(line.created) }}</text>
          <text v-if="line.native && line.native !== line.amount" class="tiny block"
            >链上转入 {{ line.native }} {{ line.asset }}</text
          >
          <text v-if="line.remainder && line.remainder !== '0'" class="tiny block"
            >累计尾数 {{ line.remainder }} {{ line.asset }}</text
          >
          <text v-if="line.carried !== '0'" class="tiny block"
            >历史尾数结转 {{ line.carried }} {{ line.asset }}</text
          >
          <text v-if="line.solidStatus" class="tiny block">{{ solidStatusLabel[line.solidStatus] }}</text>
        </view>
      </template>
      <view class="check-actions">
        <button class="chip read-check" :disabled="busy" @click="read(false)">刷新记录</button>
        <button
          v-if="!f.chainReview && profile?.networks?.[f.network]"
          class="chip retry-deposit"
          :disabled="busy"
          @click="read(true)"
        >
          重新核验到账
        </button>
      </view>
      <text
        v-if="busy || notice"
        class="small block check-note"
        :class="problem ? 'warning-text' : 'muted'"
        >{{ busy ? '正在核对…' : notice }}</text
      >
    </template>
    <text v-else class="small warning-text">查询内容不完整，请关闭后重新读取。</text>
  </view>
</template>
<script setup>
import { computed, ref, watch, onScopeDispose } from 'vue'
import { request, token, profile, refresh, when } from '../../services/platform.js'
import { sameReceipt } from '../../utils/support.js'
import {
  checkLine,
  checkParts,
  checkSummary,
  solidStatusLabel,
  validDepositCheck
} from '../../../shared/security/deposit-check.js'
const p = defineProps({ card: { type: Object, required: true } })
const latest = ref(null),
  busy = ref(false),
  expanded = ref(false),
  notice = ref(''),
  problem = ref(false)
const f = computed(() => latest.value || p.card.current)
const valid = computed(
  () =>
    validDepositCheck(p.card.key, f.value) &&
    (!p.card.initial || validDepositCheck(p.card.key, p.card.initial))
)
let active = true
onScopeDispose(() => {
  active = false
})
watch(
  () => p.card.current,
  (next) => {
    if (!latest.value || !validDepositCheck(p.card.key, next) || next.matched >= latest.value.matched)
      latest.value = null
  }
)
function copyHash() {
  if (valid.value) uni.setClipboardData({ data: f.value.txid })
}
async function read(verify) {
  const key = p.card.key,
    owner = profile.value?.user.id,
    session = token.value
  if (!valid.value || busy.value || !owner || !session || (verify && f.value.chainReview)) return
  const live = () =>
    active && token.value === session && profile.value?.user.id === owner && sameReceipt(key, p.card.key)
  busy.value = true
  notice.value = ''
  problem.value = false
  try {
    let error = ''
    if (verify) {
      try {
        await request('/deposits/verify', 'POST', checkParts(key))
      } catch (e) {
        error = e.message || '本次核验未完成'
      }
      if (!live()) return
      if (!error)
        await refresh().catch(() => {
          error = '余额刷新失败，请到资金账户复查'
        })
    }
    if (!live()) return
    const response = await request('/tickets/receipt', 'POST', key)
    if (!live()) return
    if (
      response.owner !== owner ||
      !sameReceipt(key, response.key) ||
      !validDepositCheck(key, response.current) ||
      response.current.matched < f.value.matched
    )
      throw Error('入账记录与当前查询不符，请重新读取')
    latest.value = response.current
    problem.value = !!error
    notice.value = error || (verify ? '已核对最新入账记录' : '已刷新本账户记录')
  } catch (e) {
    if (live()) {
      problem.value = true
      notice.value = (e.message || '查询失败') + '，当前仍显示上次记录'
    }
  } finally {
    if (live()) busy.value = false
  }
}
</script>
<style scoped>
.deposit-check {
  border: 1px solid var(--line);
  border-radius: 8px;
  padding: 12px;
  background: #fff;
  line-height: 1.55;
  overflow-wrap: anywhere;
  font-variant-numeric: tabular-nums;
}
.check-badge {
  padding: 1px 6px;
  background: #f4f5f7;
  border-radius: 4px;
  font-weight: 600;
  font-size: 12px;
}
.check-result {
  margin: 8px 0 2px;
  font-size: 18px;
  font-weight: 650;
}
.check-tools,
.check-initial,
.check-entry {
  border-top: 1px solid var(--line);
  margin-top: 9px;
  padding-top: 7px;
}
.check-hash {
  word-break: break-all;
  font-family: monospace;
  line-height: 1.5;
}
.check-actions {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
  margin-top: 10px;
}
.check-actions .chip {
  margin: 0;
  flex: 1 1 auto;
  min-height: 36px;
}
.check-note,
.check-lines {
  margin: 7px 0 0;
}
</style>
