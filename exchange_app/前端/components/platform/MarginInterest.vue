<template>
  <view class="interest-page">
    <view class="panel pad stack">
      <view class="markets">
        <button v-for="s in markets" :key="s" :class="{ active: s === symbol }" @click="select(s, 'USDT')">
          {{ s }}
        </button>
      </view>
      <view class="line">
        <text class="strong">{{ symbol }}/USDT 逐仓</text>
        <view class="assets">
          <button
            v-for="a in ['USDT', symbol]"
            :key="a"
            :class="{ active: a === asset }"
            @click="select(symbol, a)"
          >
            {{ a }}
          </button>
        </view>
      </view>
      <view v-if="error" class="line"
        ><text class="down small" role="alert">{{ error }}</text
        ><button class="text-btn" @click="log.read()">重试</button></view
      >
      <text v-else-if="!summary" class="small muted">正在核对借贷记录…</text>
      <template v-if="summary && !error">
        <view class="line small muted"
          ><text>当前应付利息 · {{ asset }}</text
          ><button class="text-btn small open-interest-days" @click="livePage('interestDays',{symbol,asset})">按日查看 ›</button></view
        >
        <text class="due">{{ summary.due }}</text>
        <view class="metrics">
          <view
            ><text>借款本金</text><text>{{ summary.principal }}</text></view
          >
          <view
            ><text>预计未来 24 小时利息</text><text>{{ summary.next24h }}</text></view
          >
          <view
            ><text>累计计息</text><text>{{ summary.accrued }}</text></view
          >
          <view
            ><text>累计付息</text><text>{{ summary.paid }}</text></view
          >
        </view>
        <view v-if="summary.opening !== '0'" class="line small"
          ><text>期初欠息</text><text>{{ summary.opening }}</text></view
        >
        <view class="line tiny muted">
          <text>北京 {{ stamp(summary.asOf) }}</text>
          <button class="text-btn small" :disabled="busy" @click="log.read()">
            {{ busy ? '更新中…' : '刷新' }}
          </button>
        </view>
        <view class="buttons" v-if="summary.principal !== '0' || summary.due !== '0'">
          <button class="btn outline" :disabled="restricted || busy" @click="pay('debt')">偿还本息</button>
          <button
            class="btn primary pay-interest"
            :disabled="restricted || busy || summary.due === '0'"
            @click="pay('interest')"
          >
            仅还利息
          </button>
        </view>
        <text v-if="restricted" class="small down">账户资金操作受限</text>
        <button class="line explain" @click="details = !details">
          <text>年化 {{ summary.annualPercent }}% · 未入账 {{ summary.pending }}</text
          ><text>{{ details ? '收起' : '计息说明' }} {{ details ? '−' : '+' }}</text>
        </button>
        <view v-if="details" class="tips small muted">
          <text
            >按未还本金 × 年化 {{ summary.annualPercent }}% × 秒数 ÷ 365 ÷ 86400 计算，利息不计复利。小于
            0.00000001 的余数累积到下一次计息，还清后清零。</text
          >
          <text
            >累计计息含已入账 {{ summary.booked }} 和本次未入账
            {{ summary.pending }}。期初欠息另计。应付利息等于期初欠息加累计计息，减去累计付息。</text
          >
          <text>借还时入账，查看账单不扣款。未来 24 小时按当前本金不变估算，实际以确认回执为准。</text>
        </view>
      </template>
    </view>
    <view v-if="summary && !error" class="panel pad stack">
      <view class="line"
        ><text class="h3">计息明细</text>
        <button v-if="keyId" class="text-btn small show-all" @click="keyId = ''">
          查看全部 {{ summary.count }} 笔
        </button>
        <text v-else class="small muted">{{ summary.count }} 笔 · 北京时间</text>
      </view>
      <text class="muted small" v-if="!items.length">{{
        keyId ? '未找到对应记录' : '该币种暂无借还记录'
      }}</text>
      <view v-for="r in items" :key="r.id" class="entry">
        <button class="line open-interest" @click="selected = r">
          <view class="left"
            ><text class="strong">{{ interestActions[r.state] }} · {{ loanSources[r.source] || '逐仓' }}</text
            ><text class="tiny muted">{{ stamp(r.created) }}</text></view
          >
          <view class="right">
            <text>{{ r.state === 'opening' ? '期初 ' + r.opening : '新增 ' + r.accrued }}</text>
            <text class="tiny muted">已付 {{ r.paid }} · 余 {{ r.after }}</text> </view
          ><text class="muted">›</text>
        </button>
      </view>
      <view v-if="next || trail.length" class="line">
        <button class="text-btn small" :disabled="!trail.length || busy" @click="log.back()">上一页</button>
        <text class="tiny muted">第 {{ trail.length + 1 }} 页</text>
        <button class="text-btn small" :disabled="!next || busy" @click="log.forward()">下一页</button>
      </view>
    </view>
    <Sheet v-if="selected" title="利息入账明细" @close="selected = null">
      <view class="interest-detail stack">
        <view class="line"
          ><text class="h3">{{ symbol }} 逐仓 · {{ asset }}</text
          ><text>{{ interestActions[selected.state] }}</text></view
        >
        <text class="small muted"
          >北京 {{ stamp(selected.created) }} · {{ loanSources[selected.source] || '逐仓' }}</text
        >
        <view v-for="f in fields" :key="f[0]" class="line small"
          ><text class="muted">{{ f[0] }}</text
          ><text class="strong">{{ f[1] }}</text></view
        >
        <text class="tiny muted" selectable>借还号 {{ selected.id }}</text>
        <view class="line links">
          <button
            v-if="selected.batch"
            class="text-btn small interest-batch"
            @click="livePage('walletRepay', { order: selected.batch })"
          >
            还款回执 ›
          </button>
          <button v-if="selected.movement" class="text-btn small interest-flow" @click="flows">
            钱包流水 #{{ selected.movement }} ›
          </button>
          <button
            v-if="selected.order"
            class="text-btn small"
            @click="livePage('orders', { section: 'orders', mode: 'margin', symbol, order: selected.order })"
          >
            关联委托 ›
          </button>
        </view>
        <button
          class="btn outline interest-help"
          @click="contactReceipt({ type: 'margin_interest', id: selected.id })"
        >
          带此凭证咨询客服
        </button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, watch } from 'vue'
import Sheet from '../Sheet.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import { profile, token, livePage, contactReceipt, request } from '../../services/platform.js'
import { venueSymbols } from '../../utils/venueMarkets.js'
import { loanSources } from '../../utils/marginCredit.js'
import { interestActions, validInterest } from '../../utils/marginInterest.js'
import { chartDate } from '../../utils/chart.js'
const props = defineProps({ owner: String, initialSymbol: String, initialAsset: String, reference: String })
const markets = venueSymbols.margin,
  symbol = ref(markets.includes(props.initialSymbol) ? props.initialSymbol : markets[0])
const asset = ref(props.initialAsset === symbol.value ? symbol.value : 'USDT'),
  keyId = ref(props.reference || '')
const visible = useChartVisibility(),
  session = token.value
const selected = shallowRef(null),
  details = ref(false)
const restricted = computed(() => !!(profile.value?.user?.frozen || profile.value?.user?.banned))
const scope = computed(() =>
  visible.value && profile.value?.user?.id === props.owner && session === token.value
    ? '/margin/interest?symbol=' +
      symbol.value +
      '&asset=' +
      asset.value +
      (keyId.value ? '&reference=' + encodeURIComponent(keyId.value) : '')
    : ''
)
const log = useExitPages(scope, {
  token,
  request,
  validate: (r) =>
    validInterest(r, props.owner, symbol.value, asset.value, keyId.value, trail.value[trail.value.length - 1])
})
const { page, items, trail, busy, next, error } = log
const summary = computed(() => page.value?.summary)
watch(scope, () => {
  selected.value = null
})
const stamp = (t) => chartDate(t * 1000, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss')
function select(s, a) {
  keyId.value = ''
  symbol.value = s
  asset.value = a
}
function pay(section) {
  livePage('walletRepay', { section, symbol: symbol.value, asset: asset.value })
}
function flows() {
  const r = selected.value
  livePage('orders', {
    section: 'flows',
    mode: 'margin:' + r.symbol,
    symbol: r.asset,
    movement: r.movement,
    order: r.state + '-' + r.id
  })
}
const fields = computed(() => {
  const r = selected.value
  return r
    ? [
        [interestActions[r.state] + '金额', r.amount],
        ['剩余本金', r.principalAfter],
        ...(r.state === 'opening'
          ? [['期初欠息', r.opening]]
          : [
              ['上笔欠息', r.before],
              ['本次新增利息', r.accrued],
              ['本次已付利息', r.paid]
            ]),
        ['入账后欠息', r.after]
      ]
    : []
})
</script>
<style scoped>
.interest-page,
.interest-detail,
.stack,
.tips {
  display: grid;
  gap: 10px;
  grid-template-columns: minmax(0, 1fr);
  overflow-wrap: anywhere;
  font-variant-numeric: tabular-nums;
  line-height: 1.5;
}
.line,
.markets,
.assets,
.buttons {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 7px;
}
.markets,
.assets {
  background: #f3f5f7;
  border-radius: 6px;
  padding: 3px;
  gap: 3px;
}
.markets button,
.assets button,
.explain,
.open-interest {
  background: transparent;
  color: #657284;
  font-size: 13px;
  padding: 6px 8px;
  line-height: 1.5;
  text-align: center;
}
.markets button,
.buttons button {
  flex: 1;
}
.markets .active,
.assets .active {
  background: #fff;
  color: #181a20;
  box-shadow: 0 1px 3px #0001;
  font-weight: 600;
  border-radius: 4px;
}
.metrics {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 10px;
}
.metrics view,
.left,
.right {
  display: flex;
  flex-direction: column;
  min-width: 0;
  gap: 2px;
}
.metrics text:first-child {
  font-size: 12px;
  color: #697586;
}
.metrics text:last-child {
  font-size: 14px;
  font-weight: 600;
}
.due {
  font-size: 26px;
  font-weight: 680;
  line-height: 1.2;
  margin-top: -5px;
}
.explain,
.open-interest {
  width: 100%;
  padding: 3px 0;
  font-size: 12px;
  text-align: left;
}
.entry {
  border-top: 1px solid #eef0f3;
  padding-top: 8px;
}
.open-interest {
  font-size: 13px;
  color: #181a20;
}
.right {
  margin-left: auto;
  text-align: right;
}
.links {
  flex-wrap: wrap;
}
.tips {
  background: #f7f8fa;
  padding: 10px;
  border-radius: 6px;
}
</style>
