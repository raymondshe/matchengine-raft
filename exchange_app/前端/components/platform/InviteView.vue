<template>
  <view class="invite-page">
    <view v-if="pending" class="panel pad pending">
      <text class="strong"
        >有一笔{{ pending.body.kind === 'invite_create' ? '创建' : '停用' }}邀请的请求待核对</text
      >
      <text class="block small">只查询原结果，未受理的请求会作废。</text>
      <button class="btn outline invite-resolve" :disabled="busy" @click="resolve">核对原申请</button>
    </view>
    <view v-if="failure || note" :class="['panel pad small', { down: failure }]" role="status">{{
      failure || note
    }}</view>
    <view v-if="!page" class="panel pad line"
      ><text class="muted small">{{ loading ? '正在核对邀请记录…' : '暂时无法读取邀请记录' }}</text
      ><button class="text-btn" :disabled="loading" @click="read()">刷新</button></view
    >
    <template v-else>
      <text v-if="incoming && s.binding?.code !== incoming" class="small muted block"
        >邀请码仅在新注册时使用，当前账户未作更改。</text
      >
      <view v-if="!reference" class="panel pad hero">
        <view class="line">
          <view class="line title"
            ><view class="emblem" aria-hidden="true"><view /><view /></view><text class="h3">邀请好友</text>
            <text :class="['status', { enabled: active }]">{{
              active ? '进行中' : page.policy.revision === '0' ? '未开启' : '已暂停'
            }}</text></view
          >
          <button class="text-btn small invite-rules" @click="modal = 'rules'">规则 ›</button>
        </view>
        <view class="figures">
          <view
            ><text class="muted small">总返佣比例</text
            ><text class="big">{{ s.rate }}<text class="pct">%</text></text></view
          >
          <view
            ><text class="muted small">已邀请</text><text class="big">{{ s.joined }}</text></view
          >
          <view
            ><text class="muted small">有效邀请码</text
            ><text class="big"
              >{{ s.live }}<text class="small muted"> / {{ s.limit }}</text></text
            ></view
          >
        </view>
        <button class="tier" @click="livePage('xlan')">
          <text>持有 {{ s.balance }} XLAN</text
          ><text
            >{{ s.rate === 20 ? '已达最高档' : s.rate === 10 ? '满 0.5 枚享 15%' : '满 5 枚享 20%' }} ›</text
          >
        </button>
        <text v-if="!active" class="small muted block info"
          >当前不接受新邀请，期间的成交不享返佣。历史记录仍可查。</text
        >
        <text v-else-if="s.live >= s.limit" class="small block info"
          >有效邀请码已达上限，停用旧码后可再创建。</text
        >
        <button
          v-else
          class="btn primary wide invite-new"
          :disabled="locked || profile?.user?.frozen"
          @click="create"
        >
          创建邀请码
        </button>
      </view>
      <view v-if="!reference && (s.binding || s.totals.length)" class="panel pad income">
        <view class="line"
          ><text class="strong">累计到账</text><text class="small muted">资金账户</text></view
        >
        <view v-if="s.totals.length" class="totals small">
          <text class="muted">币种</text><text class="muted">邀请返佣</text
          ><text class="muted">我的返费</text>
          <template v-for="r in s.totals" :key="r.asset"
            ><text>{{ r.asset }}</text
            ><text>{{ r.inviter }}</text
            ><text>{{ r.friend }}</text></template
          >
        </view>
        <text v-else class="small muted block">还没有到账记录</text>
        <view v-if="s.binding" class="binding small">
          <view class="line"
            ><text>我注册时使用的码</text><text selectable class="numeric">{{ s.binding.code }}</text></view
          >
          <text class="muted">我的返费　现货与逐仓 {{ s.binding.spot }}%　永续 {{ s.binding.perp }}%</text>
        </view>
      </view>
      <view class="panel pad records">
        <view class="line">
          <template v-if="reference">
            <text class="h3">我的邀请凭证</text
            ><button class="text-btn" @click="choose('credits')">全部记录 ›</button>
          </template>
          <template v-else>
            <view class="line tabs">
              <button
                v-for="(name, k) in tabs"
                :key="k"
                :class="['tab', 'invite-' + k, { selected: view === k }]"
                :aria-pressed="view === k"
                @click="choose(k)"
              >
                {{ name }}
              </button>
            </view>
            <button class="text-btn small invite-refresh" :disabled="busy || loading" @click="read()">
              刷新
            </button>
          </template>
        </view>
        <view v-if="!reference" class="filters">
          <button
            v-for="(name, k) in links ? linkFilters : directions"
            :key="k"
            :class="['filter', 'invite-filter-' + k, { picked: scope === k }]"
            @click="filter('scope', k)"
          >
            {{ name }}
          </button>
          <button
            v-if="!links"
            :class="['filter', 'invite-more', { picked: market || asset }]"
            @click="modal = 'filters'"
          >
            {{ market || asset ? '已筛选' : '筛选' }}⌄
          </button>
        </view>
        <button v-if="code" class="text-btn small invite-clear" @click="filter('code', '')">
          邀请码 {{ code }}　×
        </button>
        <view v-if="!page.items.length" class="empty small muted">{{
          reference ? '未找到本账户的这张凭证' : links ? '暂无符合条件的邀请码' : '暂无符合条件的返佣或返费'
        }}</view>
        <template v-else-if="links">
          <view v-for="r in page.items" :key="r.code" class="entry invite-code">
            <view class="line"
              ><text class="strong numeric" selectable>{{ r.code }}</text
              ><text :class="['small', r.retiredMs ? 'muted' : active ? 'up' : '']">{{
                r.retiredMs ? '已停用' : active ? '可邀请' : '活动暂停'
              }}</text></view
            >
            <text class="block small">好友返费　现货与逐仓 {{ r.spot }}%　永续 {{ r.perp }}%</text>
            <text class="block small muted">{{ r.joined }} 人注册 · {{ r.traded }} 人有有效成交</text>
            <text class="block small muted"
              >{{ r.retiredMs ? '停用' : '创建' }}于 {{ beijing(r.retiredMs || r.atMs) }}</text
            >
            <view class="actions">
              <template v-if="!r.retiredMs && active">
                <button class="text-btn small invite-copy" @click="copy(r.code)">复制码</button>
                <button
                  v-if="origin"
                  class="text-btn small invite-url"
                  @click="copy(inviteLink(origin, r.code))"
                >
                  复制链接
                </button>
              </template>
              <button class="text-btn small invite-results" @click="byCode(r.code)">看返佣</button>
              <button v-if="!r.retiredMs" class="text-btn small retire" :disabled="locked" @click="retire(r)">
                停用
              </button>
            </view>
          </view>
        </template>
        <template v-else>
          <view v-for="r in page.items" :key="r.id" class="entry invite-row">
            <view class="line"
              ><text class="strong"
                >{{ r.direction === 'inviter' ? '邀请返佣' : '我的返费' }} ·
                {{ inviteMarkets[r.market] }}</text
              ><text :class="['strong numeric', { up: r.movement }]"
                >{{ r.movement ? '+' : '' }}{{ r.amount }} {{ r.asset }}</text
              ></view
            >
            <view class="line small muted"
              ><text>{{ beijing(r.atMs) }}</text
              ><text>{{ inviteStates[r.state] }}</text></view
            >
            <view v-if="expanded === r.id || reference" class="detail small">
              <view class="line"
                ><text>邀请码</text><text selectable>{{ r.code }}</text></view
              >
              <view v-if="r.order" class="line"
                ><text>{{ r.symbol }} / USDT</text><text>成交 #{{ r.fill }}</text></view
              >
              <view v-if="r.order" class="line"
                ><text>净手续费</text><text>{{ r.basis }} {{ r.asset }}</text></view
              >
              <view class="line"
                ><text>本笔比例</text><text>{{ r.pct }}%</text></view
              >
              <view v-if="r.movement" class="line"
                ><text>资金账户流水</text><text>#{{ r.movement }}</text></view
              >
              <text class="block muted" selectable>凭证 {{ r.id }}</text>
              <button
                v-if="r.movement"
                :disabled="profile?.user?.frozen"
                class="text-btn small invite-transfer"
                @click="
                  livePage('funds', {
                    mode: 'transfer',
                    section: 'invite',
                    order: r.id,
                    from: 'funding',
                    to: 'spot',
                    asset: r.asset
                  })
                "
              >
                划入现货账户 ›
              </button>
              <text v-if="r.state === 'excluded'" class="block"
                >双方直接成交、账户受限或设备不符合条件时不返费。</text
              >
            </view>
            <view class="actions">
              <button
                v-if="!reference"
                class="text-btn small invite-expand"
                @click="expanded = expanded === r.id ? '' : r.id"
              >
                {{ expanded === r.id ? '收起' : '凭证' }}
              </button>
              <button
                v-if="r.order"
                class="text-btn small invite-trade"
                @click="livePage('orders', { section: 'executions', order: r.order })"
              >
                原成交
              </button>
              <button
                v-if="r.movement"
                class="text-btn small invite-wallet"
                @click="livePage('orders', { section: 'flows', mode: 'funding', symbol: r.asset })"
              >
                资金流水
              </button>
              <button
                class="text-btn small invite-help"
                @click="contactReceipt({ type: 'invite', id: r.id })"
              >
                咨询客服
              </button>
            </view>
          </view>
        </template>
        <view v-if="trail.length || page.next" class="line pager"
          ><button class="text-btn" :disabled="loading || !trail.length" @click="turn(false)">上一页</button
          ><text class="muted small">第 {{ trail.length + 1 }} 页</text
          ><button class="text-btn" :disabled="loading || !page.next" @click="turn(true)">
            下一页
          </button></view
        >
      </view>
    </template>
    <Sheet v-if="modal === 'rules'" title="邀请与返佣规则" @close="close">
      <view class="grid">
        <text
          >仅限好友注册时绑定一次。每次只奖励直接邀请人和好友本人。双方直接成交、同一设备、设备信息缺失或账户受限时不予返佣。</text
        >
        <text class="strong">按邀请人成交前的 XLAN 持有量分档</text>
        <view v-for="(rate, k) in tiers" :key="k" class="line"
          ><text>{{ k }}</text
          ><text class="strong">{{ rate }}%</text></view
        >
        <text
          >先扣除 BNB 优惠、XLAN 抵扣和 VIP
          返费，再按净手续费分成。好友获得你设定的比例，你获得余下比例。总比例 15%、好友 5% 时，你得
          10%。</text
        >
        <text
          >活动开启期间的现货、逐仓与永续收费成交适用。按实际手续费币种记入资金账户，分别向下截取 8 位。逐仓
          BNB 待结算时，按成交时规则在结算后发放。</text
        >
        <text>停用邀请码只影响新注册。暂停活动后，暂停期内的成交不补发。</text>
      </view>
    </Sheet>
    <Sheet v-if="modal === 'filters'" title="筛选记录" @close="close">
      <view v-for="(opts, k) in filters" :key="k" class="options">
        <text class="strong block">{{ k === 'market' ? '市场' : '到账币种' }}</text>
        <view class="actions"
          ><button
            v-for="(v, key) in opts"
            :key="key"
            :class="['filter', { picked: (k === 'market' ? market : asset) === key }]"
            @click="filter(k, key)"
          >
            {{ v }}
          </button></view
        >
      </view>
      <button class="btn primary wide" @click="close">完成</button>
    </Sheet>
    <Sheet v-if="review" :title="review.code ? '停用邀请码' : '设置好友返费'" @close="close">
      <view v-if="review.code" class="grid">
        <text class="strong" selectable>{{ review.code }}</text
        ><text>停用后无法恢复，也不能用于新注册。已绑定的 {{ review.joined }} 位好友继续按原比例参与。</text>
      </view>
      <view v-else class="grid">
        <text
          >当前总比例 {{ review.rate }}%。按净手续费分配，好友比例创建后固定。你的比例随 XLAN
          持有量变化。</text
        >
        <view v-for="(label, k) in fields" :key="k" class="split">
          <view class="line"
            ><text class="strong">{{ label }}</text>
            <view class="adjust"
              ><button :class="'less-' + k" :disabled="busy || !rates[k]" @click="rates[k]--">−</button
              ><text>{{ rates[k] }}%</text
              ><button :class="'more-' + k" :disabled="busy || rates[k] >= 10" @click="rates[k]++">
                ＋
              </button></view
            >
          </view>
          <view class="bar"><view :style="{ width: (100 * rates[k]) / review.rate + '%' }" /></view>
          <view class="line small"
            ><text>好友 {{ rates[k] }}%</text><text>你 {{ review.rate - rates[k] }}%</text></view
          >
        </view>
      </view>
      <button class="btn primary wide section-gap invite-confirm" :disabled="busy" @click="send">
        {{ review.code ? '确认停用' : '确认创建' }}
      </button>
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed, shallowRef, reactive, watch, onBeforeUnmount } from 'vue'
import Sheet from '../Sheet.vue'
import { registerChartBack, useChartVisibility } from '../chart/navigation.js'
import {
  platformApiOrigin,
  token,
  profile,
  request,
  command,
  rememberCommand,
  forgetCommand,
  livePage,
  contactReceipt
} from '../../services/platform.js'
import {
  inviteLink,
  inviteAssets,
  inviteMarkets,
  inviteStates,
  validInvitePage,
  validPending,
  validAck
} from '../../utils/invite.js'
import { beijing } from '../../utils/tradeCooling.js'
const props = defineProps({ owner: String, reference: String, incoming: String })
const owner = props.owner,
  session = token.value,
  visible = useChartVisibility()
const slot = 'exchange.invite.v1.' + platformApiOrigin + '.' + owner
let origin = ''
// #ifdef H5
origin = typeof location !== 'undefined' ? location.origin : ''
// #endif
const tabs = { credits: '到账记录', links: '邀请码' },
  directions = { all: '全部', inviter: '邀请返佣', friend: '我的返费' },
  linkFilters = { all: '全部', live: '有效', retired: '已停用' }
const fields = { spot: '现货与逐仓', perp: '永续合约' },
  tiers = { '不足 0.5 枚': 10, '0.5 至不足 5 枚': 15, '5 枚及以上': 20 }
const filters = {
  market: { '': '全部', ...inviteMarkets },
  asset: { '': '全部', ...Object.fromEntries(inviteAssets.map((k) => [k, k])) }
}
const view = ref('credits'),
  scope = ref('all'),
  asset = ref(''),
  market = ref(''),
  code = ref(''),
  trail = ref([]),
  reference = ref(props.reference || '')
const links = computed(() => view.value === 'links'),
  expanded = ref(''),
  modal = ref('')
const page = shallowRef(null),
  s = computed(() => page.value?.summary),
  active = computed(() => page.value?.policy.active)
const pending = shallowRef(null),
  review = shallowRef(null),
  rates = reactive({ spot: 5, perp: 5 })
const busy = ref(false),
  loading = ref(false),
  failure = ref(''),
  note = ref(''),
  storageError = ref(false)
const locked = computed(() => !!(pending.value || busy.value || loading.value || storageError.value))
let alive = true,
  version = 0
const current = () => alive && profile.value?.user?.id === owner && session === token.value
function close() {
  if (!busy.value) {
    review.value = null
    modal.value = ''
  }
}
function reset() {
  trail.value = []
  page.value = null
  expanded.value = ''
  reference.value = ''
  note.value = ''
}
function choose(k, filterCode = '') {
  if (busy.value) return
  reset()
  code.value = filterCode
  view.value = k
  scope.value = 'all'
  market.value = asset.value = ''
  read()
}
function byCode(x) {
  choose('credits', x)
}
function filter(k, value) {
  if (busy.value) return
  const target = { scope, code, market, asset }[k]
  if (target.value === value) return
  target.value = value
  reset()
  read()
}
function turn(next) {
  if (busy.value || loading.value) return
  if (next) trail.value.push(page.value.next)
  else trail.value.pop()
  expanded.value = ''
  page.value = null
  read()
}
async function read() {
  if (!current() || !visible.value || busy.value) return
  const v = ++version
  loading.value = true
  const q = { view: view.value, limit: 10 }
  if (code.value) q.code = code.value
  if (trail.value.length) q.before = trail.value[trail.value.length - 1]
  if (links.value) {
    if (scope.value !== 'all') q.active = String(scope.value === 'live')
  } else {
    if (scope.value !== 'all') q.direction = scope.value
    if (market.value) q.market = market.value
    if (asset.value) q.asset = asset.value
    if (reference.value) q.id = reference.value
  }
  try {
    const r = await request(
      '/invites?' +
        Object.entries(q)
          .map(([k, x]) => k + '=' + encodeURIComponent(x))
          .join('&')
    )
    if (!current() || v !== version) return
    if (!validInvitePage(r, owner, q)) throw Error('邀请记录与账户或筛选条件不符，请刷新')
    if (!storageError.value) failure.value = ''
    page.value = r
  } catch (e) {
    if (current() && v === version) {
      page.value = null
      failure.value = e.message
    }
  } finally {
    if (v === version) loading.value = false
  }
}
function copy(data) {
  if (data)
    uni.setClipboardData({
      data,
      fail() {
        uni.showToast({ title: '请长按邀请码复制', icon: 'none' })
      }
    })
}
function create() {
  if (!active.value || locked.value) return
  rates.spot = rates.perp = 5
  review.value = { rate: s.value.rate, expected: page.value.policy.revision }
}
function retire(x) {
  if (!locked.value) review.value = x
}
function stored() {
  const p = uni.getStorageSync(slot)
  if (!p) return null
  if (!validPending(p, owner)) throw Error('本机待核对记录异常，请暂缓操作并联系客服')
  return p
}
function release(p) {
  if (uni.getStorageSync(slot)?.nonce === p.nonce) uni.removeStorageSync(slot)
  forgetCommand(p.key, p.nonce)
  pending.value = null
}
function posted(p, r) {
  if (!validAck(r, p)) throw Error('返回的邀请凭证与申请不符，请核对原申请')
  release(p)
  reset()
  view.value = 'links'
  scope.value = 'all'
  code.value = ''
  note.value = (p.body.code ? '已停用 ' : '已创建 ') + r.code
}
async function send() {
  const a = review.value
  if (!current() || !a || !visible.value || locked.value) return
  const body = a.code
    ? { kind: 'invite_retire', code: a.code }
    : { kind: 'invite_create', spot: rates.spot, perp: rates.perp, expected: a.expected }
  busy.value = true
  let p,
    sent = false
  note.value = failure.value = ''
  try {
    pending.value = stored()
    if (pending.value) return
    p = { ...rememberCommand(body), body, owner }
    uni.setStorageSync(slot, p)
    if (stored()?.nonce !== p.nonce) throw Error('未保存请求编号，操作已中止')
    sent = true
    const r = await command(body, p.nonce)
    if (current()) posted(p, r)
  } catch (e) {
    if (!current()) return
    if (sent && (!e.status || e.status >= 500 || e.commandNonce || [401, 408, 409].includes(e.status)))
      pending.value = p
    else if (p) release(p)
    note.value = e.message
  } finally {
    busy.value = false
    close()
    read()
  }
}
async function resolve() {
  const p = pending.value
  if (!current() || !visible.value || busy.value || !p) return
  busy.value = true
  note.value = failure.value = ''
  try {
    const r = await request('/invites/resolve', 'POST', p.body, p.nonce)
    if (!current()) return
    if (r.owner !== owner || r.operation !== p.nonce) throw Error('申请编号或账户不符')
    if (r.status === 'posted') posted(p, r.item)
    else if (r.status === 'abandoned' && r.item === null) {
      release(p)
      note.value = '原申请未提交，已作废。'
    } else throw Error('暂时无法核实回执，请稍后再试')
  } catch (e) {
    if (current()) note.value = e.message
  } finally {
    busy.value = false
    read()
  }
}
watch(
  visible,
  (on) => {
    version++
    loading.value = false
    if (!on) {
      close()
      return
    }
    if (!current()) return
    try {
      pending.value = stored()
      storageError.value = false
    } catch (e) {
      storageError.value = true
      failure.value = e.message
    }
    read()
  },
  { immediate: true }
)
registerChartBack(() => {
  if (busy.value) return true
  if (modal.value || review.value) {
    close()
    return true
  }
  return false
})
onBeforeUnmount(() => {
  alive = false
  version++
})
</script>
<style scoped>
.invite-page,
.grid {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 10px;
  line-height: 1.6;
  overflow-wrap: anywhere;
}
.invite-page {
  font-size: 14px;
  font-variant-numeric: tabular-nums;
}
.invite-page .panel {
  border-radius: 8px;
  padding: 13px;
}
.hero {
  background: linear-gradient(150deg, #fff 58%, #fffbef);
}
.line,
.figures,
.actions,
.filters,
.adjust,
.tier {
  display: flex;
  gap: 8px;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
}
.title,
.filters,
.actions {
  justify-content: flex-start;
}
.emblem {
  display: flex;
  width: 31px;
  align-items: center;
  padding-left: 3px;
}
.emblem view {
  box-sizing: border-box;
  width: 16px;
  height: 16px;
  transform: rotate(45deg);
  border: 4px solid #f0b90b;
  flex: none;
  border-radius: 3px;
}
.emblem view + view {
  margin-left: -5px;
  border-color: #222a36;
}
.status,
.filter {
  color: #596372;
  background: #f4f6f8;
  padding: 2px 7px;
  border-radius: 5px;
  font-size: 12px;
}
.enabled {
  color: #795700;
  background: #fff3ce;
}
.figures {
  display: grid;
  grid-template-columns: 1.2fr 0.83fr 1fr;
  margin: 15px 0 10px;
}
.big {
  display: block;
  font-size: 25px;
  font-weight: 650;
  line-height: 1.35;
}
.pct {
  font-size: 18px;
}
.tier {
  width: 100%;
  background: #faf8f0;
  padding: 9px 10px;
  border-radius: 5px;
  line-height: 1.6;
  font-size: 12px;
  color: #705213;
}
.invite-new,
.info,
.invite-resolve {
  margin-top: 12px;
}
.totals {
  display: grid;
  grid-template-columns: minmax(40px, 0.6fr) 1fr 1fr;
  text-align: right;
  gap: 5px;
  margin: 10px 0 2px;
}
.totals text:nth-child(3n + 1) {
  text-align: left;
  font-weight: 550;
}
.binding,
.entry,
.pager {
  margin-top: 10px;
  padding-top: 10px;
  border-top: 1px solid #edf0f3;
}
.tabs {
  gap: 18px;
}
.tab {
  padding: 3px 0 7px;
  font-size: 15px;
  color: #707a8a;
  font-weight: 550;
  border-bottom: 3px solid transparent;
}
.selected {
  border-color: #f0b90b;
  color: #171e27;
}
.filters {
  margin: 11px 0 6px;
  gap: 6px;
}
.filter {
  line-height: 24px;
  padding: 2px 8px;
}
.picked {
  color: #202933;
  background: #fff0c0;
  font-weight: 550;
}
.empty {
  padding: 24px 0 18px;
  text-align: center;
}
.actions {
  gap: 6px 15px;
  margin-top: 4px;
}
.actions button {
  min-height: 32px;
  margin: 0;
}
.actions .retire {
  color: #8b3344;
  margin-left: auto;
}
.entry > .line {
  align-items: baseline;
  gap: 4px;
}
.numeric {
  font-variant-numeric: tabular-nums;
}
.detail,
.split {
  background: #f7f8fa;
  border-radius: 6px;
  padding: 10px;
  margin: 8px 0 5px;
  line-height: 1.85;
}
.options {
  margin-bottom: 16px;
}
.adjust {
  gap: 0;
  flex-wrap: nowrap;
  background: white;
  border-radius: 5px;
}
.adjust button,
.adjust text {
  text-align: center;
  width: 36px;
  line-height: 38px;
  font-weight: 600;
}
.adjust button {
  font-size: 17px;
}
.adjust button[disabled] {
  opacity: 0.3;
}
.bar {
  height: 6px;
  border-radius: 4px;
  overflow: hidden;
  background: #3e4a5e;
  margin: 12px 0 5px;
}
.bar view {
  height: 100%;
  background: #f0b90b;
}
@media (max-width: 350px) {
  .invite-page .panel {
    padding: 10px;
  }
  .filter {
    padding: 1px 6px;
  }
  .actions {
    gap: 3px 10px;
  }
}
</style>
