<template>
  <view class="ladder stack">
    <view v-if="pending" class="panel pad stack ladder-pending">
      <text class="strong">分档保护申请待核对</text>
      <text class="small muted">查询原回执。尚未入账的申请将同时终止，防止迟到的请求再次生效。</text>
      <button class="btn primary wide" :disabled="busy" @click="resolve">核对原申请</button>
    </view>
    <text v-if="error" class="down small" role="alert">{{ error }}</text>
    <text v-if="note" class="up small ladder-note">{{ note }}</text>
    <view v-if="groupId" class="panel pad stack ladder-report">
      <view class="line">
        <text class="h3">{{ symbol }}/USDT · 分档记录</text>
        <button class="text-btn" :disabled="reading" @click="read">刷新</button>
      </view>
      <text class="muted tiny id" selectable>组号 {{ groupId }}</text>
      <text v-if="readError" class="down small">{{ readError }}</text>
      <template v-if="items.length">
        <view class="numbers group-totals">
          <view
            ><text>{{ sliceLabel }}已成交</text><text>{{ totals.filled }} {{ symbol }}</text></view
          >
          <view
            ><text>{{ sliceLabel }}挂单中</text><text>{{ totals.resting }} {{ symbol }}</text></view
          >
          <view
            ><text>{{ sliceLabel }}待触发</text><text>{{ totals.active }} 档</text></view
          >
        </view>
        <view class="line group-actions">
          <button class="chip group-contact" @click="contactReceipt({ type: 'exit_ladder', id: groupId })">
            带凭证咨询
          </button>
          <button
            v-if="next || trail.length || totals.active"
            class="chip group-cancel"
            :disabled="busy || !!pending"
            @click="cancelAll"
          >
            撤销整组
          </button>
          <text v-else class="small muted">本组条件已结束</text>
        </view>
        <text class="tiny muted"
          >每档独立触发。对手换手产生的接续仓位单独列出，已送入盘口的限价余量可在明细中撤回。</text
        >
        <view v-for="r in sorted" :key="r.id" class="tier-record">
          <view class="line">
            <text class="strong">第 {{ r.tier }} 档 {{ r.coverage?.parent ? '· 接续仓位' : '' }}</text>
            <button v-if="r.state === 'armed'" class="text-btn small" @click="editLot(r.contract)">
              查看本仓设置 ›
            </button>
          </view>
          <ExitPlanStatus :plan="r" inside-ladder @changed="changed" />
        </view>
        <view v-if="next || trail.length" class="line small">
          <button class="chip" :disabled="reading || !trail.length" @click="back">上一页</button>
          <text>第 {{ trail.length + 1 }} 页</text>
          <button class="chip" :disabled="reading || !next" @click="forward">下一页</button>
        </view>
      </template>
      <text v-else-if="!readError" class="small muted">{{
        reading ? '读取中…' : '本账户没有对应分档记录'
      }}</text>
      <button v-if="contract" class="btn outline wide" @click="backToLot">返回本仓设置</button>
    </view>
    <template v-else>
      <view v-if="lot" class="panel pad stack ladder-head">
        <view class="line">
          <view class="inline"
            ><text class="h3">{{ symbol }}/USDT</text>
            <text :class="['direction', lot.side === 'long' ? 'buy' : 'sell']">{{
              lot.side === 'long' ? '多仓' : '空仓'
            }}</text></view
          >
          <button class="text-btn small" @click="rules = true">分档规则</button>
        </view>
        <view class="numbers">
          <view
            ><text>开仓价</text><text>{{ lot.entry }}</text></view
          >
          <view
            ><text>标记价</text><text>{{ fresh ? info.mark?.price : '待更新' }}</text></view
          >
          <view
            ><text>可平 · {{ symbol }}</text
            ><text>{{ lot.closeable }}</text></view
          >
        </view>
        <view class="line muted tiny">
          <text>持仓 {{ lot.quantity }}</text
          ><text>挂单占用 {{ lot.pendingClose }}</text>
        </view>
        <button
          v-if="armed.length"
          class="plain current line ladder-active"
          @click="viewGroup(armed[0].ladder)"
        >
          <text class="strong">{{ armed.length }} 档待触发</text><text>查看与撤销 ›</text>
        </button>
        <text
          v-if="info.exitPlan?.state === 'armed' || info.trailingPlan?.state === 'armed'"
          class="small muted"
          >另有独立条件。分档设置会保留原单组和跟踪保护。</text
        >
      </view>
      <view v-if="!lot || riskError || !draft || !fresh || stale" class="panel pad stack">
        <text class="small" :class="{ down: riskError || stale }">{{
          riskError ||
          (!info
            ? '正在同步仓位…'
            : !lot
              ? '该仓位已结束或不属于本账户'
              : !info.exitLadder
                ? '服务暂不支持分档保护'
                : stale
                  ? '可平数量或原分档已变动，请载入最新数据。'
                  : '正在等待有效的标记价')
        }}</text>
        <button class="text-btn small" @click="reload">{{ stale ? '按最新数据重填' : '刷新仓位' }}</button>
        <button class="text-btn small" @click="livePage('orders', { section: 'exits' })">
          查看条件记录 ›
        </button>
      </view>
      <view v-if="draft && lot && !stale" class="panel pad stack editor">
        <view class="choices">
          <button
            v-for="(name, key) in ladderModes"
            :key="key"
            :class="['pick', 'mode-' + key, { on: draft.mode === key }]"
            @click="draft.mode = key"
          >
            {{ name }}
          </button>
        </view>
        <view class="line">
          <text class="muted small">触发依据</text>
          <view class="inline">
            <button
              v-for="(name, key) in sources"
              :key="key"
              :class="['chip', { active: draft.workingType === key }]"
              @click="draft.workingType = key"
            >
              {{ name }}
            </button>
          </view>
        </view>
        <view class="line">
          <text class="small muted">档数</text>
          <view class="inline">
            <button
              v-for="n in [2, 3, 4, 5]"
              :key="n"
              :class="['chip', 'tier-count-' + n, { active: draft.levels.length === n }]"
              @click="resize(n)"
            >
              {{ n }} 档
            </button>
          </view>
        </view>
        <view class="fill-row">
          <view class="inputbox interval-field"
            ><text class="muted small">间距</text
            ><input
              type="digit"
              v-model="step"
              class="step"
              placeholder="输入比例"
              maxlength="6"
              aria-label="每档间距"
            /><text>%</text></view
          >
          <button class="chip fill-prices" @click="fill">按 {{ reference || '参考价' }} 填价</button>
        </view>
        <view class="choices shares">
          <button v-for="n in [25, 50, 75, 100]" :key="n" class="pick" @click="split(n)">
            {{ n }}% 均分
          </button>
        </view>
        <view class="grid labels tiny muted">
          <text>档</text><text>数量</text><text v-for="[key, name] in legs" :key="key">{{ name }}价</text>
        </view>
        <view v-for="(level, i) in draft.levels" :key="i" class="tier-input">
          <view class="grid">
            <text class="strong index">{{ i + 1 }}</text>
            <input
              v-model="level.quantity"
              type="digit"
              :aria-label="'第' + (i + 1) + '档数量'"
              maxlength="16"
              placeholder="数量"
            />
            <input
              v-for="[key, name] in legs"
              :key="key"
              v-model="level[key].trigger"
              :aria-label="'第' + (i + 1) + '档' + name + '价'"
              type="digit"
              maxlength="14"
              :placeholder="aboveReference(lot.side, key) ? '高于市价' : '低于市价'"
            />
          </view>
          <button class="plain tier-edit small" @click="editing = i">
            <text v-for="[key, name] in legs" :key="key">{{ name }} {{ execution(level[key]) }}</text
            ><text class="chev">›</text>
          </button>
        </view>
        <view class="line small">
          <text class="muted">合计平仓</text
          ><text class="strong">{{ total || '—' }} / {{ lot.closeable }} {{ symbol }}</text>
        </view>
        <button
          class="plain line setting"
          :aria-pressed="draft.followPosition"
          @click="draft.followPosition = !draft.followPosition"
        >
          <text>对手换手后继续保护</text
          ><text class="toggle" :class="{ enabled: draft.followPosition }">{{
            draft.followPosition ? '已开' : '已关'
          }}</text>
        </button>
        <button
          class="plain line setting protect"
          :aria-pressed="draft.priceProtect"
          @click="draft.priceProtect = !draft.priceProtect"
        >
          <text>价差保护 · {{ gap }}</text
          ><text class="toggle" :class="{ enabled: draft.priceProtect }">{{
            draft.priceProtect ? '已开' : '已关'
          }}</text>
        </button>
        <PreventionChoice v-model="draft.selfTradePreventionMode" venue="perp" />
        <text v-if="!draft.followPosition" class="small down"
          >仅保护原仓位编号，换手后的新仓位不继承条件。</text
        >
        <text v-if="armed.length" class="tiny muted"
          >确认后仅替换本仓位现有的 {{ armed.length }} 档，其他仓位的条件保留。</text
        >
        <text v-if="message" class="small down" role="alert">{{ message }}</text>
        <button
          class="btn primary wide ladder-preview"
          :disabled="busy || !!pending || !!riskError || !fresh || info.frozen"
          @click="preview"
        >
          {{ busy ? '核对中…' : '核对 ' + draft.levels.length + ' 档条件' }}
        </button>
        <button class="text-btn small" @click="livePage('orders', { section: 'exits' })">
          查看全部条件记录 ›
        </button>
      </view>
    </template>
    <Sheet
      v-if="editing !== null && edited"
      :title="'第 ' + (editing + 1) + ' 档 · 执行方式'"
      @close="editing = null"
    >
      <view class="stack execution">
        <view v-for="[key, name] in legs" :key="key" class="stack">
          <view class="line">
            <text class="strong">{{ name }} {{ edited[key].trigger || '—' }}</text>
            <view class="inline"
              ><button
                v-for="(label, k) in kinds"
                :key="k"
                :class="['chip', key + '-' + k, { active: edited[key].execution === k }]"
                @click="edited[key].execution = k"
              >
                {{ label }}
              </button></view
            >
          </view>
          <template v-if="edited[key].execution === 'limit'">
            <PriceMatchPicker v-model="edited[key].priceMatch" />
            <view v-if="!edited[key].priceMatch" class="inputbox">
              <input
                type="digit"
                maxlength="14"
                :aria-label="name + '委托限价'"
                :placeholder="name + '委托限价'"
                v-model="edited[key].price"
              /><text>USDT</text>
            </view>
            <view class="choices">
              <button
                v-for="(label, tif) in exitPolicies"
                :key="tif"
                :class="['pick', { on: edited[key].timeInForce === tif }]"
                @click="edited[key].timeInForce = tif"
              >
                {{ tif }}
              </button>
            </view>
            <text class="tiny muted"
              >{{ exitPolicies[edited[key].timeInForce] }}。盘口取价时，缺少指定档位会使该档条件失效。</text
            >
          </template>
        </view>
        <text class="small muted">保护市价在标记价上下 10% 内撮合，未成交余量自动撤销。</text>
        <button class="btn primary wide execution-done" @click="editing = null">完成</button>
      </view>
    </Sheet>
    <Sheet v-if="review" :title="cancelling ? '撤销整组分档' : '确认分档止盈止损'" @close="dismiss">
      <view class="stack ladder-review">
        <template v-if="cancelling">
          <text class="strong">{{ symbol }}/USDT · 整组待触发条件</text>
          <text class="tiny id muted">{{ review.id }}</text>
          <text class="small"
            >同时撤销这组在原仓和所有接续仓位上尚未触发的档位。已触发的限价挂单继续有效，可在执行记录中单独撤回。</text
          >
        </template>
        <template v-else>
          <view class="line"
            ><text class="strong">{{ symbol }}/USDT · {{ lot?.side === 'long' ? '平多' : '平空' }}</text
            ><text class="strong">{{ totalSize(review.levels) }} {{ symbol }}</text></view
          >
          <text class="muted small">{{ exitSource(review.workingType) }} · {{ reference || '—' }} USDT</text>
          <view class="detail stack" v-for="(level, i) in review.levels" :key="i">
            <view class="line"
              ><text class="strong">第 {{ i + 1 }} 档</text
              ><text>{{ level.quantity }} {{ symbol }}</text></view
            >
            <template v-for="[key, name] in exitLegs" :key="key">
              <view class="line small" v-if="level[key]">
                <text :class="key === 'takeProfit' ? 'up' : 'down'"
                  >{{ name }} {{ aboveReference(lot?.side, key) ? '≥' : '≤' }} {{ level[key].trigger }}</text
                >
                <text>{{ exitExecutionLabel(level[key]) }}</text>
              </view>
            </template>
          </view>
          <text class="small"
            >{{ review.followPosition ? '对手换手后继续保护' : '仅保护当前仓位编号' }} ·
            {{ review.priceProtect ? '价差保护 ' + gap : '价差保护关闭' }}</text
          >
          <text class="small">自成交保护 · {{ preventionNames[review.selfTradePreventionMode] }}</text>
          <text class="small muted"
            >{{ feeRatesText(info?.feeSchedule) }} · 费率版 {{ review.feeRevision }}</text
          >
          <text class="small muted"
            >本组 {{ legCount }} 个条件 · 可用名额 {{ quota?.available.algo }} 个</text
          >
          <text v-if="review.replaceLevels.length" class="small down"
            >将替换本仓 {{ review.replaceLevels.length }} 档待触发条件，按名额净增量核对。</text
          >
          <text class="tiny muted"
            >同档一侧触发后另一侧失效。每档按触发时尚可平数量执行，已有平仓挂单优先。成交取决于实际盘口。</text
          >
        </template>
        <text class="small down" v-if="message">{{ message }}</text>
        <button
          class="btn primary wide ladder-confirm"
          :disabled="busy || !!pending || (!cancelling && (!fresh || !!riskError || stale))"
          @click="submit"
        >
          {{ busy ? '提交中…' : cancelling ? '确认撤销整组' : '确认设置' }}
        </button>
        <button class="text-btn" :disabled="busy" @click="dismiss">返回</button>
      </view>
    </Sheet>
    <Sheet v-if="rules" title="分档规则" @close="rules = false">
      <view class="stack small">
        <text
          >本仓可同时设置 2 至 5 档，合计不能超过设置时的可平数量。按比例均分时，按 0.0001
          步长向下取整，余下的整步依次分给前面的档位。</text
        >
        <text
          >触发价从近到远排列。按间距填价会以当前参考价为基准，依次加减一倍、两倍等间距，并按 0.01 USDT
          向外取整。可逐档修改触发价和执行方式。</text
        >
        <text
          >同档止盈与止损互斥。即使一侧触发后未成交，另一侧也随之结束。多档同时触发时按设置顺序执行，标记价触及强平线时优先结算。</text
        >
        <text
          >开启价差保护后，标记价和本站合约最新成交价的价差比例须在规则范围内。其他独立条件仍可触发，无法成交的余量按每档有效方式处理。</text
        >
        <text
          >开启换手接续时，先保留靠前档位在原仓的授权，转至新仓的部分沿用原触发价和费率。改动仅影响当前仓位。撤销整组包括接续仓位上的待触发条件。</text
        >
      </view>
    </Sheet>
  </view>
</template>

<script setup>
import { computed, ref, shallowRef, onScopeDispose, watch } from 'vue'
import Sheet from '../Sheet.vue'
import ExitPlanStatus from '../chart/ExitPlanStatus.vue'
import PriceMatchPicker from '../chart/PriceMatchPicker.vue'
import PreventionChoice from './PreventionChoice.vue'
import { useChartVisibility } from '../chart/navigation.js'
import { usePositionRisk } from '../../services/positionRisk.js'
import { useExitPages } from '../../services/exitPages.js'
import {
  token,
  profile,
  request,
  command,
  refresh,
  livePage,
  rememberCommand,
  forgetCommand,
  contactReceipt,
  platformApiOrigin
} from '../../services/platform.js'
import { readQuotaPage } from '../../utils/orderLimits.js'
import {
  exitExecutionLabel,
  exitLegs,
  exitSource,
  exitPolicies,
  aboveReference
} from '../../utils/positionExits.js'
import {
  allocation,
  batchId,
  buildLadder,
  includesLeg,
  ladderDraft,
  ladderModes,
  levelDraft,
  spreadPrices,
  totalSize,
  validLadderAck,
  pendingLink,
  ladderSlot,
  ladderTotals,
  validLevel
} from '../../utils/exitLadder.js'
import { percentLimit } from '../../utils/exitProtection.js'
import { feeRatesText } from '../../utils/tradeFees.js'
import { preventionNames } from '../../utils/selfTrade.js'
import { venueSymbols } from '../../utils/venueMarkets.js'

const props = defineProps({ owner: String, symbol: String, contract: String, group: String })
const { owner, symbol, contract } = props
const session = token.value,
  visible = useChartVisibility()
let alive = true
onScopeDispose(() => {
  alive = false
})
const current = () => alive && token.value === session && profile.value?.user?.id === owner
const slot = ladderSlot(platformApiOrigin, owner, symbol)
const pending = shallowRef(null),
  busy = ref(false),
  review = shallowRef(null),
  error = ref(''),
  message = ref(''),
  note = ref('')
const sources = { mark: '标记价', contract: '最新成交价' },
  kinds = { market: '保护市价', limit: '限价' }
const rules = ref(false),
  editing = ref(null),
  step = ref(''),
  draft = ref(null),
  quota = shallowRef(null)
const groupId = ref(props.group || '')
const scope = computed(() =>
  visible.value && current() && !groupId.value && batchId(contract) && venueSymbols.perp.includes(symbol)
    ? { owner, symbol: symbol + 'USDT' }
    : null
)
const revision = computed(
  () =>
    profile.value?.chartVersions?.find((v) => v.wallet === 'futures' && v.symbol === symbol)?.revision || '0'
)
const {
  snapshot: info,
  fresh,
  error: riskError,
  selectContract,
  retry
} = usePositionRisk(scope, revision, { token, request, refresh })
watch(
  scope,
  (s) => {
    if (s) selectContract(contract)
  },
  { immediate: true, flush: 'sync' }
)
const lot = computed(() => (info.value?.selected?.id === contract ? info.value.selected : null))
const armed = computed(() => info.value?.exitLadder?.levels || [])
const stale = computed(() => !!draft.value && info.value?.exitLadder?.version !== draft.value.version)
const reference = computed(
  () => (draft.value?.workingType === 'contract' ? info.value?.lastTrade : info.value?.mark)?.price
)
const total = computed(() => totalSize(draft.value?.levels))
const legs = computed(() => exitLegs.filter(([k]) => includesLeg(draft.value?.mode, k)))
const edited = computed(() => draft.value?.levels?.[editing.value])
const gap = computed(() =>
  info.value?.exitPriceProtection ? percentLimit(info.value.exitPriceProtection) : '—'
)
const cancelling = computed(() => review.value?.kind === 'cancel_position_exit')
const legCount = computed(() =>
  review.value?.levels?.reduce((a, l) => a + Number(!!l.takeProfit) + Number(!!l.stopLoss), 0)
)
function init() {
  if (lot.value && info.value?.exitLadder) draft.value = ladderDraft(info.value)
}
watch(info, () => {
  if (!draft.value) init()
  if (stale.value) {
    editing.value = null
    if (!busy.value && !cancelling.value) review.value = null
  }
})
function reload() {
  error.value = ''
  message.value = ''
  init()
  retry()
}
const path = computed(() =>
  visible.value && current() && batchId(groupId.value)
    ? '/positions/exits?strategy=fixed&ladder=' + encodeURIComponent(groupId.value)
    : ''
)
const {
  items,
  read,
  busy: reading,
  error: readError,
  trail,
  next,
  forward,
  back
} = useExitPages(path, {
  token,
  request,
  revision: () => revision.value,
  interval: 4800,
  validate: (r) =>
    r.owner === owner &&
    r.scope === 'mine' &&
    r.ladder === groupId.value &&
    r.items.every((x) => validLevel(x, owner, groupId.value) && x.symbol === symbol)
})
const totals = computed(() => ladderTotals(items.value))
const sliceLabel = computed(() => (next.value || trail.value.length ? '本页' : ''))
const sorted = computed(() => [...items.value].sort((a, b) => a.tier - b.tier || a.createdMs - b.createdMs))
function viewGroup(id) {
  groupId.value = id
  uni.pageScrollTo({ scrollTop: 0, duration: 0 })
}
function backToLot() {
  draft.value = null
  note.value = ''
  groupId.value = ''
  uni.pageScrollTo({ scrollTop: 0, duration: 0 })
}
function editLot(id) {
  if (contract === id) backToLot()
  else livePage('exitLadder', { order: id, symbol })
}
function changed() {
  read()
  refresh(false)
}
function split(percent) {
  try {
    const parts = allocation(lot.value.closeable, draft.value.levels.length, percent)
    draft.value.levels.forEach((l, i) => {
      l.quantity = parts[i]
    })
    message.value = ''
  } catch (e) {
    message.value = e.message
  }
}
function resize(n) {
  if (draft.value.levels.length === n) return
  const parts = draft.value.levels.slice(0, n)
  while (parts.length < n) parts.push(levelDraft(lot.value))
  draft.value.levels = parts
  split(100)
}
function fill() {
  try {
    const prices = spreadPrices(draft.value, reference.value, lot.value.side, step.value)
    prices.forEach((r, i) =>
      Object.entries(r).forEach(([k, price]) => {
        draft.value.levels[i][k].trigger = price
      })
    )
    message.value = ''
  } catch (e) {
    message.value = e.message
  }
}
const execution = (l) =>
  l.execution === 'limit' && !l.price && !l.priceMatch ? '待填限价' : exitExecutionLabel(l)
function dismiss() {
  if (!busy.value) {
    review.value = null
    message.value = ''
  }
}
function cancelAll() {
  if (!busy.value && !pending.value) {
    message.value = ''
    review.value = { kind: 'cancel_position_exit', id: groupId.value, scope: 'ladder' }
  }
}
const build = () => buildLadder(draft.value, info.value, owner, symbol, quota.value)
async function preview() {
  if (busy.value || pending.value || !current() || stale.value) return
  message.value = ''
  error.value = ''
  busy.value = true
  try {
    const r = await request('/orders/limits?wallet=futures&symbol=' + encodeURIComponent(symbol))
    if (!current() || !visible.value) return
    quota.value = readQuotaPage(r, owner, 'futures', symbol)
    review.value = build()
  } catch (e) {
    if (current()) message.value = e.message
  } finally {
    busy.value = false
  }
}
function stored() {
  const p = uni.getStorageSync(slot)
  if (!p) return null
  if (!pendingLink(p, owner, symbol)) throw Error('本机申请记录异常，请先核对条件记录')
  return p
}
function release(p) {
  if (uni.getStorageSync(slot)?.nonce === p.nonce) uni.removeStorageSync(slot)
  forgetCommand(p.key, p.nonce)
  pending.value = null
}
async function posted(p, r) {
  if (!current()) return
  if (!validLadderAck(r, owner, p.body)) throw Error('请核对原分档申请及回执')
  release(p)
  review.value = null
  draft.value = null
  note.value =
    r.state === 'cancelled'
      ? '已撤销 ' + r.cancelled + ' 条待触发条件'
      : '已设置 ' + r.exitLevels.length + ' 档 · 合计 ' + r.quantity + ' ' + symbol
  if (groupId.value === r.id) read()
  else viewGroup(r.id)
  await refresh().catch(() => {})
}
async function submit() {
  if (busy.value || !current() || !visible.value || !review.value || pending.value) return
  busy.value = true
  error.value = ''
  message.value = ''
  let p,
    sent = false
  try {
    const body = review.value
    if (
      !cancelling.value &&
      (!fresh.value || riskError.value || JSON.stringify(build()) !== JSON.stringify(body))
    )
      throw Error('行情或条件已变化，请重新核对')
    const old = stored()
    if (old) {
      pending.value = old
      review.value = null
      return
    }
    p = { owner, body, ...rememberCommand(body) }
    uni.setStorageSync(slot, p)
    if (stored()?.nonce !== p.nonce) throw Error('未能保存本机申请，请重新提交')
    sent = true
    await posted(p, await command(body, p.nonce))
  } catch (e) {
    if (!current()) return
    if (p && sent && (!e.status || e.commandNonce || e.status >= 500 || [401, 408, 409].includes(e.status)))
      pending.value = p
    else if (p) release(p)
    review.value = null
    error.value = e.message
    retry()
    uni.pageScrollTo({ scrollTop: 0, duration: 0 })
  } finally {
    busy.value = false
  }
}
async function resolve() {
  if (!current() || busy.value || !pending.value) return
  busy.value = true
  error.value = ''
  try {
    const p = pending.value
    const r = await request('/positions/exits/resolve', 'POST', p.body, p.nonce)
    if (!current()) return
    if (r?.owner !== owner || r.operation !== p.nonce) throw Error('请核对登录账户与操作编号')
    if (r.status === 'posted') await posted(p, r.item)
    else if (r.status === 'abandoned' && r.item === null) {
      release(p)
      note.value = '原申请未入账，已终止。请重新核对。'
      retry()
    } else throw Error('申请状态未知，请刷新后重试')
  } catch (e) {
    if (current()) error.value = e.message
  } finally {
    busy.value = false
  }
}
watch(
  visible,
  (v) => {
    if (!v || !current()) return
    try {
      pending.value = stored()
    } catch (e) {
      error.value = e.message
    }
    if (!batchId(groupId.value || contract) || !venueSymbols.perp.includes(symbol))
      error.value = '请从当前仓位或条件记录进入分档保护'
  },
  { immediate: true }
)
</script>

<style scoped>
.ladder {
  color: #1e2329;
  font-size: 13px;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.stack {
  display: flex;
  flex-direction: column;
  gap: 12px;
  min-width: 0;
}
.ladder.stack {
  gap: 9px;
}
.ladder .panel {
  border-radius: 9px;
  padding: 13px 11px;
}
.line,
.inline,
.plain,
.fill-row,
.inputbox {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
}
.line {
  justify-content: space-between;
  flex-wrap: wrap;
}
.inline {
  flex-wrap: wrap;
  gap: 5px;
}
.line > * {
  min-width: 0;
}
.plain,
.pick {
  margin: 0;
  padding: 0;
  border: 0;
  background: transparent;
  color: inherit;
  font-size: inherit;
  line-height: 1.5;
  border-radius: 5px;
}
.plain:after,
.pick:after {
  border: 0;
}
.chip {
  margin: 0;
  padding: 6px 9px;
  font-size: 12px;
  border-radius: 5px;
  line-height: 1.4;
}
.active,
.current {
  background: #fff6d7;
  color: #805200;
}
.direction {
  font-size: 11px;
  font-weight: 600;
  padding: 3px 6px;
  border-radius: 4px;
}
.direction.buy {
  background: #e5f7ef;
  color: #06784e;
}
.direction.sell {
  background: #fce9ed;
  color: #c82e4b;
}
.numbers {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 7px;
}
.numbers > view {
  display: flex;
  flex-direction: column;
  gap: 5px;
  font-size: 14px;
  font-weight: 600;
}
.numbers > view > text:first-child,
.labels,
.numbers > view > uni-text:first-child {
  color: #707986;
  font-size: 11px;
  font-weight: 400;
}
.numbers > view:nth-child(2) {
  text-align: center;
}
.numbers > view:last-child {
  text-align: right;
}
.current {
  padding: 9px 10px;
  font-size: 12px;
  width: 100%;
}
.choices {
  display: flex;
  gap: 3px;
  background: #f4f5f7;
  padding: 3px;
  border-radius: 6px;
}
.pick {
  flex: 1;
  text-align: center;
  justify-content: center;
  align-items: center;
  display: flex;
  padding: 7px 2px;
  white-space: nowrap;
  font-size: 12px;
  color: #646f7d;
}
.pick.on {
  background: white;
  color: #161c23;
  box-shadow: 0 1px 4px #14263412;
  font-weight: 600;
}
.shares {
  gap: 5px;
  padding: 0;
  background: transparent;
}
.shares .pick {
  font-size: 11px;
  background: #f5f6f8;
}
.grid {
  display: grid;
  grid-auto-columns: minmax(0, 1fr);
  grid-auto-flow: column;
  grid-template-columns: 16px;
  gap: 6px;
  align-items: center;
}
.labels {
  text-align: center;
}
.inputbox,
.tier-input input,
.execution input {
  border-radius: 5px;
  background: #f4f5f7;
  font-size: 13px;
  height: 37px;
  min-width: 0;
}
.inputbox {
  padding: 0 10px;
  flex: 1;
}
.interval-field input {
  min-width: 38px;
  text-align: right;
}
.inputbox input {
  font-size: 13px;
  flex: 1;
  min-width: 0;
}
.tier-input input {
  text-align: center;
  padding: 0 3px;
  width: 100%;
  box-sizing: border-box;
}
.tier-input {
  border-bottom: 1px solid #edf0f3;
  padding-bottom: 6px;
}
.tier-edit {
  width: 100%;
  justify-content: flex-end;
  color: #616c79;
  font-size: 11px;
  gap: 10px;
  padding: 7px 0 2px;
  text-align: right;
}
.chev {
  font-size: 17px;
}
.index {
  color: #788391;
  font-size: 12px;
  text-align: center;
}
.setting {
  width: 100%;
  font-size: 12px;
  line-height: 2;
}
.toggle {
  color: #6d7684;
  padding: 1px 9px;
  border-radius: 5px;
  background: #f1f3f6;
  font-size: 11px;
}
.enabled {
  background: #fff1bc;
  color: #714a00;
}
.detail {
  background: #f6f7f9;
  padding: 10px;
  border-radius: 6px;
  gap: 7px;
}
.tier-record {
  border-top: 1px solid #eceef1;
  padding-top: 10px;
}
.id {
  word-break: break-all;
}
.group-actions > .chip {
  flex: 1;
}
@media (max-width: 360px) {
  .ladder .panel {
    padding: 12px 9px;
  }
  .chip {
    padding: 6px 7px;
  }
  .grid {
    gap: 4px;
  }
  .tier-input input {
    font-size: 12px;
  }
  .fill-prices {
    font-size: 11px;
  }
}
</style>
