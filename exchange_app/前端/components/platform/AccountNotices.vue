<template>
  <view class="account-notices">
    <view class="notice-tools">
      <button
        v-for="(label, i) in ['全部', '未读']"
        :key="label"
        :class="['chip', { on: unread === (i === 1) }]"
        :disabled="acting"
        @click="unread = i === 1"
      >
        {{ label }}
      </button>
      <button class="text-btn small toggle-dot" :disabled="acting || !status" @click="toggle">
        {{ status?.muted ? '开启红点' : '关闭红点' }}
      </button>
    </view>
    <view class="notice-summary row-between">
      <text class="small muted"
        >{{ trades ? '逐笔成交' : '资金变动' }} ·
        {{ status?.muted ? '已静音' : status?.unread ? '有未读' : '无未读' }}</text
      >
      <button
        v-if="!trail.length && status?.unread && items.length"
        class="text-btn small read-lane"
        :disabled="busy || acting"
        @click="mark(items[0], true)"
      >
        本类全部已读
      </button>
    </view>
    <text v-if="error || issue" class="down small block" role="alert">{{ error || issue }}</text>
    <button
      v-for="n in items"
      :key="n.key"
      class="activity-row"
      :aria-label="heading(n.item) + (n.read ? ' 已读' : ' 未读')"
      @click="detail(n)"
    >
      <view class="coin-dot"
        ><Coin :code="trades ? n.item.symbol : n.item.asset" :size="26" /><view
          v-if="!n.read"
          class="new-dot"
      /></view>
      <view class="notice-info">
        <view class="notice-line">
          <text class="strong notice-title">{{ heading(n.item) }}</text>
          <text class="numeric strong notice-value" :class="tint(n.item)">{{ quantity(n.item) }}</text>
        </view>
        <view class="notice-line tiny muted">
          <text
            >{{ walletName(n.item.wallet)
            }}{{
              trades
                ? ' · ' + (n.item.role === 'maker' ? '挂单' : n.item.role === 'taker' ? '吃单' : '成交')
                : n.item.free_delta === '0'
                  ? ' · 冻结变动'
                  : ''
            }}</text
          >
          <text>{{ time(n.item, true) }}</text>
        </view>
        <view v-if="trades" class="notice-line small">
          <text>成交价 {{ n.item.price }}</text>
          <text class="numeric" v-if="n.item.realizedPnl !== null"
            >平仓盈亏 {{ signedFunding(n.item.realizedPnl) }} USDT</text
          >
          <text v-else class="numeric">{{ n.item.amount }} USDT</text>
        </view>
      </view>
    </button>
    <view v-if="!items.length && !error" class="notice-empty muted small">
      {{ busy ? '读取中…' : unread ? '没有未读通知' : trades ? '暂无成交记录' : '暂无资金通知' }}
    </view>
    <view class="pager">
      <button v-if="trail.length" class="chip" :disabled="busy || acting" @click="back">上一页</button>
      <button class="text-btn small refresh-notices" :disabled="busy || acting" @click="read">刷新</button>
      <button v-if="next" class="chip" :disabled="busy || acting" @click="forward">下一页</button>
    </view>
    <text class="tiny muted block note"
      >{{
        trades
          ? '每笔成交单独记录，挂单进度可在订单与流水中查看。'
          : '显示充提、划转、站内收付、C2C、借还、资金费和奖励等变动。全部记录以资金流水为准。'
      }}关闭红点只影响本类的铃铛提示。</text
    >
    <Sheet v-if="selected" :title="heading(selected)" @close="selected = null">
      <view class="notice-detail">
        <view class="focus-value numeric" :class="tint(selected)">{{ quantity(selected) }}</view>
        <view class="kv"
          ><text>账户</text><text>{{ walletName(selected.wallet) }}</text></view
        >
        <view class="kv"
          ><text>北京时间</text><text>{{ time(selected) }}</text></view
        >
        <template v-if="trades">
          <view class="kv"
            ><text>成交价</text><text>{{ selected.price }} USDT</text></view
          >
          <view class="kv"
            ><text>{{ selected.venue === 'perp' ? '名义金额' : '成交额' }}</text
            ><text>{{ selected.amount }} USDT</text></view
          >
          <view v-if="selected.role" class="kv"
            ><text>成交方式</text><text>{{ selected.role === 'maker' ? '挂单' : '吃单' }}</text></view
          >
          <view v-if="selected.realizedPnl !== null" class="kv"
            ><text>平仓盈亏</text><text>{{ signedFunding(selected.realizedPnl) }} USDT</text></view
          >
          <view class="kv"
            ><text>手续费</text
            ><text>{{ selected.commission ? paidFeeText(selected.commission) : '详见委托回执' }}</text></view
          >
          <view class="kv"
            ><text>成交编号</text><text>#{{ selected.seq }}</text></view
          >
        </template>
        <template v-else>
          <view class="changes numeric">
            <text></text><text>变动</text><text>变动后</text> <text>可用</text
            ><text>{{ signedFunding(selected.free_delta) }}</text
            ><text>{{ selected.free_after }}</text> <text>冻结</text
            ><text>{{ signedFunding(selected.held_delta) }}</text
            ><text>{{ selected.held_after }}</text>
          </view>
          <view class="kv"
            ><text>流水编号</text><text>#{{ selected.seq }}</text></view
          >
          <view v-if="selected.refund_original" class="kv"
            ><text>原单号</text><text class="ref" selectable>{{ selected.refund_original }}</text></view
          >
        </template>
        <view class="kv"
          ><text>{{ trades ? '委托号' : '业务编号' }}</text
          ><text class="ref" selectable>{{ trades ? selected.order : selected.ref }}</text></view
        >
        <text v-if="issue" class="small block down" role="alert">{{ issue }}</text>
        <view class="notice-buttons">
          <button v-if="support" class="text-btn small notice-help" @click="help(support)">
            咨询客服
          </button>
          <button
            v-if="trades"
            class="text-btn small notice-chart"
            @click="openLinked('fillChart', { order: selected.order, fill: selected.seq })"
          >
            成交 K 线
          </button>
          <button
            v-else-if="source"
            class="text-btn small notice-source"
            @click="openLinked(source[0], source[1])"
          >
            {{ source[2] }}
          </button>
        </view>
        <button class="btn primary wide open-record" @click="openRecord">
          {{ trades ? '查看原委托成交' : '定位资金流水' }}
        </button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, onBeforeUnmount } from 'vue'
import {
  profile,
  token,
  request,
  refresh,
  walletName,
  livePage,
  contactReceipt
} from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import { chartDate } from '../../utils/chartTime.js'
import { signedFunding } from '../../utils/perpFunding.js'
import { paidFeeText } from '../../utils/tradeFees.js'
import { validNoticeSummary } from '../../utils/noticeState.js'
import {
  validNoticePage,
  tradeTitle,
  cashTitle,
  supportLink,
  sourceLink,
  noticeJournal
} from '../../utils/accountNotices.js'
import Coin from '../Coin.vue'
import Sheet from '../Sheet.vue'
const p = defineProps({ lane: String, owner: String })
const owner = p.owner,
  lane = p.lane,
  session = token.value,
  trades = lane === 'trades'
const unread = ref(false),
  acting = ref(false),
  issue = ref(''),
  selected = ref(null)
const visible = useChartVisibility()
let active = true
onBeforeUnmount(() => {
  active = false
})
const current = () => active && token.value === session && profile.value?.user.id === owner
const route = computed(() =>
  visible.value && current() ? '/notices?lane=' + lane + '&unread=' + unread.value : ''
)
const { items, next, trail, forward, back, read, busy, error, page } = useExitPages(route, {
  request,
  token,
  pageSize: 16,
  interval: 15000,
  revision: () => {
    const c = profile.value?.accountStream?.cursor
    return c?.notices + ':' + c?.[trades ? 'fills' : 'movements']
  },
  validate: (r) => validNoticePage(r, owner, lane, unread.value)
})
const status = computed(() => page.value?.summary?.[lane] || profile.value?.accountStream?.notices?.[lane])
const source = computed(() => (selected.value && !trades ? sourceLink(selected.value) : null))
const support = computed(() => (selected.value ? supportLink(selected.value) : null))
const heading = (r) => (trades ? tradeTitle(r) : cashTitle(r))
const delta = (r) => (r.free_delta === '0' ? r.held_delta : r.free_delta)
const quantity = (r) => (trades ? r.quantity + ' ' + r.symbol : signedFunding(delta(r)) + ' ' + r.asset)
const tint = (r) => (trades ? (r.side === 'buy' ? 'up' : 'down') : delta(r).startsWith('-') ? 'down' : 'up')
const time = (r, short = false) =>
  chartDate(
    trades ? r.atMs : r.created * 1000,
    'Asia/Shanghai',
    short
      ? 'MM-DD HH:mm:ss'
      : trades && r.precision === 'ms'
        ? 'YYYY-MM-DD HH:mm:ss.SSS'
        : 'YYYY-MM-DD HH:mm:ss'
  )
async function save(path, body, valid) {
  if (!current() || acting.value) return
  acting.value = true
  issue.value = ''
  try {
    const data = await request('/notices/' + path, 'POST', { lane, owner, ...body })
    if (!current()) return
    if (data.owner !== owner || data.lane !== lane || !validNoticeSummary(data.summary) || !valid(data))
      throw Error('请刷新核对通知状态')
  } catch (e) {
    if (current()) issue.value = e.message || '未能更新状态，请刷新'
  } finally {
    if (current()) {
      try {
        await Promise.all([read(), refresh()])
      } catch {
        if (current()) issue.value = '通知同步中断，请刷新'
      }
    }
    acting.value = false
  }
}
function mark(n, through) {
  if (!n || (!through && n.read)) return
  return save('read', { key: n.key, through }, (r) => r.key === n.key && r.through === through)
}
function toggle() {
  const muted = !status.value.muted
  return save(
    'preference',
    { muted, revision: status.value.revision },
    (r) => r.summary[lane].muted === muted
  )
}
function detail(n) {
  if (!current() || acting.value) return
  issue.value = ''
  selected.value = n.item
  mark(n, false)
}
function openLinked(screen,opts) {
  if (!current()) return
  selected.value = null
  livePage(screen,opts)
}
function help(receipt) {
  if (!current()) return
  selected.value = null
  contactReceipt(receipt)
}
function openRecord() {
  const r = selected.value
  if (!current() || !r) return
  openLinked(
    'orders',
    trades ? { section: 'executions', mode: r.wallet, symbol: r.symbol, order: r.order } : noticeJournal(r)
  )
}
</script>
<style scoped>
.account-notices {
  min-width: 0;
  overflow-wrap: anywhere;
}
.notice-tools,
.pager,
.notice-buttons {
  display: flex;
  align-items: center;
  gap: 7px;
}
.notice-tools {
  margin: 4px 0 8px;
}
.toggle-dot {
  margin-left: auto;
}
.notice-summary {
  min-height: 30px;
  margin-bottom: 4px;
}
.activity-row {
  display: flex;
  gap: 9px;
  text-align: left;
  width: 100%;
  padding: 13px 0;
  border-top: 1px solid var(--line);
  border-radius: 0;
  font-size: 14px;
  line-height: 1.45;
  white-space: normal;
}
.activity-row:active {
  background: #f8f9fa;
}
.notice-info {
  flex: 1;
  min-width: 0;
  display: grid;
  gap: 4px;
}
.coin-dot {
  flex: none;
  position: relative;
  margin-top: 2px;
}
.new-dot {
  width: 7px;
  height: 7px;
  border: 1px solid white;
  background: #f6465d;
  border-radius: 50%;
  position: absolute;
  right: -2px;
  top: -2px;
}
.notice-line,
.kv {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
}
.notice-line > :last-child,
.kv > :last-child {
  min-width: 0;
  text-align: right;
  margin-left: auto;
}
.notice-line .notice-value {
  overflow-wrap: anywhere;
}
.notice-detail {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 11px;
  font-size: 13px;
}
.focus-value {
  font-size: 23px;
  font-weight: 650;
  margin-bottom: 5px;
  line-height: 1.3;
}
.kv {
  flex-wrap: nowrap;
  gap: 12px;
}
.kv > :first-child {
  color: #707a8a;
  flex: none;
}
.ref {
  font:
    12px/1.5 ui-monospace,
    monospace;
  text-wrap: balance;
  word-break: normal;
  overflow-wrap: anywhere;
}
.changes {
  display: grid;
  grid-template-columns: auto repeat(2, minmax(0, 1fr));
  text-align: right;
  gap: 8px 5px;
  background: #f6f7f9;
  border-radius: 6px;
  padding: 10px;
  font-size: 12px;
}
.changes > :nth-child(3n + 1) {
  text-align: left;
}
.changes > :nth-child(-n + 3),
.changes > :nth-child(3n + 1) {
  color: #707a8a;
}
.notice-empty {
  text-align: center;
  padding: 36px 0;
}
.pager {
  margin: 10px 0;
  justify-content: space-between;
}
.pager > :only-child {
  margin: auto;
}
.notice-buttons {
  justify-content: space-between;
  min-height: 28px;
}
.notice-buttons:empty {
  display: none;
}
.note {
  line-height: 1.5;
}
@media (max-width: 360px) {
  .activity-row {
    font-size: 13px;
    gap: 6px;
  }
  .notice-detail {
    font-size: 12px;
  }
  .ref {
    font-size: 11px;
  }
  .focus-value {
    font-size: 20px;
  }
}
</style>
