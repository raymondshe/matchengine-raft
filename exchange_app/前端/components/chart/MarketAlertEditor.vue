<template>
  <AuthBox v-if="!token" />
  <view v-else class="alert-editor">
    <view class="row-between">
      <view
        ><text class="h3">{{ symbol }}</text
        ><text class="muted small block">{{ alertSources[source] }} · {{ periodName[interval] }}</text></view
      >
      <button class="text-btn" @click="manage">管理提醒</button>
    </view>
    <view class="alert-quote">
      <view v-if="sample">
        <text class="strong numeric">{{ sample.price }} {{ unit }}</text>
        <text v-if="sample.change24h != null" class="small block">24 小时涨跌 {{ sample.change24h }}%</text>
        <text class="tiny muted block"
          >{{ chartClockLabel(sample.atMs, zone, 'YYYY-MM-DD HH:mm:ss.SSS') }} {{ zoneName(zone) }}</text
        >
      </view>
      <text v-else class="small muted">{{ quoteError || (loading ? '读取行情中…' : '该市场尚无记录') }}</text>
      <button class="text-btn" :disabled="loading" @click="loadQuote">刷新行情</button>
    </view>
    <template v-if="added">
      <text class="strong alert-added">提醒已创建</text>
      <text class="small block"
        >{{ alertConditionText(added.body) }} · {{ alertFrequencies[added.body.frequency] }}</text
      >
      <text v-if="added.body.condition.startsWith('change_')" class="small block"
        >创建基准 {{ added.basePrice }} · 触发阈值 {{ added.target }} {{ unit }}</text
      >
      <text class="tiny muted block">有效至 {{ chartClockLabel(added.expiresMs, zone) }} {{ zoneName(zone) }}</text>
      <button class="btn outline wide" @click="another">继续添加</button>
    </template>
    <template v-else>
      <text class="label">提醒条件</text>
      <view class="alert-conditions">
        <button
          v-for="(text, key) in alertConditions"
          :key="key"
          :class="['choice', { active: modelValue.condition === key }]"
          @click="condition(key)"
        >
          {{ text }}
        </button>
      </view>
      <text class="label">{{ percentage ? '幅度' : '目标价格' }}</text>
      <view class="field">
        <input
          type="digit"
          :value="modelValue.value"
          :placeholder="percentage ? '输入百分比' : '输入提醒价格'"
          @input="update({ value: $event.detail.value })"
        />
        <text>{{ percentage ? '%' : unit }}</text>
      </view>
      <view v-if="!percentage && (quotes.length || pickable)" class="alert-prices">
        <button v-for="q in quotes" :key="q.field" class="chip" @click="update({ value: q.price })">
          {{ priceFields[q.field] }} {{ q.price }}
        </button>
        <button v-if="pickable" class="chip pick-alert-price" @click="$emit('pick')">在主图上选价</button>
      </view>
      <text class="label">提醒频率</text>
      <view class="alert-frequencies">
        <button
          v-for="(text, key) in alertFrequencies"
          :key="key"
          :class="['choice', { active: modelValue.frequency === key }]"
          @click="update({ frequency: key })"
        >
          {{ text }}
        </button>
      </view>
      <text class="tiny muted block">{{ hint }}服务器持续监测 90 天，触发记录保存在账户通知中心。</text>
      <text v-if="error" class="warning-text block">{{ error }}</text>
      <button
        class="btn primary wide create-price-alert"
        :disabled="busy || !modelValue.value"
        @click="create"
      >
        {{ busy ? '提交中…' : '创建提醒' }}
      </button>
    </template>
  </view>
</template>
<script setup>
import { ref, computed, watch, onBeforeUnmount } from 'vue'
import AuthBox from '../platform/AuthBox.vue'
import { profile, token, request, command, livePage } from '../../services/platform.js'
import {
  alertBody,
  alertConditions,
  alertConditionText,
  alertFrequencies,
  alertMetric,
  alertSources,
  alertQuoteUnit,
  isPercentAlert
} from '../../utils/priceAlerts.js'
import { priceFields } from '../../utils/orderTicket.js'
import { chartClockLabel, zoneName, periodName } from '../../utils/chart.js'
const p = defineProps({
  source: String,
  symbol: String,
  interval: String,
  zone: { type: String, default: 'Asia/Shanghai' },
  modelValue: Object,
  quotes: { type: Array, default: () => [] },
  pickable: Boolean
})
const emit = defineEmits(['update:modelValue', 'pick', 'dismiss'])
const sample = ref(null),
  quoteError = ref(''),
  error = ref(''),
  added = ref(null),
  loading = ref(false),
  busy = ref(false)
const metric = computed(() => alertMetric(p.modelValue.condition)),
  percentage = computed(() => isPercentAlert(p.modelValue.condition))
const unit = computed(() => alertQuoteUnit(p.symbol))
const hint = computed(() => {
  if (p.modelValue.condition.startsWith('change_')) return '涨跌幅以创建时服务端确认的参考价为基准。'
  if (metric.value === 'day')
    return p.source === 'spot'
      ? '按币安发布的滚动 24 小时报价判断。'
      : p.source === 'mark'
        ? '涨跌以 24 小时前同分钟的公开标记开盘价为基准。'
        : '按滚动 24 小时窗口内第一条市场记录计算涨跌。'
  return ['venue-mark','venue-margin-mark','venue-index','mark'].includes(p.source)
    ? '按所选参考价的采样判断。'
    : '按该市场的实际成交穿越目标价格判断。'
})
const update = (fields) => emit('update:modelValue', { ...p.modelValue, ...fields })
function condition(key) {
  if (key === p.modelValue.condition) return
  const threshold =
    isPercentAlert(key) === percentage.value
      ? p.modelValue.value
      : isPercentAlert(key)
        ? ''
        : sample.value?.price || ''
  update({ condition: key, value: threshold })
}
let readVersion = 0,
  submission = 0
async function loadQuote() {
  const n = ++readVersion,
    owner = profile.value?.user?.id,
    session = token.value
  const src = p.source,
    sym = p.symbol,
    m = metric.value
  loading.value = !!owner
  quoteError.value = ''
  if (!owner) {
    sample.value = null
    return
  }
  try {
    const r = await request(
      '/price-alerts/quote?source=' +
        encodeURIComponent(src) +
        '&symbol=' +
        encodeURIComponent(sym) +
        '&metric=' +
        m
    )
    if (n !== readVersion || token.value !== session) return
    if (
      r.owner !== owner ||
      r.source !== src ||
      r.symbol !== sym ||
      r.metric !== m ||
      (r.sample !== null &&
        (!r.sample || !(Number(r.sample.price) > 0) || !Number.isSafeInteger(r.sample.atMs)))
    )
      throw Error('行情与当前账户或市场不一致')
    sample.value = r.sample
  } catch (e) {
    if (n === readVersion) {
      sample.value = null
      quoteError.value = e.message
    }
  } finally {
    if (n === readVersion) loading.value = false
  }
}
watch(
  [() => p.source, () => p.symbol, metric, () => profile.value?.user?.id, token],
  () => {
    sample.value = null
    loadQuote()
  },
  { immediate: true }
)
watch([() => p.source, () => p.symbol, () => p.interval, token], () => {
  submission++
  added.value = null
  error.value = ''
  busy.value = false
})
onBeforeUnmount(() => {
  readVersion++
  submission++
})
async function create() {
  if (busy.value) return
  const n = ++submission
  error.value = ''
  busy.value = true
  try {
    const body = alertBody(p.source, p.symbol, p.interval, p.modelValue),
      result = await command(body)
    if (n === submission) added.value = { ...result, body }
  } catch (e) {
    if (n === submission) error.value = e.message
  } finally {
    if (n === submission) busy.value = false
  }
}
function another() {
  added.value = null
  error.value = ''
  update({ value: '' })
  loadQuote()
}
function manage() {
  emit('dismiss')
  livePage('alerts', { section: 'active', source: p.source, symbol: p.symbol })
}
</script>
<style scoped>
.alert-editor {
  display: grid;
  gap: 10px;
}
.alert-quote {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 9px 10px;
  border: 1px solid #e5e9eb;
  border-radius: 8px;
}
.alert-conditions,
.alert-frequencies {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.alert-editor .choice {
  padding: 6px 9px;
  min-height: 30px;
  background: #f4f5f6;
  border-radius: 5px;
  font-size: 11px;
  color: #46535d;
}
.alert-editor .choice.active {
  background: #fff1c1;
  color: #684e04;
  box-shadow: inset 0 0 0 1px #e6c75e;
}
.alert-prices {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.alert-prices .chip {
  font-size: 10px;
}
.alert-added {
  color: #08795c;
}
</style>
