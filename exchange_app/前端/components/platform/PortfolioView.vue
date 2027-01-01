<template>
  <view class="portfolio-page stack">
    <view class="panel pad overview">
      <view class="line">
        <button class="hide-toggle" :aria-label="hidden ? '显示资产' : '隐藏资产'" @click="toggleBalances">
          <text>净资产估值 · USDT</text><Icon :name="hidden ? 'eyeoff' : 'eye'" :size="16" />
        </button>
        <button class="text-btn pf-refresh" :disabled="busy" @click="read">
          {{ busy ? '刷新中' : '刷新' }} ↻
        </button>
      </view>
      <text class="net-total numeric">{{ mask(formatValue(wallet?.total.net)) }}</text>
      <text class="warning-text" v-if="error" role="alert">{{ error }}</text>
      <template v-if="wallet && !hidden">
        <view class="line caption">
          <text>北京 {{ beijing(wallet.asOfMs) }}</text>
          <button class="text-btn pf-prices" @click="basis = true">估值依据 ›</button>
        </view>
        <view class="notice" v-if="missing.length"
          >{{ missing.join('、') }} 报价未更新，受影响的估值暂不展示。</view
        >
        <view class="notice" v-if="!wallet.reconciled"
          >冻结金额与业务占用存在差异，请刷新或联系平台客服。</view
        >
        <view class="formula">
          <view
            ><text>资产总值</text><text class="number">{{ formatValue(wallet.total.gross) }}</text></view
          >
          <view
            ><text>逐仓负债</text><text class="number">{{ formatValue(wallet.total.debt) }}</text></view
          >
          <button @click="livePage('pnl')">
            <text>合约浮盈亏 ›</text
            ><text class="number" :class="tone(wallet.total.unrealized)">{{
              signed(wallet.total.unrealized)
            }}</text>
          </button>
        </view>
        <view v-if="chart.length" class="mix">
          <view class="line"
            ><text class="strong">资产分布</text><text class="caption">按资产总值</text></view
          >
          <view class="allocation-bar">
            <view
              v-for="g in chart"
              :key="g.key"
              :style="{ width: g.ratio + '%', background: color(g.key) }"
            />
          </view>
          <view class="legend">
            <button v-for="g in chart" :key="g.key" @click="jump(g.key)">
              <view class="dot" :style="{ background: color(g.key) }" />
              <text>{{ g.key }}</text
              ><text class="caption">{{ shareLabel(g.ratio) }}</text>
            </button>
          </view>
        </view>
      </template>
      <view class="line" v-if="!hidden && wallet">
        <button class="text-btn open-locks" @click="onlyLocks = !onlyLocks">
          {{ onlyLocks ? '查看全部资产' : '冻结明细 · ' + numLocks + ' 笔' }} ›
        </button>
        <button class="text-btn open-spot-basis" @click="livePage('spotBasis')">现货成本 ›</button>
        <button class="text-btn open-balance-days" @click="livePage('balanceDays')">余额走势 ›</button>
        <button class="text-btn" @click="livePage('orders', { section: 'flows' })">资金流水 ›</button>
      </view>
    </view>
    <view class="panel pad distribution">
      <view class="line switches">
        <view class="buttons">
          <button class="tab coin-tab" :class="{ on: by === 'asset' }" @click="choose('asset')">
            按币种
          </button>
          <button class="tab pocket-tab" :class="{ on: by === 'wallet' }" @click="choose('wallet')">
            按账户
          </button>
        </view>
        <button
          v-if="!hidden"
          role="checkbox"
          :aria-checked="tiny"
          class="small-toggle"
          @click="tiny = !tiny"
        >
          <text class="box-check" :class="{ yes: tiny }">{{ tiny ? '✓' : '' }}</text
          >隐藏小额
        </button>
      </view>
      <view class="search-row">
        <Icon name="search" :size="16" />
        <input class="search-input" placeholder="搜索币种或账户" v-model="query" maxlength="32" />
        <button v-if="query" class="clear" @click="query = ''">清空</button>
      </view>
      <view class="line" v-if="onlyLocks && !hidden"
        ><text class="caption">仅显示有业务占用的账户</text
        ><button class="text-btn" @click="onlyLocks = false">显示全部</button></view
      >
      <text class="caption" v-if="tiny && !hidden">小于 1 USDT 的资产已隐藏，有冻结或负债的仍显示。</text>
      <view class="line caption headings">
        <text>{{ by === 'asset' ? '币种 / 数量' : '账户 / 资产种类' }}</text
        ><text>净值估算 · USDT</text>
      </view>
      <view v-for="g in filtered" :key="g.key" :class="['group', by + '-' + g.key.replace(':', '-')]">
        <button class="line group-head" :aria-expanded="opened === g.key && !hidden" @click="select(g.key)">
          <view class="group-name">
            <Coin v-if="by === 'asset'" :code="g.key" :size="29" />
            <view class="wallet-icon" v-else><Icon name="wallet" :size="18" /></view>
            <view class="labels">
              <text class="strong">{{ by === 'asset' ? g.key : walletName(g.key) }}</text>
              <text class="caption">{{
                mask(by === 'asset' ? quantity(g.items) : g.items.length + ' 种资产')
              }}</text>
            </view>
          </view>
          <view class="line prices">
            <view class="labels">
              <text class="strong">{{ mask(g.excluded ? '不计估值' : formatValue(g.net)) }}</text>
              <view v-if="!hidden" class="chips">
                <text v-if="g.debt" class="hold">有负债</text>
                <text v-if="g.held" class="hold">有冻结</text>
                <text v-if="!g.held && !g.debt" class="caption">{{
                  g.excluded ? '站内权益' : shareLabel(g.ratio)
                }}</text>
              </view>
            </view>
            <view v-if="!hidden" :style="{ transform: opened === g.key ? 'rotate(180deg)' : 'none' }"
              ><Icon name="down" :size="12"
            /></view>
          </view>
        </button>
        <view class="pockets" v-if="!hidden && opened === g.key">
          <view class="pocket" v-for="r in shownRows(g.items)" :key="r.wallet + r.asset">
            <view class="line">
              <text class="strong">{{ by === 'wallet' ? r.asset : walletName(r.wallet) }}</text>
              <text v-if="!r.excluded" class="strong">{{ formatValue(r.net) }} USDT</text>
            </view>
            <view class="line field-label">
              <text>{{ r.wallet === 'earn' ? '持仓' : '可用' }}</text
              ><text>{{ r.free }} {{ r.asset }}</text>
            </view>
            <view v-if="r.held !== '0' || r.locks" class="line field-label">
              <text>{{ r.locks }} 笔占用</text>
              <button class="text-btn lock-link" @click="openLocks(r)">
                冻结 {{ r.held }} {{ r.asset }} ›
              </button>
            </view>
            <text v-if="hasGap(r)" class="notice">来源合计 {{ r.explained }} {{ r.asset }}，请核对差额</text>
            <template v-if="r.principal !== '0' || r.interest !== '0'">
              <view class="line field-label"
                ><text>借款本金</text><text>{{ r.principal }} {{ r.asset }}</text></view
              >
              <view class="line field-label"
                ><text>应计利息</text><text>{{ r.interest }} {{ r.asset }}</text></view
              >
            </template>
            <view class="line field-label" v-if="r.wallet === 'futures' && r.asset === 'USDT'">
              <text>持仓浮盈亏</text><text :class="tone(r.unrealized)">{{ signed(r.unrealized) }} USDT</text>
            </view>
            <view class="row-actions">
              <button v-if="r.wallet.startsWith('margin:') && (r.principal!=='0'||r.interest!=='0')" class="chip p-repay" @click="livePage('walletRepay',{section:'debt',asset:r.asset,symbol:r.wallet.slice(7)})">多账户还款</button>
              <button v-if="r.wallet==='spot' && ['BTC','BNB','ETH','SOL'].includes(r.asset)" class="chip p-basis" @click="livePage('spotBasis',{asset:r.asset})">现货成本</button>
              <button v-if="canMove(r)" class="chip p-transfer" @click="transfer(r)">划转</button>
              <button
                class="chip pocket-days"
                @click="livePage('balanceDays', { asset: r.asset, mode: r.wallet })"
              >
                走势
              </button>
              <button
                class="chip pocket-journal"
                @click="livePage('orders', { section: 'flows', mode: r.wallet, symbol: r.asset })"
              >
                流水
              </button>
              <button v-if="go(r)" class="chip" @click="go(r).open()">{{ go(r).label }}</button>
            </view>
          </view>
        </view>
      </view>
      <text v-if="!filtered.length" class="empty caption">{{
        wallet
          ? query || tiny || onlyLocks
            ? '没有符合条件的资产'
            : '暂无资产'
          : error
            ? '请刷新重试'
            : '正在核对资产'
      }}</text>
    </view>
    <text v-if="!hidden" class="foot"
      >数量为可用与冻结之和。净值已扣逐仓本息并计入合约浮盈亏。XLAN 单独展示，不计入 USDT 估值。</text
    >
    <ReserveSheet
      v-if="active && !hidden"
      ref="lockSheet"
      :owner="owner"
      :pocket="active"
      @close="active = null"
      @changed="read"
    />
    <Sheet v-if="basis && wallet && !hidden" title="估值依据" @close="basis = false">
      <view class="basis">
        <text class="caption"
          >净资产 = 资产总值 − 逐仓负债 + 合约浮盈亏。以下金额单位为 USDT，时间为北京时间。</text
        >
        <view class="line" v-for="(label, k) in totals" :key="k"
          ><text class="muted">{{ label }}</text
          ><text class="strong">{{ wallet.total[k] ?? '—' }}</text></view
        >
        <text class="strong">价格来源</text>
        <text class="caption"
          >USDT 按 1 计价。现货报价用于币种折算，永续标记价用于合约浮盈亏。报价超过 90 秒失效。</text
        >
        <view class="pair-line" v-for="q in wallet.quotes" :key="q.symbol + q.venue">
          <view class="line"
            ><text>{{ q.symbol }} · {{ q.venue === 'spot' ? '现货参考价' : '永续标记价' }}</text
            ><text class="strong">{{ q.fresh ? q.price : '未更新' }}</text></view
          >
          <text class="caption">{{ q.observedMs ? beijing(q.observedMs) : '暂无报价' }}</text>
        </view>
        <text v-if="wallet.positions.length" class="strong">合约浮盈亏</text>
        <view class="line" v-for="p in wallet.positions" :key="p.symbol"
          ><text>{{ p.symbol }} · {{ p.open }} 笔持仓</text
          ><text :class="tone(p.unrealized)">{{ p.unrealized ?? '—' }}</text></view
        >
        <text class="caption"
          >截至资金流水 #{{ wallet.through }}。估值供核对资产，实际成交价由站内订单簿决定。</text
        >
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, watch } from 'vue'
import Icon from '../Icon.vue'
import Coin from '../Coin.vue'
import Sheet from '../Sheet.vue'
import ReserveSheet from './ReserveSheet.vue'
import { registerChartBack } from '../chart/navigation.js'
import { livePage, walletName } from '../../services/platform.js'
import { usePortfolio, balancesHidden as hidden, toggleBalances } from '../../services/portfolio.js'
import { formatValue, shareLabel, groups, hasGap, add, sum } from '../../utils/portfolio.js'
import { main } from '../../utils/navigation.js'
import { beijing } from '../../utils/tradeCooling.js'
const p = defineProps({ owner: String, initialWallet: String, initialAsset: String, section: String })
const { wallet, read, busy, error } = usePortfolio(true)
const by = ref('asset'),
  query = ref(''),
  tiny = ref(false),
  onlyLocks = ref(false),
  opened = ref(''),
  basis = ref(false),
  active = ref(null),
  lockSheet = ref(null)
const totals = { gross: '资产总值', debt: '逐仓负债', unrealized: '合约浮盈亏', net: '净资产' }
const colors = { BTC: '#f59c2b', ETH: '#6c80e9', USDT: '#1ba582', SOL: '#9c6be4', BNB: '#f3c326' }
const color = (s) => colors[s] || '#a5afbd'
const tone = (s) => (s === null || s === '0' ? '' : s.startsWith('-') ? 'down' : 'up')
const mask = (s) => (hidden.value ? '••••••' : s)
const signed = (v) => (tone(v) === 'up' ? '+' : '') + formatValue(v)
const numLocks = computed(() => wallet.value?.items.reduce((t, r) => t + r.locks, 0) || 0)
const missing = computed(() =>
  (wallet.value?.quotes || [])
    .filter((q) => !q.fresh)
    .map((q) => q.symbol + (q.venue === 'spot' ? ' 现货' : ' 永续'))
)
const coins = computed(() => groups(wallet.value, 'asset'))
const chart = computed(() => coins.value.filter((g) => g.ratio > 0))
const shownRows = (rows) => (onlyLocks.value ? rows.filter((r) => r.held !== '0' || r.locks) : rows)
const quantity = (rows) => add(sum(rows, 'free'), sum(rows, 'held'))
const focused = ref('')
watch(query, () => {
  if (query.value !== focused.value) focused.value = ''
})
const filtered = computed(() => {
  const search = query.value.trim().toLowerCase()
  const rows = by.value === 'asset' ? coins.value : groups(wallet.value, 'wallet')
  return rows.filter(
    (g) =>
      (!focused.value || g.key === focused.value) &&
      (hidden.value || ((!tiny.value || !g.small) && (!onlyLocks.value || g.held))) &&
      g.items.some((r) => [r.asset, r.wallet, walletName(r.wallet)].join(' ').toLowerCase().includes(search))
  )
})
function choose(next) {
  focused.value = ''
  by.value = next
  opened.value = ''
  query.value = ''
}
function jump(asset) {
  choose('asset')
  query.value = asset
  opened.value = asset
  focused.value = asset
  onlyLocks.value = false
  tiny.value = false
}
function select(id) {
  if (!hidden.value) opened.value = opened.value === id ? '' : id
}
const openLocks = (r) => {
  active.value = r
}
const canMove = (r) =>
  (['funding', 'spot', 'futures'].includes(r.wallet) && !r.excluded) || r.wallet.startsWith('margin:')
const transfer = (r) =>
  livePage('funds', {
    mode: 'transfer',
    from: r.wallet,
    to: r.wallet === 'spot' ? 'funding' : 'spot',
    asset: r.asset
  })
function go(r) {
  if (r.asset === 'XLAN') return { label: '平台币', open: () => livePage('xlan') }
  if (r.wallet.startsWith('margin:'))
    return { label: '逐仓借还', open: () => livePage('margin', { symbol: r.wallet.slice(7) }) }
  if (r.wallet === 'futures') return { label: '合约盈亏', open: () => livePage('pnl', { asset: r.asset }) }
  if (r.wallet === 'spot')
    return {
      label: '交易',
      open: () => main('trade', { symbol: (r.asset === 'USDT' ? 'BTC' : r.asset) + 'USDT' })
    }
  if (r.wallet === 'funding') return { label: '站内收付', open: () => livePage('pay') }
  if (r.wallet === 'earn') return { label: '管理持仓', open: () => livePage('earn') }
  if (r.wallet === 'merchant_bond')
    return { label: 'U 商中心', open: () => livePage('p2p', { mode: 'merchant' }) }
}
let entered = false
watch(
  [wallet, hidden],
  () => {
    if (hidden.value) {
      basis.value = false
      active.value = null
      opened.value = ''
      onlyLocks.value = false
      tiny.value = false
      return
    }
    if (entered || !wallet.value) return
    entered = true
    if (p.section === 'reserve') {
      const r = wallet.value.items.find((x) => x.asset === p.initialAsset && x.wallet === p.initialWallet)
      if (r) {
        opened.value = r.asset
        openLocks(r)
      } else active.value = { wallet: p.initialWallet, asset: p.initialAsset, held: '0' }
    }
  },
  { immediate: true }
)
registerChartBack(() => {
  if (active.value) {
    if (!lockSheet.value?.goBack()) active.value = null
    return true
  }
  if (basis.value) {
    basis.value = false
    return true
  }
  return false
})
</script>
<style scoped>
.portfolio-page {
  font-size: 14px;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.portfolio-page button {
  margin: 0;
  font-size: 13px;
}
.overview,
.basis,
.labels,
.pockets,
.pocket {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}
.line,
.group-name,
.row-actions,
.legend,
.legend button,
.buttons,
.small-toggle,
.chips,
.search-row,
.hide-toggle {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
}
.line {
  justify-content: space-between;
}
.overview > .line,
.pocket > .line {
  flex-wrap: wrap;
}
.caption,
.foot,
.hide-toggle,
.small-toggle,
.field-label {
  color: #6d7684;
  font-size: 12px;
  line-height: 1.5;
}
.net-total {
  color: #14171d;
  font-size: 30px;
  font-weight: 680;
  line-height: 1.2;
  letter-spacing: -0.6px;
}
.formula {
  display: grid;
  grid-template-columns: 1fr 1fr 1fr;
  padding: 12px 0;
  gap: 8px;
  border-top: 1px solid #eef0f3;
  border-bottom: 1px solid #eef0f3;
}
.formula > view,
.formula > button {
  display: flex;
  align-items: flex-start;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  font-size: 12px;
  color: #777f8f;
  line-height: 1.45;
  text-align: left;
}
.formula .number {
  max-width: 100%;
  font-size: 15px;
  font-weight: 610;
  color: #202630;
}
.formula .number.up,
.up {
  color: #038760;
}
.formula .number.down,
.down {
  color: #e53957;
}
.mix {
  padding-top: 2px;
}
.allocation-bar,
.legend {
  display: flex;
  flex-wrap: wrap;
}
.allocation-bar {
  flex-wrap: nowrap;
  height: 10px;
  border-radius: 3px;
  overflow: hidden;
  margin: 10px 0 7px;
}
.legend {
  gap: 4px 14px;
}
.legend button {
  font-size: 12px;
  gap: 4px;
  min-height: 24px;
}
.dot {
  width: 8px;
  height: 8px;
  border-radius: 2px;
  flex: none;
}
.notice {
  padding: 8px 10px;
  background: #fff7dc;
  color: #945a00;
  border-radius: 6px;
  font-size: 12px;
  line-height: 1.6;
}
.switches {
  gap: 5px;
  flex-wrap: wrap;
}
.buttons {
  gap: 14px;
}
.switches .tab {
  font-size: 15px;
}
.small-toggle {
  gap: 5px;
  font-size: 12px !important;
  white-space: nowrap;
}
.box-check {
  width: 14px;
  height: 14px;
  display: flex;
  align-items: center;
  justify-content: center;
  border: 1px solid #b5bdc9;
  border-radius: 3px;
}
.yes {
  background: #ffd336;
  color: #181b21;
  border-color: #ffd336;
}
.search-row {
  background: #f5f6f8;
  border-radius: 6px;
  padding: 0 10px;
  margin: 10px 0;
  color: #7b8493;
}
.search-input {
  flex: 1;
  height: 36px;
  min-width: 0;
  color: #161a22;
  font-size: 13px;
}
.headings {
  padding: 6px 0;
}
.group {
  border-top: 1px solid #eef1f5;
}
.group-head {
  width: 100%;
  padding: 13px 0;
  line-height: 1.4;
  text-align: left;
}
.group-head .strong {
  font-size: 15px;
}
.prices {
  flex-shrink: 0;
  max-width: 48%;
  text-align: right;
}
.labels {
  gap: 4px;
}
.chips {
  justify-content: flex-end;
  flex-wrap: wrap;
  gap: 3px;
}
.hold {
  font-size: 11px;
  color: #965900;
  background: #fff6dd;
  border-radius: 3px;
  line-height: 18px;
  padding: 0 5px;
}
.wallet-icon {
  width: 30px;
  height: 30px;
  flex: none;
  background: #f4f6f9;
  border-radius: 50%;
  display: flex;
  align-items: center;
  justify-content: center;
}
.pockets {
  padding-bottom: 14px;
}
.pocket {
  background: #f6f7f9;
  border-radius: 6px;
  padding: 12px;
  gap: 7px;
}
.pocket .field-label > text:last-child {
  color: #252932;
  font-size: 13px;
}
.row-actions {
  margin-top: 4px;
  flex-wrap: wrap;
  justify-content: flex-end;
}
.row-actions .chip {
  padding: 6px 14px;
  background: white;
  border: 1px solid #e6e9ec;
}
.empty {
  display: block;
  padding: 30px 5px;
  text-align: center;
}
.foot {
  padding: 0 2px 14px;
}
.pair-line {
  display: flex;
  flex-direction: column;
  gap: 4px;
  border-top: 1px solid #f0f1f3;
  padding-top: 8px;
}
@media (max-width: 355px) {
  .buttons {
    gap: 10px;
  }
  .formula .number,
  .switches .tab {
    font-size: 13px;
  }
  .formula > button {
    font-size: 11px;
  }
  .group-head .strong {
    font-size: 14px;
  }
  .net-total {
    font-size: 26px;
  }
}
</style>
