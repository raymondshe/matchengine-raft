<template>
  <view class="stack live-convert">
    <view class="panel pad">
      <view class="section-head"
        ><text class="h2">闪兑</text><button class="text-btn small-link" @click="livePage('small')">小额兑换</button><button class="text-btn" @click="rules = true">兑换规则</button></view
      >
      <view class="tabs"
        ><button
          v-for="(name, key) in tabs"
          :key="key"
          class="tab"
          :class="{ on: mode === key }"
          @click="mode = key"
        >
          {{ name }}
        </button></view
      >
      <view v-if="pending.length" class="summary-box convert-recovery">
        <text class="strong">待核对的兑换请求</text>
        <view v-for="e in pending" :key="e.nonce" class="recover-entry"
          ><text class="small" selectable>操作编号 {{ e.nonce }}</text>
          <view class="actions"
            ><button class="chip" :disabled="busy" @click="recover(e, 'receipt')">查询原回报</button
            ><button class="chip" :disabled="busy" @click="recover(e, 'send')">按原请求重试</button
            ><button class="chip" :disabled="busy" @click="recover(e, 'abandon')">结束原请求</button></view
          >
        </view>
      </view>
      <template v-if="mode !== 'history'">
        <view class="convert-fields">
          <view><text class="label">支付币种</text><SelectBox v-model="from" :options="coins" /></view>
          <button class="icon-btn switch-convert" aria-label="交换币种和账户" @click="swap">
            <Icon name="swap" />
          </button>
          <view><text class="label">到账币种</text><SelectBox v-model="to" :options="coins" /></view>
          <SelectBox v-model="payWallet" :options="walletKeys" :names="wallets" /><view /><SelectBox
            v-model="receiveWallet"
            :options="walletKeys"
            :names="wallets"
          />
        </view>
        <text class="small muted">可用 {{ available }} {{ from }}</text>
        <view class="form-row"
          ><text class="label">{{
            mode === 'recurring'
              ? '每期支付数量'
              : mode === 'instant' && unit === 'to'
                ? '指定到账数量'
                : '支付数量'
          }}</text>
          <view class="field"
            ><input
              v-model="amount"
              class="convert-amount"
              type="digit"
              :placeholder="'输入 ' + (mode === 'instant' && unit === 'to' ? to : from) + ' 数量'"
            />
            <button
              v-if="unit === 'from' || mode !== 'instant'"
              class="field-action"
              @click="amount = available"
            >
              全部
            </button></view
          >
        </view>
        <view v-if="mode === 'instant'" class="actions"
          ><button
            v-for="(s, k) in units"
            :key="k"
            class="chip"
            :class="{ on: unit === k }"
            @click="unit = k"
          >
            {{ s }}
          </button></view
        >
        <template v-if="mode === 'limit'">
          <view class="form-row"
            ><text class="label">目标汇率 · 1 {{ from }} 至少兑换多少 {{ to }}</text
            ><view class="field"
              ><input
                v-model="targetRate"
                class="convert-target"
                type="digit"
                placeholder="输入目标汇率" /></view
          ></view>
          <text v-if="minimum" class="small">最低到账 {{ minimum }} {{ to }}</text>
          <view class="form-row"
            ><text class="label">有效期</text
            ><view class="actions"
              ><button
                v-for="n in [1, 3, 7, 30]"
                :key="n"
                class="chip"
                :class="{ on: days === n }"
                @click="days = n"
              >
                {{ n }} 天
              </button></view
            ></view
          >
        </template>
        <view v-if="mode === 'recurring'" class="form-row"
          ><text class="label">执行周期</text
          ><view class="actions"
            ><button
              v-for="(s, k) in cadences"
              :key="k"
              class="chip"
              :class="{ on: cadence === k }"
              @click="cadence = k"
            >
              {{ s }}
            </button></view
          ></view
        >
        <view v-if="mode === 'recurring'" class="form-row"
          ><text class="label">首期执行</text
          ><view class="actions"
            ><button class="chip" :class="{ on: first === 'next' }" @click="first = 'next'">一个周期后</button
            ><button class="chip" :class="{ on: first === 'now' }" @click="first = 'now'">
              确认后立即执行
            </button></view
          ></view
        >
        <button class="btn primary wide section-gap" :disabled="busy || !!pending.length" @click="preview">
          {{ mode === 'instant' ? '预览报价' : '核对计划' }}
        </button>
      </template>
      <text v-if="message" class="small block section-gap" role="status">{{ message }}</text>
      <text v-if="error" class="down small block section-gap" role="alert">{{ error }}</text>
      <button v-if="lastFill && mode !== 'history'" class="text-btn" @click="showReceipt">
        查看本次成交
      </button>
    </view>
    <ConvertRecords
      v-if="mode === 'history'"
      :owner="owner"
      :revision="revision"
      :initial-fill="selectedFill" :initial-plan="initialPlan"
      @manage="manage"
      @opened="selectedFill = ''"
    />
    <Sheet v-if="confirmation" :title="confirmation.title" @close="close">
      <view class="convert-confirm">
        <template v-if="confirmation.quote">
          <text class="label">到账数量</text
          ><text class="h1 numeric">{{ confirmation.quote.receive }} {{ to }}</text>
          <text class="strong">支付 {{ confirmation.quote.pay }} {{ from }}</text>
          <text class="small">{{ wallets[payWallet] }} → {{ wallets[receiveWallet] }}</text>
          <text class="small"
            >1 {{ from }} ≈ {{ rate(confirmation.quote.pay, confirmation.quote.receive) }} {{ to }}</text
          >
          <text class="tiny muted"
            >报价含 {{ confirmation.quote.spreadBps / 100 }}% 点差 · 库存和可用余额在确认时核对</text
          >
          <text class="small quote-clock" role="status">{{
            left > 0 ? '报价剩余 ' + Math.ceil(left / 1000) + ' 秒' : '本次报价已到期'
          }}</text>
        </template>
        <template v-else
          ><text class="strong">{{ confirmation.summary }}</text
          ><text class="small">{{ confirmation.detail }}</text></template
        >
        <text v-if="error" class="down small" role="alert">{{ error }}</text>
        <button v-if="confirmation.quote && left <= 0" class="btn outline" :disabled="busy" @click="preview">
          重新获取报价
        </button>
        <button v-else class="btn primary" :disabled="busy || !!pending.length" @click="submit">
          {{ confirmation.label }}
        </button>
      </view>
    </Sheet>
    <Sheet v-if="rules" title="闪兑规则" @close="rules = false"
      ><view class="convert-confirm">
        <text
          >即时兑换以服务端两种币的有效参考价计算。报价含 0.10%
          点差，有效十秒。指定支付时到账向下取整，指定到账时支付向上取整，均按八位小数记账。</text
        >
        <text
          >限价计划冻结支付数量，达到最低到账数量且库存足够时整笔成交。取消、到期或账户受限会退回冻结资金。</text
        >
        <text
          >定期计划可选择确认后执行首期，或从一个周期后开始。按原定 UTC
          时刻执行，每月末遇短月会选当月最后一天。余额不足会暂停，行情或库存不可用会记录跳过。停机跨过多期时只处理最近到期的一期。</text
        >
      </view></Sheet
    >
  </view>
</template>
<script setup>
import { computed, ref, watch, onScopeDispose } from 'vue'
import Sheet from '../Sheet.vue'
import Icon from '../Icon.vue'
import SelectBox from './SelectBox.vue'
import ConvertRecords from './ConvertRecords.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { elapsed, useC2cTime } from '../../services/c2cClock.js'
import { token, request, refresh, livePage } from '../../services/platform.js'
import { pendingConversions, reserveConversion, conversionRequest } from '../../services/convert.js'
import {
  convertCoins as coins,
  convertWallets as wallets,
  convertModes,
  convertCadences as cadences,
  quantityText,
  samePair,
  acceptedQuote,
  quoteTimeLeft,
  exchangeRate as rate,
  limitMinimum
} from '../../utils/convert.js'
const p = defineProps({ data: Object, forFunding: Boolean, initialFill:String, initialPlan:String })
const owner = computed(() => p.data?.user?.id || ''),
  visible = useChartVisibility(),
  time = useC2cTime(visible)
const tabs = { ...convertModes, history: '兑换记录' },
  units = { from: '按支付数量', to: '按到账数量' },
  walletKeys = Object.keys(wallets)
const mode = ref(p.initialFill||p.initialPlan?'history':'instant'),
  unit = ref(p.forFunding ? 'to' : 'from'),
  from = ref(p.forFunding ? 'ETH' : 'USDT'),
  to = ref(p.forFunding ? 'USDT' : 'ETH'),
  payWallet = ref(p.forFunding ? 'spot' : 'funding'),
  receiveWallet = ref(p.forFunding ? 'funding' : 'spot')
const days = ref(7),
  cadence = ref('day'),
  first = ref('next'),
  amount = ref(''),
  targetRate = ref('')
const busy = ref(false),
  confirmation = ref(null),
  rules = ref(false),
  pending = ref([]),
  message = ref(''),
  error = ref(''),
  revision = ref(0),
  lastFill = ref(''),
  selectedFill = ref('')
const pair = computed(() => ({
  from: from.value,
  to: to.value,
  payWallet: payWallet.value,
  receiveWallet: receiveWallet.value
}))
const available = computed(
  () => p.data.wallets.find((w) => w.wallet === payWallet.value && w.asset === from.value)?.free || '0'
)
const minimum = computed(() => limitMinimum(amount.value.trim(), targetRate.value.trim()))
const left = computed(() => quoteTimeLeft(confirmation.value?.quote, confirmation.value?.start, time.value))
let version = 0
function close() {
  if (!busy.value) confirmation.value = null
}
function swap() {
  ;[from.value, to.value] = [to.value, from.value]
  ;[payWallet.value, receiveWallet.value] = [receiveWallet.value, payWallet.value]
  amount.value = ''
}
function showReceipt() {
  selectedFill.value = lastFill.value
  mode.value = 'history'
}
function reloadPending() {
  pending.value = pendingConversions(owner.value)
}
async function preview() {
  if (busy.value || pending.value.length) return
  error.value = ''
  message.value = ''
  confirmation.value = null
  const quantity = amount.value.trim(),
    chosen = pair.value
  if (chosen.from === chosen.to || !quantityText(quantity)) {
    error.value = '请选择不同币种并填写有效数量，最多八位小数'
    return
  }
  if (mode.value === 'instant') {
    const v = ++version,
      uid = owner.value,
      form = { pair: chosen, unit: unit.value, amount: quantity },
      start = elapsed()
    busy.value = true
    try {
      const q = await request('/convert/quote', 'POST', form)
      if (
        v !== version ||
        !visible.value ||
        owner.value !== uid ||
        mode.value !== 'instant' ||
        unit.value !== form.unit ||
        amount.value.trim() !== form.amount ||
        !samePair(pair.value, chosen)
      )
        return
      if (!acceptedQuote(q, uid, form)) throw Error('报价与当前兑换条款不符')
      time.value = elapsed()
      confirmation.value = {
        title: '确认闪兑报价',
        label: '确认兑换',
        quote: q,
        start,
        body: { kind: 'convert_accept', quote: q.id, proof: q.proof }
      }
    } catch (e) {
      if (v === version) error.value = e.message
    } finally {
      if (v === version) busy.value = false
    }
    return
  }
  const base = { kind: 'convert_plan', mode: mode.value, pair: chosen, quantity }
  if (mode.value === 'limit') {
    if (!minimum.value) {
      error.value = '请填写有效的目标汇率'
      return
    }
    confirmation.value = {
      title: '核对限价兑换',
      label: '确认限价计划',
      summary: '冻结 ' + quantity + ' ' + from.value + ' · 最低到账 ' + minimum.value + ' ' + to.value,
      detail:
        wallets[payWallet.value] +
        ' → ' +
        wallets[receiveWallet.value] +
        ' · 有效期 ' +
        days.value +
        ' 天，整笔成交',
      body: { ...base, minimum: minimum.value, days: days.value }
    }
  } else {
    confirmation.value = {
      title: '核对定期兑换',
      label: '确认定期计划',
      summary: cadences[cadence.value] + '支付 ' + quantity + ' ' + from.value + ' 兑换 ' + to.value,
      detail:
        wallets[payWallet.value] +
        ' → ' +
        wallets[receiveWallet.value] +
        (first.value === 'now' ? ' · 确认后立即执行首期。' : ' · 一个周期后执行首期。') +
        '每期按当时报价结算。',
      body: { ...base, cadence: cadence.value, first: first.value }
    }
  }
}
function manage(r, action) {
  if (busy.value || pending.value.length) return
  const cancel = action === 'cancel'
  confirmation.value = {
    title: cancel ? '取消兑换计划' : '恢复定期兑换',
    label: cancel ? '确认取消计划' : '确认恢复计划',
    summary: convertModes[r.mode] + ' · ' + r.quantity + ' ' + r.pair.from + ' → ' + r.pair.to,
    detail: cancel
      ? r.mode === 'limit'
        ? '未成交的冻结金额将退回支付账户。'
        : '之后的周期将停止执行。'
      : '从下一个原定周期执行，不补扣暂停期间的款项。',
    body: { kind: cancel ? 'convert_cancel' : 'convert_resume', plan: r.id, revision: r.revision }
  }
}
function applied(result) {
  confirmation.value = null
  if (result.state === 'posted') {
    const item = result.item
    lastFill.value = item.mode === 'instant' ? item.id : ''
    message.value =
      item.mode === 'instant' ? '已到账 ' + item.receive + ' ' + item.pair.to : '计划回执 ' + item.id
    revision.value++
    refresh(false).catch(() => {})
  } else
    message.value =
      result.state === 'abandoned' ? '原请求已结束' : '尚未收到入账回报，可按原编号重试或结束原请求'
}
async function recover(e, action, fresh = false) {
  if (busy.value) return
  const v = ++version
  busy.value = true
  error.value = ''
  try {
    const result = await conversionRequest(e, action)
    if (v === version) applied(result)
  } catch (err) {
    if (v !== version) return
    error.value = err.message
    if (fresh && err.status >= 400 && err.status < 500 && ![401, 429].includes(err.status)) {
      try {
        const result = await conversionRequest(e, 'abandon')
        if (v === version && result.state === 'posted') applied(result)
      } catch {}
    }
    if (v === version) confirmation.value = null
  } finally {
    if (v === version) {
      busy.value = false
      reloadPending()
    }
  }
}
function submit() {
  const item = confirmation.value
  if (!item || busy.value || pending.value.length) return
  if (item.quote && !quoteTimeLeft(item.quote, item.start, elapsed())) {
    error.value = '报价已到期，请重新获取'
    return
  }
  try {
    const e = reserveConversion(owner.value, item.body, item.quote)
    reloadPending()
    recover(e, 'send', true)
  } catch (err) {
    error.value = err.message
  }
}
watch(
  [() => mode.value, unit, from, to, payWallet, receiveWallet, amount, targetRate, days, cadence, first],
  () => {
    confirmation.value = null
    error.value = ''
  }
)
watch(
  [token, owner, visible],
  () => {
    version++
    busy.value = false
    confirmation.value = null
    rules.value = false
    lastFill.value = ''
    selectedFill.value = version===1 ? p.initialFill || '' : ''
    message.value = ''
    error.value = ''
    reloadPending()
    if (visible.value && token.value && pending.value.length) recover(pending.value[0], 'receipt')
  },
  { immediate: true, flush: 'sync' }
)
onScopeDispose(() => {
  version++
})
</script>
<style scoped>
.convert-fields {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto minmax(0, 1fr);
  align-items: end;
  gap: 8px;
  margin: 14px 0 8px;
}
.convert-fields .label {
  display: block;
  margin-bottom: 6px;
}
.switch-convert {
  align-self: end;
}
.convert-confirm,
.recover-entry {
  display: grid;
  gap: 12px;
}
.convert-recovery {
  margin: 10px 0;
}
.convert-records,
.convert-confirm {
  overflow-wrap: anywhere;
}
.quote-clock {
  font-variant-numeric: tabular-nums;
}
</style>
