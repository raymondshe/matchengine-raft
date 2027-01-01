<template>
  <view class="drop-page">
    <view class="panel pad stack">
      <view class="row-between">
        <view class="row gap8"><Coin code="XLAN" :size="26" /><text class="h3">星澜币 XLAN</text></view>
        <button class="text-btn drop-rules" @click="rules = true">分配规则</button>
      </view>
      <view class="row-between">
        <view
          ><text class="tiny muted block">资金账户持有</text
          ><text class="h2 numeric">{{ available ?? '—' }}</text></view
        >
        <button class="chip" @click="livePage('xlan')">获得与抵扣 ›</button>
      </view>
      <text class="small muted">按活动期间持有数量和时长自动分配。无需锁仓，奖励直接进入现货账户。</text>
    </view>
    <view class="panel pad stack">
      <view class="tabs">
        <button class="tab" :class="{ on: !mine }" @click="choose(false)">全部活动</button>
        <button class="tab drop-mine" :class="{ on: mine }" @click="choose(true)">我的奖励</button>
        <button class="text-btn" :disabled="busy" @click="read">刷新</button>
      </view>
      <view v-if="refId" class="row-between"
        ><text class="small">关联流水的空投凭证</text
        ><button class="text-btn" @click="choose(true)">显示全部</button></view
      >
      <view v-else class="drop-filters">
        <button
          class="chip"
          v-for="v in ['', ...dropCoins]"
          :key="v"
          :class="{ picked: coin === v }"
          @click="coin = v"
        >
          {{ v || '全部' }}
        </button>
      </view>
      <text v-if="error" class="down small" role="alert">{{ error }}</text>
      <text v-else-if="!items.length" class="small muted no-drops">{{
        busy ? '正在读取…' : refId ? '未找到本人回执' : mine ? '暂无奖励记录' : '暂无符合条件的持币空投'
      }}</text>
      <view v-for="row in list" :key="row.key" class="drop-row stack">
        <view class="row-between">
          <view class="row gap8"
            ><Coin :code="row.t.asset" :size="24" /><text class="strong"
              >{{ row.t.asset }} {{ mine ? '奖励' : '空投 #' + row.x.seq }}</text
            ></view
          >
          <text class="tiny badge" :class="{ muted: row.state !== 'credited' }">{{ label(row) }}</text>
        </view>
        <view class="numbers">
          <view
            ><text class="muted tiny block">本期预算</text
            ><text class="strong numeric">{{ row.t.budget }} {{ row.t.asset }}</text></view
          >
          <view class="result"
            ><text class="muted tiny block">我的奖励</text
            ><text class="strong numeric" :class="{ up: row.state === 'credited' }">{{
              row.m ? row.m.amount + ' ' + row.t.asset : '—'
            }}</text></view
          >
        </view>
        <text class="small muted">持仓统计 · {{ dropPeriod(row.t) }} · {{ date(row.t.endMs) }} 截止</text>
        <text v-if="!mine" class="small"
          >已发 {{ row.x.paid }} {{ row.t.asset }} · 已核对 {{ row.x.done }} / {{ row.t.holders }} 人</text
        >
        <text v-if="row.m" class="small"
          >平均计入 {{ averageHeld(row.m) }} XLAN · 占比 {{ sharePercent(row.m) }}</text
        >
        <view class="row-between">
          <button v-if="row.m" class="text-btn drop-detail" @click="open(row.m)">查看回执 ›</button>
          <button v-else class="text-btn" @click="details = row.x">活动详情 ›</button>
          <button v-if="row.m" class="text-btn drop-support" @click="contact(row.m)">咨询此奖励</button>
        </view>
      </view>
      <view v-if="trail.length || next" class="row-between">
        <button class="chip" :disabled="busy || !trail.length" @click="back">上一页</button>
        <text class="small muted">第 {{ trail.length + 1 }} 页</text>
        <button class="chip" :disabled="busy || !next" @click="forward">下一页</button>
      </view>
    </view>
    <Sheet v-if="rules" title="持币空投规则" @close="rules = false">
      <view class="explain stack">
        <text
          >星澜币来自本站收取手续费的成交，可用于抵扣。持币空投由管理员按期发布，奖励币种和金额以各期记录为准。</text
        >
        <text
          >系统按资金账户的历史 XLAN
          余额计算。每段只计入不超过个人上限的部分，乘以相应的持有毫秒数后相加。抵扣前的持有时长仍会计入。</text
        >
        <text
          >个人奖励 = 本期预算 × 个人权重 ÷
          全部权重。按八位小数向下取整，余数退回出资账户。低于最小单位时保留计算回执。</text
        >
        <text>按实际入账金额核对。分配不会消耗 XLAN，持有不保证有下一期活动。所有时间均为北京时间。</text>
      </view>
    </Sheet>
    <Sheet v-if="details" title="空投活动详情" @close="details = null">
      <view class="stack explain">
        <text class="strong"
          >{{ details.terms.budget }} {{ details.terms.asset }} ·
          {{ details.state === 'completed' ? '已结算' : '发放中' }}</text
        >
        <text>统计开始 {{ stamp(details.terms.startMs) }}</text
        ><text>统计截止 {{ stamp(details.terms.endMs) }}</text>
        <text>每人最多计入 {{ details.terms.cap }} XLAN</text>
        <text
          >预计到账 {{ details.terms.recipients }} 人 · 合计 {{ details.terms.planned }}
          {{ details.terms.asset }}</text
        >
        <text>取整余数 {{ details.terms.refund }} {{ details.terms.asset }}</text>
        <text class="tiny muted" selectable>活动 {{ details.id }}</text>
      </view>
    </Sheet>
    <Sheet v-if="entry" title="持币空投回执" @close="close">
      <view class="stack drop-proof">
        <view class="row-between"
          ><text class="h2 numeric">{{ entry.amount }} {{ entry.asset }}</text
          ><text class="small">{{ receiptStates[entry.state] }}</text></view
        >
        <text class="small muted">{{ stamp(entry.createdMs) }} · 北京时间</text>
        <text v-if="!entry.credit" class="small muted"
          >本次分配不足 0.00000001 {{ entry.asset }}，未产生资金变动。</text
        >
        <view class="math stack">
          <view class="line"
            ><text>空投预算</text><text>{{ entry.budget }} {{ entry.asset }}</text></view
          >
          <view class="line"
            ><text>个人上限</text><text>{{ entry.cap }} XLAN</text></view
          >
          <view class="line"
            ><text>平均计入持仓</text><text>{{ averageHeld(entry) }} XLAN</text></view
          >
          <view class="line"
            ><text>我的时间加权占比</text><text>{{ sharePercent(entry) }}</text></view
          >
          <text class="tiny muted"
            >奖励按完整权重计算，展示占比已截取。{{ verified ? '持币区间与到账金额已核对。' : '' }}</text
          >
        </view>
        <text v-if="entry.credit" class="small" selectable>现货账户流水 #{{ entry.credit }}</text>
        <view class="row-between">
          <button v-if="entry.credit" class="text-btn" @click="transfer">划转到资金账户</button>
          <button class="text-btn" @click="contact(entry)">咨询此奖励</button>
        </view>
        <text class="strong">计入的持币区间</text>
        <text class="tiny muted">{{ stamp(entry.startMs) }} 至 {{ stamp(entry.endMs) }}</text>
        <view v-for="s in spans" :key="s.startMs" class="stack interval">
          <text class="small">持有 {{ s.balance }} · 计入 {{ s.eligible }} XLAN</text>
          <text class="tiny muted">{{ stamp(s.startMs) }} 至 {{ stamp(s.endMs) }}</text>
          <view class="row-between">
            <text class="small numeric">{{ holdingTime(s.endMs - s.startMs) }}</text>
            <button class="text-btn drop-source" @click="livePage('xlan', { order: s.source })">
              对应 XLAN 变动 ›
            </button>
          </view>
        </view>
        <text v-if="problem" class="small down" role="alert">{{ problem }}</text>
        <button v-if="cursor !== null" :disabled="working" class="chip" @click="more">
          {{ working ? '正在核对…' : problem ? '重试' : '继续核对区间' }}
        </button>
        <text class="small">权重计算</text>
        <text class="tiny muted" selectable
          >{{ entry.budget }} × {{ entry.weight }} ÷ {{ entry.totalWeight }}，按八位小数向下取整。权重单位为
          0.00000001 XLAN 持有 1 毫秒。</text
        >
        <text class="tiny muted" selectable>活动 {{ entry.campaign }}</text>
        <text class="tiny muted" selectable>回执 {{ entry.id }}</text>
        <text class="tiny muted" selectable>快照摘要 {{ entry.commitment }}</text>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, shallowRef, watch, onScopeDispose } from 'vue'
import { token, request, profile, livePage, contactReceipt } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import { chartDate } from '../../utils/chart.js'
import {
  dropPeriod,
  averageHeld,
  holdingTime,
  sharePercent,
  dropCoins,
  receiptStates,
  validDropPage,
  verifySpans
} from '../../utils/xlanDrops.js'
import Coin from '../Coin.vue'
import Sheet from '../Sheet.vue'
const props = defineProps({ owner: String, reference: String })
const mine = ref(!!props.reference),
  refId = ref(props.reference || ''),
  coin = ref(''),
  visible = useChartVisibility()
const details = shallowRef(null),
  entry = shallowRef(null),
  rules = ref(false)
const stamp = (t) => chartDate(t, 'Asia/Shanghai', 'YYYY-MM-DD HH:mm:ss.SSS')
const date = (t) => chartDate(t, 'Asia/Shanghai', 'MM-DD HH:mm:ss')
const scope = computed(() => {
  if (!visible.value || !props.owner || props.owner !== profile.value?.user?.id) return ''
  return (
    '/xlan/drops' +
    (mine.value ? '/receipts' : '') +
    '?scope=mine' +
    (coin.value ? '&asset=' + coin.value : '') +
    (refId.value ? '&id=' + encodeURIComponent(refId.value) : '')
  )
})
const { page, items, next, trail, busy, error, read, forward, back } = useExitPages(scope, {
  token,
  request,
  interval: (r) => (r?.items.some((x) => x.state === 'paying') ? 2200 : 15000),
  revision: computed(() => profile.value?.accountStream?.cursor.movements),
  validate: (r) =>
    validDropPage(r, props.owner, { asset: coin.value, mine: mine.value, reference: refId.value })
})
const available = computed(
  () =>
    page.value?.available ??
    profile.value?.wallets?.find((x) => x.asset === 'XLAN' && x.wallet === 'funding')?.free ??
    '0'
)
const list = computed(() =>
  items.value.map((x) => {
    const m = mine.value ? x : x.mine
    return { x, m, key: x.id, t: mine.value ? x : x.terms, state: m?.state ?? x.state }
  })
)
const label = (r) => receiptStates[r.state] || (r.state === 'paying' ? '发放中' : '未参与')
const contact = (r) => contactReceipt({ type: 'xlan_drop', id: r.id })
function transfer() {
  livePage('funds', { mode: 'transfer', asset: entry.value.asset, from: 'spot', to: 'funding' })
}
function choose(value) {
  mine.value = value
  refId.value = ''
  coin.value = ''
}
const spans = shallowRef([]),
  cursor = ref(0),
  working = ref(false),
  problem = ref(''),
  verified = ref(false)
let version = 0,
  through,
  sum
function close() {
  version++
  entry.value = null
  details.value = null
  rules.value = false
  working.value = false
  spans.value = []
  verified.value = false
  cursor.value = 0
  problem.value = ''
}
function open(r) {
  close()
  entry.value = r
  through = r.startMs
  sum = '0'
  more()
}
async function more() {
  const item = entry.value
  if (!item || working.value || cursor.value === null || item.owner !== props.owner) return
  const v = ++version
  working.value = true
  problem.value = ''
  try {
    const r = await request('/xlan/drops/basis?id=' + encodeURIComponent(item.id) + '&offset=' + cursor.value)
    if (v !== version) return
    const p = verifySpans(r, item, cursor.value, through, sum)
    through = p.through
    sum = p.sum
    cursor.value = p.next
    spans.value = spans.value.concat(r.items)
    verified.value = p.next === null
  } catch (e) {
    if (v === version) problem.value = e.message
  } finally {
    if (v === version) working.value = false
  }
}
watch([scope, token, () => props.owner], close)
onScopeDispose(() => {
  version++
})
</script>
<style scoped>
.drop-page {
  display: grid;
  gap: 10px;
  min-width: 0;
  overflow-wrap: anywhere;
}
.drop-page .stack,
.drop-proof,
.explain {
  gap: 10px;
}
.drop-page .tabs {
  display: flex;
  gap: 16px;
  align-items: center;
}
.tabs .text-btn {
  margin-left: auto;
}
.drop-filters {
  display: grid;
  grid-template-columns: repeat(6, minmax(0, 1fr));
  gap: 4px;
}
.drop-filters .chip {
  font-size: 12px;
  padding: 6px 0;
  justify-content: center;
}
.picked {
  background: #fff1bd;
  color: #1e2329;
  font-weight: 600;
}
.drop-row {
  padding: 13px 0 10px;
  border-top: 1px solid #edf0f4;
}
.numbers {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 8px;
}
.result {
  text-align: right;
}
.numbers .strong {
  font-size: 16px;
  line-height: 1.55;
}
.badge {
  border-radius: 4px;
  padding: 3px 6px;
  color: #087854;
  background: #eaf8f3;
}
.badge.muted {
  background: #f5f6f8;
  color: #5f6978;
}
.no-drops {
  padding: 26px 0;
  text-align: center;
}
.explain,
.drop-proof {
  font-size: 13px;
  line-height: 1.55;
  overflow-wrap: anywhere;
}
.math {
  border-radius: 6px;
  background: #f6f7fa;
  padding: 12px;
}
.line {
  display: flex;
  justify-content: space-between;
  gap: 8px;
}
.line text:last-child {
  text-align: right;
  font-variant-numeric: tabular-nums;
}
.interval {
  border-top: 1px solid #eff1f4;
  padding-top: 8px;
}
.drop-proof .interval {
  gap: 4px;
}
.drop-proof .text-btn,
.drop-row .text-btn {
  font-size: 12px;
  padding: 3px 0;
}
</style>
