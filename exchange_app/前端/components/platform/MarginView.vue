<template>
  <view class="stack">
    <view class="panel pad">
      <view class="section-head"
        ><button class="h2 pair-select" aria-label="选择逐仓交易对" @click="choosing=true">{{ symbol }} / USDT 逐仓 <Icon name="down" :size="15"/></button><button class="text-btn small interest-open" @click="livePage('marginInterest',{symbol})">利息账单 ›</button></view
      >
      <view class="row-between borrow-break" style="margin:7px 0;gap:6px;flex-wrap:wrap">
        <MarginLimit v-if="account?.leverageLimit" :owner="data.user.id" :symbol="symbol" :account="account" :fresh="markFresh" :frozen="!!data.user.frozen" @sync="readRisk"/>
        <text v-if="!account?.leverageLimit||cooling" class="tiny" :class="cooling?'gold':'muted'">{{cooling?'暂停借款 · '+beijing(cooling.untilMs).slice(5)+' 结束（北京）':'最高 3× · 年化 6%'}}</text>
        <button class="text-btn small open-cooling" @click="livePage('cooling',{mode:'margin'})">借款冷静期 ›</button>
      </view>
      <view v-if="overLimit" class="small above-limit">
        杠杆已超过 {{account.leverageLimit.factor}}× 上限，暂停新增借款和带债划出。可还款或划入保证金。
      </view>
      <view class="credit-summary">
        <view
          ><text class="muted small block">净资产估值 · USDT</text
          ><text class="h2 numeric">{{ account?.equity ?? '—' }}</text></view
        >
        <view class="risk-level"
          ><text class="muted small block">资产负债比</text>
          <text
            :class="['strong', { 'warning-text': ['warning', 'liquidating'].includes(account?.status) }]"
            >{{ ratio }}</text
          ></view
        >
      </view>
      <text v-if="account && !markFresh" class="form-tip block"
        >{{ riskError || '标记价待更新，估值沿用最近行情。' }}</text
      >
      <button class="risk-entry row-between" @click="riskOpen=true">
        <view><text class="small muted block">预估强平价</text><text class="strong numeric">{{ boundaryText(account?.risk?.liquidation) }}</text></view>
        <text class="text-btn">风险与自动补仓 ›</text>
      </button>
      <view class="credit-grid muted tiny"><text>币种</text><text>可用</text><text>应还本息</text></view>
      <view v-for="asset in coins" :key="asset" class="credit-grid numeric small">
        <text class="strong">{{ asset }}</text
        ><text>{{ account?.assets[asset].free ?? '—' }}</text
        ><text>{{ account?.assets[asset].owed ?? '—' }}</text>
      </view>
      <view class="actions section-gap credit-actions">
        <button class="btn primary" @click="livePage('funds', { mode: 'transfer', to: 'margin:'+symbol })">
          划入保证金
        </button>
        <button class="btn outline" :disabled="locked||!!cooling" @click="open('borrow')">借款</button>
        <button class="btn outline" :disabled="locked" @click="open('repay')">还款</button>
      </view>
      <view class="row-between section-gap credit-links">
        <button class="text-btn small" @click="open('history')">借还记录</button>
        <button class="text-btn small wallet-repay-open" @click="livePage('walletRepay',{symbol})">多账户还款</button>
        <button class="text-btn small margin-repay" @click="livePage('marginExit',{symbol,section:'repay'})">一键还清</button>
        <button class="text-btn small margin-close" @click="livePage('marginExit',{symbol,section:'close'})">平仓结算 ›</button>
      </view>
    </view>
    <LiveTrade :data="data" margin :initial-symbol="symbol" @choose-market="choosing=true" @market-change="selectMarket"/>
    <Sheet v-if="riskOpen" title="逐仓风险与自动补仓" @close="riskOpen=false">
      <MarginRiskDetails :key="data.user.id+symbol" :account="account" :owner="data.user.id" :symbol="symbol" :frozen="!!data.user.frozen"/>
    </Sheet>
    <Sheet v-if="choosing" title="选择逐仓交易对" @close="choosing=false">
      <button v-for="s in venueSymbols.margin" :key="s" class="list-row margin-choice" :aria-pressed="s===symbol" @click="selectMarket(s)">
        <view class="inline gap6"><Coin :code="s"/><text class="strong">{{ s }} / USDT</text></view><text class="small muted">{{ s===symbol?'当前逐仓':'' }}</text>
      </button>
    </Sheet>
    <Sheet v-if="mode === 'history'" title="逐仓借还记录" @close="close">
      <text v-if="historyError" class="warning-text block">{{ historyError }}</text>
      <button v-if="historyError" class="chip" @click="read">重新读取</button>
      <text v-if="!items.length && !historyError" class="muted block section-gap">{{
        loading ? '正在读取…' : '尚无借还记录'
      }}</text>
      <view v-for="r in items" :key="r.id" class="credit-entry">
        <view class="row-between"
          ><text class="strong">{{ actionNames[r.action] }} {{ r.asset }}</text
          ><text class="numeric">{{ r.amount }}</text></view
        >
        <text class="small muted block">{{ loanSources[r.source] }} · {{ when(r.created) }}</text>
        <text class="small block">本金 {{ r.principal }} · 利息 {{ r.interest }}</text>
        <button class="text-btn small" @click="livePage('marginInterest',{symbol:r.symbol,asset:r.asset,order:r.id})">核对本笔利息 ›</button>
        <button v-if="r.source==='wallet_repay'" class="text-btn small repayment-receipt" @click="livePage('walletRepay',{order:r.repayment||r.id})">查看多账户还款回执 ›</button>
        <button v-if="r.source==='exit'" class="text-btn small margin-from-loan" @click="livePage('marginExit',{symbol,order:r.id})">查看逐仓结算回执 ›</button>
        <text v-if="r.plan" class="tiny muted block order-ref" selectable>条件单 {{ r.plan }}</text>
        <text v-if="r.order" class="tiny muted block order-ref" selectable>委托 {{ r.order }}</text>
      </view>
      <view v-if="trail.length || next" class="row-between section-gap"
        ><button class="chip" :disabled="loading || !trail.length" @click="back">上一页</button
        ><button class="chip" :disabled="loading || !next" @click="forward">下一页</button></view
      >
    </Sheet>
    <Sheet v-else-if="mode" :title="mode === 'borrow' ? '逐仓借款' : '逐仓还款'" @close="close">
      <view class="tabs credit-coins"
        ><button
          v-for="asset in coins"
          :key="asset"
          :class="['tab', { on: coin === asset }]"
          :disabled="busy"
          @click="select(asset)"
        >
          {{ asset }}
        </button></view
      >
      <view class="list-row"
        ><text class="muted">{{ mode === 'borrow' ? '当前可借' : '当前可还' }}</text
        ><text>{{ maximum }} {{ coin }}</text></view
      >
      <view class="list-row small"
        ><text class="muted">{{ mode === 'borrow' ? '池内可出借' : '应还本金 / 利息' }}</text
        ><text
          >{{ mode === 'borrow' ? holdings?.pool : holdings?.principal + ' / ' + holdings?.interest }}
          {{ coin }}</text
        ></view
      >
      <view class="field section-gap">
        <input class="loan-quantity" aria-label="借还数量" v-model="quantity" type="digit" placeholder="输入数量" :disabled="busy || repayAll" />
        <button class="text-btn" :disabled="busy || !positive(maximum)" @click="useMax">
          {{ mode === 'borrow' ? '最大' : '全部可还' }}</button
        ><text>{{ coin }}</text>
      </view>
      <view v-if="mode==='borrow'&&account?.leverageLimit" class="small loan-effect">
        <view class="row-between"><text>逐仓杠杆上限</text><text class="numeric">{{account.leverageLimit.factor}}×</text></view>
        <template v-if="effect">
          <view class="row-between"><text>借后杠杆</text><text class="numeric">{{effect.multiple}}×</text></view>
          <view class="row-between"><text>借后总负债</text><text class="numeric">≈ {{effect.debt}} USDT</text></view>
          <view class="row-between"><text>新增 24 小时利息</text><text class="numeric">≈ {{effect.interest}} {{coin}}</text></view>
        </template>
        <text class="tiny muted" v-else-if="!markFresh">等待参考价更新后再借款。</text>
        <text class="tiny muted" v-else-if="account.leverageLimit.factor==='1'">1 倍暂停新增借款，可在逐仓账户调整。</text>
        <text class="tiny down" v-else-if="positive(quantity)&&!valid">输入数量超过当前可借额度。</text>
      </view>
      <text class="form-tip block section-gap">{{
        mode === 'borrow'
          ? '借款年化 6%，按秒计息。借后资产负债比须达到 150%。'
          : repayAll
            ? '将按提交时的实际本息全额结清。'
            : '使用逐仓可用余额，按原币先还利息，再还本金。'
      }}</text>
      <button class="btn primary wide section-gap" :disabled="busy || locked || !valid" @click="submit">
        {{ mode === 'borrow' ? '确认借款' : '确认还款' }}
      </button>
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed, watch } from 'vue'
import Decimal from 'decimal.js'
import {useCooling} from '../../services/cooling.js'
import {beijing} from '../../utils/tradeCooling.js'
import MarginLimit from './MarginLimit.vue'
import {loanEffect} from '../../utils/marginLimits.js'
import MarginRiskDetails from './MarginRiskDetails.vue'
import {boundaryText} from '../../utils/isolatedRisk.js'
import Icon from '../Icon.vue'
import Coin from '../Coin.vue'
import {venueSymbols} from '../../utils/venueMarkets.js'
import {useMarginAccount} from '../../services/marginRisk.js'
import LiveTrade from './LiveTrade.vue'
import Sheet from '../Sheet.vue'
import { command, refresh, runBusy, livePage, request, token, when } from '../../services/platform.js'
import { useExitPages } from '../../services/exitPages.js'
import { useChartVisibility } from '../chart/navigation.js'
import { loanSources, matchesLoanReceipt } from '../../utils/marginCredit.js'
import { toast } from '../../utils/format.js'
const p = defineProps({ data: Object, initialSymbol:String })
const symbol=ref(venueSymbols.margin.includes(p.initialSymbol)?p.initialSymbol:'ETH'),choosing=ref(false)
const coins = computed(()=>['USDT', symbol.value]),
  actionNames = { borrow: '借入', repay: '偿还', opening: '期初负债' }
const riskOpen=ref(false)
const coin = ref('USDT'),
  quantity = ref(''),
  mode = ref(''),
  busy = ref(false),
  repayAll = ref(false)
const visible=useChartVisibility()
const {account,fresh:markFresh,error:riskError,read:readRisk}=useMarginAccount(symbol,computed(()=>p.data.user.id),visible,true)
const cooling=useCooling('margin')
const locked = computed(() => !!p.data.user.frozen || !account.value)
const holdings = computed(() => account.value?.assets[coin.value])
const maximum = computed(
  () => holdings.value?.[mode.value === 'borrow' ? 'maxBorrow' : 'maxRepay'] || '0'
)
const names = { clear: '无负债', stale: '行情待更新', warning: '风险偏高', liquidating: '清算中' }
const ratio = computed(() => {
  const a = account.value
  if (!a) return '—'
  return a.ratio == null
    ? names[a.status]
    : a.ratio + '×' + (names[a.status] ? ' · ' + names[a.status] : '')
})
const positive = (n) => /^\d+(?:\.\d{1,8})?$|^\.\d{1,8}$/.test(n) && new Decimal(n).gt(0)
const overLimit=computed(()=>markFresh.value&&account.value?.leverageLimit?.options?.some(row=>row.factor===account.value.leverageLimit.factor&&row.within===false))
const effect = computed(()=>mode.value==='borrow' && markFresh.value ? loanEffect(account.value,coin.value,quantity.value):null)
const valid = computed(() => positive(quantity.value) && new Decimal(quantity.value).lte(maximum.value) &&
  (mode.value!=='borrow'||!account.value?.leverageLimit||!!effect.value))
const historyScope = computed(() =>
  visible.value && mode.value === 'history' && p.data.user.id ? '/margin/history?symbol='+symbol.value : ''
)
const {
  items,
  next,
  trail,
  read,
  forward,
  back,
  error: historyError,
  busy: loading
} = useExitPages(historyScope, {
  token,
  request,
  validate: (page) =>
    page.owner === p.data.user.id && page.symbol===symbol.value &&
    page.items.every(
      (row) => row.symbol===symbol.value && coins.value.includes(row.asset) && Object.prototype.hasOwnProperty.call(actionNames, row.action)
    )
})
function selectMarket(next) {
  if(!venueSymbols.margin.includes(next) || busy.value)return
  choosing.value=false
  if(symbol.value!==next){riskOpen.value=false;mode.value='';select('USDT');symbol.value=next}
}
watch(()=>p.initialSymbol,s=>{if(s)selectMarket(s)})
function select(asset) {
  coin.value = asset
  quantity.value = ''
  repayAll.value = false
}
function open(v) {
  select('USDT')
  mode.value = v
}
function close() {
  if (!busy.value) mode.value = ''
}
watch(
  () => p.data.user.id,
  () => {
    riskOpen.value=false
    mode.value = ''
    select('USDT')
  }
)
function useMax() {
  if (repayAll.value) {
    repayAll.value = false
    quantity.value = ''
    return
  }
  quantity.value = maximum.value
  repayAll.value = mode.value === 'repay' && new Decimal(maximum.value).eq(holdings.value.owed)
}
function submit() {
  if (!valid.value || locked.value || !['borrow', 'repay'].includes(mode.value)) return
  const owner = p.data.user.id,
    session = token.value
  const body = {
    kind: mode.value,
    symbol: symbol.value,
    asset: coin.value,
    ...(repayAll.value ? { repayAll: true } : { quantity: new Decimal(quantity.value).toFixed() })
  }
  runBusy(busy, async () => {
    const r = await command(body)
    if (owner !== p.data.user.id || session !== token.value || symbol.value!==body.symbol) return
    if (!matchesLoanReceipt(r, body)) throw Error('借还回执与本逐仓账户不符')
    mode.value = ''
    quantity.value = ''
    await refresh(false)
    toast((body.kind === 'borrow' ? '已借入 ' : '已偿还 ') + r.amount + ' ' + r.asset)
  })
}
</script>
<style scoped>
.above-limit{padding:7px 9px;line-height:1.55;background:#fff7de;color:#77500c;border-radius:5px}
.loan-effect{margin-top:10px;background:#f6f7f9;padding:8px 10px;border-radius:6px;line-height:1.9}
.loan-effect .row-between{flex-wrap:wrap;gap:4px}
.risk-entry{width:100%;text-align:left;padding:8px 0 13px;border-bottom:1px solid #eceef0;margin-bottom:6px}
.pair-select{display:inline-flex;align-items:center;gap:6px;text-align:left}.margin-choice{width:100%;text-align:left}
.credit-actions {display:grid;grid-template-columns:1.3fr 1fr 1fr;gap:8px}
.credit-actions .btn {padding-left:3px;padding-right:3px;min-width:0}
.credit-links {gap:5px;flex-wrap:wrap}
.credit-links .text-btn {padding:0;margin:0}
@media(max-width:360px){.credit-links {display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:4px 10px}.credit-links .text-btn{background:#f5f6f8;border-radius:5px;line-height:30px}}
.credit-summary {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 16px 0;
}
.risk-level {
  text-align: right;
}
.credit-grid {
  display: grid;
  grid-template-columns: 42px minmax(0, 1fr) minmax(0, 1fr);
  gap: 8px;
  align-items: start;
  padding: 9px 0;
  border-bottom: 1px solid var(--line);
}
.credit-grid text:not(:first-child) {
  text-align: right;
  overflow-wrap: anywhere;
}
.credit-coins {
  margin-bottom: 12px;
}
.credit-entry {
  border-bottom: 1px solid var(--line);
  padding: 12px 0;
}
.order-ref {
  overflow-wrap: anywhere;
}
</style>
