<template>
  <view class="earn-stack">
    <view class="panel pad">
      <view class="earn-tabs">
        <button
          v-for="(label, k) in tabs"
          :key="k"
          :class="['tab', 'earn-tab-' + k, { on: tab === k }]"
          :aria-pressed="tab === k"
          @click="switchTab(k)"
        >
          {{ label }}
        </button>
        <button class="text-btn small" @click="help = true">规则</button>
      </view>
      <view class="line meta">
        <text class="small muted">{{
          tab === 'history'
            ? '按入账时间倒序'
            : tab === 'mine' && info
              ? '上次更新 ' + shortTime(info.time)
              : '按秒计奖 · 支持部分赎回'
        }}</text>
        <button class="text-btn small roll-history" @click="rulesOpen=true">复投授权记录</button>
        <button class="text-btn small earn-reload" :disabled="loading || busy" @click="load()">刷新</button>
      </view>
      <text v-if="error && !draft" class="small block down" role="alert">{{ error }}</text>
      <text v-if="notice" class="small block up" role="status">{{ notice }}</text>
    </view>
    <view v-if="pending" class="panel pad earn-pending">
      <text class="strong">有一笔操作待核对</text>
      <text class="small muted block">若已入账将找回原凭证，未入账则终止原请求。不会重新扣款。</text>
      <button class="btn primary wide earn-check" :disabled="busy" @click="resolve">核对原请求</button>
    </view>
    <template v-if="tab !== 'history'">
      <view v-for="p in displayed" :key="p.product" class="panel pad earn-offer">
        <view class="line">
          <view class="row gap8"
            ><Coin :code="p.asset" :size="26" /><text class="h2">{{ p.asset }}</text>
            <text class="badge">{{ p.ends <= clock ? '到期结算中' : earnStates[p.state] }}</text></view
          >
          <text class="small muted">活期</text>
        </view>
        <view class="facts">
          <view
            ><text class="small muted block">年化奖励率</text>
            <text class="numeric yield up">{{ earnRate(p.bps) }}</text></view
          >
          <view
            ><text class="small muted block">我的本金</text>
            <text class="numeric yield">{{ p.position.principal }}</text></view
          >
        </view>
        <view v-if="tab === 'offers'" class="line small"
          ><text class="muted">本期剩余额度</text
          ><text class="numeric">{{ p.remaining }} {{ p.asset }}</text></view
        >
        <view v-if="tab === 'offers'" class="line small"
          ><text class="muted">个人上限</text
          ><text class="numeric">{{ p.personal }} {{ p.asset }}</text></view
        >
        <template v-if="p.position.principal !== '0' || p.position.paid !== '0'">
          <view class="line small"
            ><text class="muted">本期已发放</text
            ><text class="numeric">{{ p.position.paid }} {{ p.asset }}</text></view
          >
          <view v-if="p.position.principal !== '0'" class="line small"
            ><text class="muted">待领奖励</text>
            <text class="numeric">{{ p.position.pending }} {{ p.asset }}</text></view
          >
          <view v-if="p.position.next" class="line small"
            ><text class="muted">下次自动结算</text><text>{{ when(p.position.next) }}</text></view
          >
        </template>
        <view class="line small"
          ><text class="muted">本期截止</text><text>{{ when(p.ends) }}</text></view
        >
        <view v-if="p.roll && p.position.principal!=='0'" class="roll-panel">
          <view class="line">
            <text class="strong">自动复投 · {{rollStates[p.roll.state]}}</text>
            <button class="text-btn small roll-auto" :disabled="rollLocked(p,'auto')" @click="choose(p,'auto')">{{p.roll.state==='enabled'?'关闭':'设置上限'}}</button>
          </view>
          <view v-if="p.roll.state==='enabled'" class="line muted">
            <text>已复投 / 授权上限</text><text>{{p.roll.used}} / {{p.roll.limit}} {{p.asset}}</text>
          </view>
          <text v-if="p.roll.state==='enabled' && p.state!=='open'" class="block muted">当前暂停或满额，奖励保留在现货。</text>
          <view v-if="p.position.pending!=='0'" class="line">
            <text class="muted">仅使用当前待领奖励</text>
            <button class="text-btn small roll-once" :disabled="rollLocked(p,'reinvest')" @click="choose(p,'reinvest')">本次复投 ›</button>
          </view>
        </view>
        <view class="actions">
          <button
            v-if="p.position.principal !== '0'"
            class="btn outline earn-redeem"
            :disabled="locked(p)"
            @click="choose(p, 'redeem')"
          >
            赎回
          </button>
          <button
            v-if="p.position.pending !== '0'"
            class="btn outline earn-collect"
            :disabled="locked(p)"
            @click="choose(p, 'collect')"
          >
            领奖励
          </button>
          <button
            v-if="p.state === 'open' && p.position.available !== '0'"
            class="btn primary earn-buy"
            :disabled="locked(p)"
            @click="choose(p, 'subscribe')"
          >
            申购
          </button>
        </view>
        <text v-if="p.state === 'open' && p.position.available === '0'" class="small muted block"
          >已达个人申购上限</text
        >
      </view>
      <view v-if="!displayed.length" class="panel pad empty-earn">
        <Icon name="earn" :size="32" />
        <text class="strong block">{{
          !info
            ? loading
              ? '正在读取产品…'
              : '暂时无法读取产品'
            : tab === 'mine'
              ? '暂无活期持仓'
              : '暂无在售产品'
        }}</text>
        <text class="small muted block">{{
          tab === 'mine' ? '已转回的本金和奖励可在记录里查看。' : '平台备足同币种奖励后，产品才会显示在这里。'
        }}</text>
        <button v-if="tab === 'mine'" class="text-btn" @click="switchTab('offers')">查看活期产品</button>
      </view>
      <view class="panel pad"
        ><text class="small muted block"
          >奖励由平台预先拨入，按本期规则结算到现货账户。年化奖励率用于折算实际持有时间，不代表全年的回报。请留意币价变化及平台风险。</text
        ></view
      >
    </template>
    <view v-else class="panel pad">
      <view v-if="filter" class="line"
        ><text class="strong">指定凭证</text
        ><button class="text-btn earn-all" @click="allRecords">全部记录</button></view
      >
      <view v-else class="filters">
        <SelectBox
          :model-value="coin"
          :options="coins"
          :names="{ all: '所有币种' }"
          @update:modelValue="selectCoin"
        />
        <SelectBox
          :model-value="action"
          :options="Object.keys(types)"
          :names="types"
          @update:modelValue="selectAction"
        />
      </view>
      <view v-for="r in rows" :key="r.id" class="event">
        <button
          class="line earn-entry"
          :aria-expanded="expanded === r.id"
          @click="expanded = expanded === r.id ? '' : r.id"
        >
          <view
            ><text class="strong">{{ r.roll ? (r.state==='collect'?'本次复投':'自动发奖 · 复投结算') : earnEvents[r.state] }}</text
            ><text class="tiny muted block">{{ when(r.created) }}</text></view
          >
          <text class="numeric strong">{{ r.amount }} {{ r.asset }}</text>
        </button>
        <view v-if="expanded === r.id" class="details small">
          <view class="line"
            ><text class="muted">年化奖励率</text><text>{{ earnRate(r.bps) }}</text></view
          >
          <view v-if="r.roll" class="roll-proof">
            <view class="line"><text>结算结果</text><text class="strong">{{rollReasons[r.roll.reason]}}</text></view>
            <view class="line"><text>复投至活期</text><text>{{r.roll.amount}} {{r.asset}}</text></view>
            <view class="line"><text>留在现货</text><text>{{r.roll.spot}} {{r.asset}}</text></view>
            <view class="roll-links">
              <button class="text-btn small roll-reward" @click="journal(r,'payout')">奖励到账 ›</button>
              <button v-if="r.debit" class="text-btn small roll-debit" @click="journal(r,'resub')">现货扣款 ›</button>
              <button v-if="r.credit" class="text-btn small roll-flow" @click="journal(r,'roll')">活期入账 ›</button>
            </view>
          </view>
          <view v-else class="line"
            ><text class="muted">{{ r.state === 'subscribe' ? '扣款账户' : '到账账户' }}</text
            ><text>{{ walletName(r.account) }}</text></view
          >
          <view v-if="r.credit" class="line"
            ><text class="muted">本金流水</text><text>#{{ r.debit }} → #{{ r.credit }}</text></view
          >
          <view class="line"
            ><text class="muted">{{r.roll?'发放奖励合计':'现货奖励'}}</text
            ><text class="numeric">{{ r.reward }} {{ r.asset }}</text></view
          >
          <view v-if="r.rewardCredit" class="line"
            ><text class="muted">奖励流水</text><text>#{{ r.rewardCredit }}</text></view
          >
          <view class="line"
            ><text class="muted">结算后本金</text
            ><text class="numeric">{{ r.principalAfter }} {{ r.asset }}</text></view
          >
          <view class="line"
            ><text class="muted">结算至</text><text>{{ when(r.through) }}</text></view
          >
          <text class="muted block">凭证编号</text><text class="block ref" selectable>{{ r.id }}</text>
          <view class="line">
            <button class="text-btn earn-contact" @click="contactReceipt({ type: 'earn', id: r.id })">
              咨询这笔业务
            </button>
            <button
              v-if="['redeem', 'mature'].includes(r.state) && r.account === 'funding'"
              class="text-btn"
              @click="livePage('funds', { mode: 'transfer', asset: r.asset })"
            >
              去划转
            </button>
            <button
              v-else-if="r.account === 'spot' && r.state !== 'subscribe'"
              class="text-btn"
              @click="trade(r.asset)"
            >
              去现货
            </button>
            <button v-else class="text-btn" @click="switchTab('mine')">查看持仓</button>
          </view>
        </view>
      </view>
      <text v-if="!rows.length" class="small block muted center-note">{{
        loading ? '正在读取记录…' : '暂无对应记录'
      }}</text>
      <button v-if="next" class="btn outline wide" :disabled="loading" @click="load(next)">加载更多</button>
    </view>
    <EarnRules v-if="rulesOpen" :owner="owner" :when="when" @close="rulesOpen=false" />
    <EarnRollSheet v-if="rolling" :mode="draft.op" :p="draft.p" :when="when" :busy="busy" :error="error" :expired="expired" @submit="submitRoll" @close="cancel"/>
    <Sheet v-else-if="draft" :title="draft.p.asset + ' · ' + earnEvents[draft.op]" @close="cancel">
      <view class="earn-sheet">
        <view class="line"
          ><text class="muted">年化奖励率</text
          ><text class="strong numeric">{{ earnRate(draft.p.bps) }}</text></view
        >
        <view class="line"
          ><text class="muted">本期截止</text><text>{{ when(draft.p.ends) }}</text></view
        >
        <template v-if="draft.op !== 'collect'">
          <view v-if="reviewing" class="line earn-confirm-account">
            <text>{{ buying ? '扣款账户' : '赎回至' }}</text>
            <text class="strong">{{ walletName(account) }}</text>
          </view>
          <text v-if="!reviewing" class="label">{{ buying ? '扣款账户' : '赎回至' }}</text>
          <view v-if="!reviewing" class="choose-account">
            <button
              v-for="w in ['funding', 'spot']"
              :key="w"
              :aria-pressed="account === w"
              :class="['chip', 'earn-' + w, { on: account === w }]"
              :disabled="busy || reviewing"
              @click="chooseWallet(w)"
            >
              {{ walletName(w) }}
            </button>
          </view>
          <view v-if="!reviewing" class="field">
            <input
              class="earn-amount"
              v-model="raw"
              :disabled="busy"
              type="digit"
              inputmode="decimal"
              :maxlength="21"
              placeholder="输入数量"
            />
            <text class="small">{{ draft.p.asset }}</text>
            <button class="field-action" @click="raw = limit">全部</button>
          </view>
          <view v-else class="line"
            ><text>{{ buying ? '申购数量' : '赎回本金' }}</text
            ><text class="strong numeric">{{ body?.amount }} {{ draft.p.asset }}</text></view
          >
          <view v-if="!reviewing" class="line small"
            ><text class="muted">{{ buying ? '可申购' : '可赎回' }}</text
            ><text class="numeric">{{ limit }} {{ draft.p.asset }}</text></view
          >
          <text v-if="buying && limit === '0'" class="small down block"
            >当前账户余额不足，请切换账户或先划入资金。</text
          >
          <view v-if="buying && body" class="line small"
            ><text class="muted">持有至截止预计奖励</text
            ><text class="numeric">{{ estimate }} {{ draft.p.asset }}</text></view
          >
          <text v-if="buying && body && estimate === '0'" class="small down block"
            >预计奖励不足最小记账单位，可能没有奖励到账。</text
          >
        </template>
        <view v-if="!buying || draft.p.position.principal !== '0'" class="line small"
          ><text class="muted">当前待领</text
          ><text class="numeric">{{ draft.p.position.pending }} {{ draft.p.asset }}</text></view
        >
        <text v-if="reviewing && buying" class="small muted block"
          >本次结算奖励发至现货账户。持仓中的自动复投授权可单独管理。</text
        >
        <text class="small muted block rules-note"
          >{{
            buying
              ? '申购后本金转入活期账户，未赎回部分到期转回现货账户。'
              : '已产生的奖励同时结算到现货账户。'
          }}奖励按实际持有秒数计算，以入账凭证为准。</text
        >
        <text v-if="error || expired" role="alert" class="small down block">{{
          expired ? '本期已截止，请返回刷新' : error
        }}</text>
        <view v-if="reviewing" class="actions">
          <button class="btn outline" :disabled="busy" @click="cancel">取消</button>
          <button class="btn primary earn-confirm" :disabled="busy || !body || expired" @click="submit">
            {{ busy ? '提交中' : buying ? '确认申购' : draft.op === 'redeem' ? '确认赎回' : '确认领取' }}
          </button>
        </view>
        <button
          v-else
          class="btn primary wide earn-preview"
          :disabled="!body || expired || busy"
          @click="reviewing = true"
        >
          核对{{ buying ? '申购' : '赎回' }}信息
        </button>
      </view>
    </Sheet>
    <Sheet v-if="help" title="活期赚币规则" @close="help = false">
      <view class="earn-sheet small">
        <text class="strong">本金在哪里</text>
        <text
          >申购从所选的资金或现货账户扣除，转入本人的活期账户。申购结束前可部分或全部赎回。暂停申购不影响已持有的奖励和赎回。</text
        >
        <text class="strong">如何计算奖励</text>
        <text
          >每段本金 × 年化奖励率 × 持有秒数 ÷
          31,536,000。按本期约定的利率单利计算，奖励按小时自动转入现货，也可以主动领取。申购和赎回会同时结算此前的奖励。</text
        >
        <text
          >每笔按币种保留 8 位小数，未满最小单位的部分留在本期累计，期末舍去。币价变化可能影响实际价值。</text
        >
        <text class="strong">奖励复投</text>
        <text>{{rollNote}} 本次复投可单独选择数量，复投后增加的本金从入账时间起计奖。</text>
        <text>{{rollExpiry}}</text>
        <text class="strong">到期和中断</text>
        <text
          >本期结束后停止计奖，剩余本金和奖励自动转回现货。若服务暂时中断，恢复后按原截止时间结算。没有自动续期。</text
        >
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { computed, ref, onMounted, onBeforeUnmount } from 'vue'
import { onHide, onShow } from '@dcloudio/uni-app'
import Sheet from '../Sheet.vue'
import EarnRules from './EarnRules.vue'
import EarnRollSheet from './EarnRollSheet.vue'
import {rollNote,rollExpiry,rollReasons,rollStates} from '../../../shared/security/earn-reinvest.js'
import Coin from '../Coin.vue'
import Icon from '../Icon.vue'
import SelectBox from './SelectBox.vue'
import { main } from '../../utils/navigation.js'
import { clock as dayTime, stamp } from '../../utils/format.js'
import {
  command,
  contactReceipt,
  forgetCommand,
  livePage,
  platformApiOrigin,
  profile,
  refresh,
  rememberCommand,
  request,
  token,
  walletName
} from '../../services/platform.js'
import {
  earnEvents,
  earnStates,
  earnEstimate,
  earnLimit,
  earnRate,
  rollBody,
  earnBody,
  earnMatches,
  validEarnOverview,
  validEarnHistory
} from '../../utils/earn.js'
const props = defineProps({ owner: String, reference: String })
const owner = props.owner,
  session = token.value,
  slot = 'exchange.earn.v1.' + platformApiOrigin + '.' + owner
const tabs = { offers: '活期产品', mine: '我的持仓', history: '记录' }
const types = { all: '全部类型', ...earnEvents },
  coins = ['all', 'USDT', 'BTC', 'ETH', 'BNB', 'SOL']
const filter = ref(props.reference || ''),
  tab = ref(filter.value ? 'history' : 'offers')
const coin = ref('all'),
  action = ref('all'),
  info = ref(null),
  rows = ref([]),
  expanded = ref(filter.value),
  next = ref('')
const pending = ref(null),
  draft = ref(null),
  reviewing = ref(false),
  account = ref('funding'),
  raw = ref('')
const rulesOpen=ref(false)
const rolling=computed(()=>['auto','reinvest'].includes(draft.value?.op))
const help = ref(false),
  busy = ref(false),
  loading = ref(false),
  error = ref(''),
  notice = ref(''),
  clock = ref(0)
const displayed = computed(() =>
  (info.value?.products || []).filter((p) => tab.value !== 'mine' || p.position.principal !== '0')
)
const buying = computed(() => draft.value?.op === 'subscribe')
const expired = computed(() => draft.value?.p.ends <= clock.value)
const body = computed(() =>
  rolling.value ? draft.value.intent : draft.value ? earnBody(draft.value.op, draft.value.p, account.value, raw.value, info.value.funds) : null
)
const limit = computed(() =>
  draft.value ? earnLimit(draft.value.p, info.value.funds, draft.value.op, account.value) : '0'
)
const estimate = computed(() =>
  earnEstimate(body.value?.amount, draft.value?.p.bps, (draft.value?.p.ends || 0) - clock.value)
)
const shortTime = (t) => dayTime(t * 1000)
const when = (t) => stamp(t * 1000, true) + ' ' + shortTime(t)
let active = true,
  visible = true,
  epoch = 0,
  timer,
  offset = 0,
  ticks = 0
const current = () => active && profile.value?.user?.id === owner && token.value === session
const locked = (p) =>
  busy.value ||
  !!pending.value ||
  !!profile.value?.user.frozen ||
  p.state === 'settling' ||
  p.ends <= clock.value
function rollLocked(p,op){
  if(op==='auto'&&p.roll.state==='enabled')return busy.value||!!pending.value||p.ends<=clock.value
  return locked(p)||p.state==='paused'||(op==='reinvest'&&p.position.available==='0')
}
function submitRoll(intent){
  if(!rolling.value || !intent || busy.value)return
  const {op,p}=draft.value
  const check=rollBody(p,op,intent.amount||intent.limit)
  if(!check || JSON.stringify(check)!==JSON.stringify(intent))return
  draft.value={p,op,intent:check}
  reviewing.value=true
  submit()
}
function journal(r,k){
  const movement=k==='roll'?r.credit:k==='resub'?r.debit:r.rewardCredit
  livePage('orders',{section:'flows',mode:k==='roll'?'earn':'spot',symbol:r.asset,movement,order:k+'-'+r.id})
}
function trade(asset) {
  main('trade', asset === 'USDT' ? { side: 'buy' } : { side: 'sell', symbol: asset + 'USDT' })
}
async function load(before = '', silent = false) {
  const turn = ++epoch
  loading.value = !silent
  if (!silent) error.value = ''
  const q = {}
  if (filter.value) q.id = filter.value
  if (coin.value !== 'all') q.asset = coin.value
  if (action.value !== 'all') q.op = action.value
  if (before) q.before = before
  const history = tab.value === 'history'
  const query = Object.entries(q)
    .map(([k, v]) => k + '=' + encodeURIComponent(v))
    .join('&')
  try {
    const page = await request(history ? '/earn/history' + (query ? '?' + query : '') : '/earn')
    if (!current() || turn !== epoch) return
    if (history) {
      if (!validEarnHistory(page, owner, q)) throw Error('凭证信息不一致，请刷新')
      rows.value = before ? [...rows.value, ...page.items] : page.items
      next.value = page.next
    } else {
      if (!validEarnOverview(page, owner)) throw Error('产品或持仓校验失败，请刷新')
      info.value = page
      offset = page.time - Math.floor(Date.now() / 1000)
      clock.value = page.time
      error.value = ''
    }
  } catch (e) {
    if (turn === epoch && current()) error.value = e.message
  } finally {
    if (turn === epoch) loading.value = false
  }
}
function resetRows() {
  rows.value = []
  expanded.value = ''
  next.value = ''
}
function allRecords() {
  coin.value = 'all'
  action.value = 'all'
  filter.value = ''
  notice.value = ''
  resetRows()
  load()
}
function selectCoin(k) {
  coin.value = k
  resetRows()
  load()
}
function selectAction(k) {
  action.value = k
  resetRows()
  load()
}
function switchTab(k) {
  if (busy.value) return
  tab.value = k
  notice.value = ''
  if (k === 'history') allRecords()
  else load()
}
function chooseWallet(wallet) {
  account.value = wallet
  raw.value = ''
}
function choose(p, op) {
  if (['auto','reinvest'].includes(op)?rollLocked(p,op):locked(p)) return
  epoch++
  loading.value = false
  error.value = ''
  notice.value = ''
  account.value = op === 'subscribe' && info.value.funds[p.asset].funding !== '0' ? 'funding' : 'spot'
  reviewing.value = op === 'collect'
  raw.value = ''
  draft.value = { p, op }
}
function cancel() {
  if (!busy.value) {
    draft.value = null
    error.value = ''
    load()
  }
}
function release(q) {
  if (uni.getStorageSync(slot)?.nonce === q.nonce) uni.removeStorageSync(slot)
  forgetCommand(q.key, q.nonce)
  pending.value = null
}
async function posted(r, q) {
  if (!earnMatches(r, owner, q.body)) throw Error('返回的凭证与原请求不符，请核对')
  release(q)
  draft.value = null
  error.value = ''
  if(r.state==='auto'){
    tab.value='mine'
    notice.value=r.enabled?'已开启自动复投，累计上限 '+r.limit+' '+r.asset:'已关闭自动复投'
    await load()
    return
  }
  notice.value = (r.roll?'本次复投':earnEvents[r.state]) + '已完成'
  tab.value = 'history'
  filter.value = r.id
  coin.value = 'all'
  action.value = 'all'
  rows.value = [r]
  expanded.value = r.id
  next.value = null
  info.value = null
  await refresh()
}
function stored() {
  const q = uni.getStorageSync(slot)
  if (
    !q ||
    q.owner !== owner ||
    typeof q.key !== 'string' ||
    !/^[\w-]{12,96}$/.test(q.nonce) ||
    !['earn_subscribe', 'earn_collect', 'earn_redeem','earn_reinvest','earn_auto'].includes(q.body?.kind)
  )
    return null
  return q
}
async function submit() {
  if (!current() || busy.value || !body.value || !reviewing.value || (rolling.value?rollLocked(draft.value.p,draft.value.op):locked(draft.value.p))) return
  busy.value = true
  error.value = ''
  epoch++
  let q
  try {
    const old = stored()
    if (old) {
      pending.value = old
      draft.value = null
      return
    }
    q = { ...rememberCommand(body.value), owner, body: body.value }
    uni.setStorageSync(slot, q)
    const r = await command(q.body, q.nonce)
    if (current()) await posted(r, q)
  } catch (e) {
    if (!current()) return
    if (q && (!e.status || e.commandNonce || e.status >= 500 || e.status === 401)) {
      pending.value = q
      draft.value = null
    } else if (q) release(q)
    error.value = e.message
  } finally {
    busy.value = false
  }
}
async function resolve() {
  const q = pending.value
  if (!q || busy.value || !current()) return
  busy.value = true
  error.value = ''
  epoch++
  loading.value = false
  try {
    const result = await request('/earn/requests/resolve', 'POST', q.body, q.nonce)
    if (!current()) return
    if (result.owner !== owner || result.operation !== q.nonce) throw Error('原请求与当前账户不符')
    if (result.status === 'posted') await posted(result.item, q)
    else if (result.status === 'abandoned' && result.item === null) {
      release(q)
      notice.value = '原请求未入账，已终止。可重新核对后提交。'
      await load()
    } else throw Error('无法确认原操作，请稍后核对')
  } catch (e) {
    if (current()) error.value = e.message
  } finally {
    busy.value = false
  }
}
onMounted(() => {
  pending.value = stored()
  load()
  timer = setInterval(() => {
    if (!visible || !current()) return
    clock.value = Math.floor(Date.now() / 1000) + offset
    if (++ticks % 12 === 0 && tab.value !== 'history' && !draft.value && !busy.value && !loading.value)
      load('', true)
  }, 1000)
})
onShow(() => {
  if (!visible && !busy.value && !draft.value) load()
  visible = true
})
onHide(() => {
  visible = false
})
onBeforeUnmount(() => {
  active = false
  epoch++
  clearInterval(timer)
})
</script>
<style scoped>
.roll-links{display:flex;flex-wrap:wrap;gap:3px 10px;justify-content:space-between}
.roll-panel,.roll-proof{font-size:12px;line-height:1.55;background:#f6f8fa;border-radius:6px;padding:6px 9px;margin:7px 0;overflow-wrap:anywhere;font-variant-numeric:tabular-nums}
.roll-panel .line,.roll-proof .line{gap:7px;min-width:0;margin:2px 0}
.roll-panel .text-btn,.roll-proof .text-btn{padding:4px 0;margin:0;font-size:12px;color:#886000;flex-shrink:0}
.roll-panel .line>text:last-child,.roll-proof .line>text:last-child{text-align:right;min-width:0}
.earn-stack,
.earn-sheet {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}
.earn-tabs,
.line,
.actions,
.choose-account {
  display: flex;
  align-items: center;
  gap: 8px;
}
.earn-tabs {
  gap: 14px;
}
.earn-tabs .tab {
  min-height: 34px;
  font-size: 15px;
  padding: 2px 0;
  flex: none;
  background: transparent;
  border-radius: 0;
  position: relative;
}
.earn-tabs .tab.on:after {
  content: '';
  position: absolute;
  width: 21px;
  left: 50%;
  transform: translateX(-50%);
  bottom: 0;
  height: 3px;
  background: #f0b90b;
  border-radius: 2px;
  border: 0;
}
.earn-confirm-account .strong {
  color: #171f29;
}
.earn-tabs .text-btn {
  margin-left: auto;
}
.line {
  justify-content: space-between;
  min-width: 0;
  min-height: 26px;
}
.line > text:last-child {
  text-align: right;
  overflow-wrap: anywhere;
  min-width: 0;
}
.line > text:first-child {
  flex-shrink: 0;
}
.earn-offer .line.small,
.details .line {
  gap: 10px;
}
.meta {
  padding-top: 7px;
}
.facts {
  display: grid;
  grid-template-columns: 4fr 6fr;
  gap: 8px;
  margin: 14px 0 8px;
}
.facts > view {
  min-width: 0;
}
.facts > view:last-child {
  text-align: right;
}
.yield {
  display: block;
  font-size: 19px;
  font-weight: 600;
  line-height: 1.5;
  overflow-wrap: anywhere;
}
.actions:not(:empty) {
  margin-top: 10px;
}
.actions .btn,
.choose-account .chip {
  flex: 1;
  min-width: 0;
  justify-content: center;
  text-align: center;
}
.actions .btn {
  min-height: 38px;
  padding: 0 4px;
  font-size: 14px;
}
.earn-sheet {
  font-size: 14px;
  line-height: 1.55;
  gap: 11px;
}
.earn-sheet .actions {
  margin-top: 0;
}
.earn-sheet .chip {
  padding: 9px;
}
.rules-note,
.details {
  background: var(--soft);
  padding: 10px;
  border-radius: 6px;
}
.earn-pending .small,
.empty-earn .strong {
  margin: 8px 0;
}
.empty-earn,
.center-note {
  text-align: center;
  padding: 26px 12px;
}
.empty-earn .text-btn {
  margin-top: 12px;
}
.earn-entry {
  width: 100%;
  text-align: left;
  background: white;
  padding: 12px 0;
  line-height: 1.55;
}
.earn-entry view {
  flex: none;
}
.ref {
  overflow-wrap: anywhere;
  line-height: 1.5;
  margin-bottom: 4px;
}
.event + .event {
  border-top: 1px solid var(--line);
}
.filters {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 8px;
  padding-bottom: 6px;
}
.details {
  margin-bottom: 8px;
}
@media (min-width: 760px) {
  .earn-stack {
    max-width: 740px;
    margin: auto;
  }
}
@media (max-width: 355px) {
  .earn-tabs {
    gap: 10px;
  }
  .earn-tabs .tab {
    font-size: 14px;
  }
  .earn-sheet {
    font-size: 13px;
  }
  .yield {
    font-size: 17px;
  }
  .line.small {
    font-size: 12px;
  }
}
</style>
