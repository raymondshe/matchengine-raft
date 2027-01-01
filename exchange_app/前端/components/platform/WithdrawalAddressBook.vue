<template>
  <view class="stack withdrawal-book">
    <view v-if="policy && !picking" class="panel pad">
      <view class="section-head"
        ><text class="h3">提币白名单</text><button class="chip" @click="configure">设置白名单</button></view
      >
      <text class="block small">{{
        policy.enabled ? '仅能提到已加入白名单的地址' : '可提到此网络支持的外部地址'
      }}</text>
      <text v-if="policy.enabled" class="tiny muted block"
        >已加入 {{ count }} / 200 · {{ delayName(policy.lockHours) }}</text
      >
      <text v-if="policy.holdUntil > now" class="small warning-text block"
        >关闭白名单后的提币保护至 {{ when(policy.holdUntil) }}</text
      >
    </view>
    <view class="panel pad">
      <view class="section-head"
        ><text class="h3">{{ picking ? '选择收款地址' : '提币地址簿' }}</text>
        <button v-if="!picking && policy" class="chip" @click="edit()">新增地址</button>
      </view>
      <text v-if="picking" class="small muted block"
        >{{ payoutNetwork[network] }} · {{ asset }}{{ policy?.enabled ? ' · 仅限白名单' : '' }}</text
      >
      <view class="book-search"
        ><view class="field"
          ><input v-model="search" placeholder="搜索备注或完整地址" @confirm="applySearch" /></view
        ><button class="chip" @click="applySearch">搜索</button></view
      >
      <text v-if="loading" class="small muted">正在读取地址簿…</text>
      <text v-else-if="!rows.length && policy" class="small muted">没有符合条件的地址</text>
      <view v-for="r in rows" :key="r.id" class="book-entry">
        <view class="section-head"
          ><text class="strong">{{ r.label }}</text
          ><text v-if="r.listed" class="tiny muted">白名单</text></view
        >
        <text class="small block">{{ payoutNetwork[r.network] }} · {{ scopeLabel(r.asset) }}</text>
        <text class="book-address" selectable>{{ r.address }}</text>
        <text v-if="usableAt(r, policy) > now" class="small warning-text block"
          >可提币时间 {{ when(usableAt(r, policy)) }}</text
        >
        <view class="book-actions">
          <button
            v-if="picking"
            class="chip use-book-entry"
            :disabled="(policy.enabled && (!r.listed || usableAt(r, policy) > now)) || policy.holdUntil > now"
            @click="emit('pick', r)"
          >
            使用此地址
          </button>
          <template v-else
            ><button class="chip" @click="edit(r)">编辑</button
            ><button class="text-btn" @click="remove(r)">移除</button></template
          >
        </view>
      </view>
      <button v-if="next" class="text-btn" :disabled="loading" @click="load(true)">更多地址</button>
      <button class="text-btn" :disabled="loading" @click="load(false)">刷新地址簿</button>
    </view>
    <view v-if="!picking && policy" class="panel pad">
      <view class="section-head"
        ><text class="h3">地址安全记录</text
        ><button class="chip" @click="history(false)">查看变更</button></view
      >
      <text v-if="historyRead && !events.length" class="small muted">暂无地址变更</text>
      <view v-for="r in events" :key="r.operation" class="book-entry">
        <text class="strong">{{ addressActions[r.action] }} · 第 {{ r.policy.revision }} 版</text>
        <text class="small block"
          >{{ when(r.at) }} · {{ r.entry?.label || (r.policy.enabled ? '已开启' : '已关闭') }}</text
        >
        <text v-if="r.entry" class="book-address" selectable>{{ r.entry.address }}</text>
        <text class="tiny muted block" selectable>操作编号 {{ r.operation }}</text>
      </view>
      <button v-if="past" class="text-btn" @click="history(true)">更早变更</button>
    </view>
    <text v-if="message && !stage" class="small block" role="status">{{ message }}</text>
    <Sheet v-if="stage === 'form'" :title="addressActions[action]" @close="close">
      <template v-if="action === 'settings'">
        <view class="list-row"
          ><text>仅允许白名单提币</text
          ><switch class="book-enable" aria-label="仅允许白名单提币" :checked="draft.enabled" @change="draft.enabled = $event.detail.value"
        /></view>
        <text v-if="draft.enabled && count===0" class="small warning-text block">白名单目前为空，开启后需先加入收款地址才能提币。</text>
        <template v-if="draft.enabled">
          <text class="label">新地址锁定时长</text
          ><view class="book-actions">
            <button
              v-for="h in lockChoices"
              :key="h"
              :class="['chip', { on: draft.lockHours === h }]"
              @click="draft.lockHours = h"
            >
              {{ h ? h + ' 小时' : '不锁定' }}
            </button>
          </view>
        </template>
        <text v-if="!draft.enabled && policy.lockHours" class="warning-text small"
          >关闭后将暂停所有链上提币 {{ policy.lockHours }} 小时。</text
        >
      </template>
      <template v-else>
        <text class="label">网络</text
        ><view class="book-actions"
          ><button
            v-for="n in networks"
            :key="n"
            :class="['chip', { on: draft.network === n }]"
            @click="chooseNetwork(n)"
          >
            {{ payoutNetwork[n] }}
          </button></view
        >
        <text class="label">适用币种</text
        ><view class="book-actions"
          ><button
            v-for="a in coinChoices"
            :key="a"
            :class="['chip', { on: draft.asset === a }]"
            @click="draft.asset = a"
          >
            {{ scopeLabel(a) }}
          </button></view
        >
        <view class="form-row"
          ><text class="label">地址备注</text
          ><view class="field"
            ><input v-model="draft.label" class="book-label" maxlength="40" placeholder="例如冷钱包" /></view
        ></view>
        <view class="form-row"
          ><text class="label">完整收款地址</text
          ><view class="field"
            ><input
              v-model="draft.address"
              class="book-destination"
              maxlength="90"
              placeholder="输入所选网络的外部地址" /></view
        ></view>
        <view class="list-row"
          ><text>加入提币白名单</text
          ><switch class="book-list-entry" aria-label="加入提币白名单" :checked="draft.listed" @change="draft.listed = $event.detail.value"
        /></view>
      </template>
      <text v-if="message" class="down small block" role="alert">{{ message }}</text>
      <button class="btn primary wide" @click="review">核对变更</button>
    </Sheet>
    <Sheet v-if="stage === 'verify' && pending" title="确认提币地址变更" @close="close">
      <text class="h3">{{ addressActions[pending.terms.action] }}</text>
      <template v-if="pending.terms.action === 'settings'">
        <view class="list-row"
          ><text>白名单</text
          ><text
            >{{ originalPolicy.enabled ? '开启' : '关闭' }} →
            {{ pending.terms.enabled ? '开启' : '关闭' }}</text
          ></view
        >
        <text class="small block"
          >新地址锁定 {{ originalPolicy.lockHours }} → {{ pending.terms.lockHours }} 小时</text
        >
        <text v-if="!pending.terms.enabled && originalPolicy.lockHours" class="warning-text small"
          >确认后所有链上提币将暂停 {{ originalPolicy.lockHours }} 小时。</text
        >
      </template>
      <view v-for="x in shownEntries" :key="x.title" class="book-entry">
        <text class="strong">{{ x.title }} · {{ x.entry.label }}</text>
        <text class="small block"
          >{{ payoutNetwork[x.entry.network] }} · {{ scopeLabel(x.entry.asset) }} ·
          {{ x.entry.listed ? '加入白名单' : '普通地址' }}</text
        >
        <text class="book-address" selectable>{{ x.entry.address }}</text>
      </view>
      <text v-if="pending.terms.action === 'remove' || pending.terms.action === 'edit'" class="small muted block">
        待审核提币会重新核对收款地址。已签发指令的提币仍按链上结果结算。
      </text>
      <text class="tiny muted block" selectable>原操作编号 {{ pending.nonce }}</text>
      <button class="chip book-mail" :disabled="busy || resend > now" @click="send">
        {{ resend > now ? resend - now + ' 秒后可重发' : '发送变更验证码' }}
      </button>
      <text v-if="recipient" class="small muted block">已发送至 {{ recipient }}</text>
      <view class="field"
        ><input
          v-model="code"
          class="book-code"
          type="text" inputmode="numeric" autocomplete="one-time-code"
          maxlength="8"
          placeholder="输入 8 位邮箱验证码"
      /></view>
      <view v-if="factorNeeded" class="field">
        <input v-model="factorCode" class="book-factor" type="text" inputmode="numeric" autocomplete="one-time-code" maxlength="6" placeholder="输入 6 位验证器动态码" />
      </view>
      <text v-if="message" class="down small block" role="alert">{{ message }}</text>
      <button
        class="btn primary wide"
        :disabled="busy || !challenge || code.length !== 8 || expires <= now || (factorNeeded && !validAuthenticatorCode(factorCode))"
        @click="submit"
      >
        确认本次变更
      </button>
      <button class="text-btn" :disabled="busy" @click="lookup">核对原变更回执</button>
    </Sheet>
  </view>
</template>
<script setup>
import { validAuthenticatorCode } from '../../../shared/security/authenticator.js'
import { computed, ref, watch, onScopeDispose } from 'vue'
import Sheet from '../Sheet.vue'
import { request, token, rememberCommand, forgetCommand, when } from '../../services/platform.js'
import { payoutNetwork } from '../../utils/withdrawal.js'
import {
  addressActions,
  bookTerms,
  lockChoices,
  matchesBookReceipt,
  scopeLabel,
  usableAt,
  validBookPolicy
} from '../../utils/withdrawalBook.js'
const p = defineProps({ owner: String, network: String, asset: String, picking: Boolean })
const emit = defineEmits(['pick'])
const policy = ref(null),
  rows = ref([]),
  count = ref(0),
  next = ref(null),
  events = ref([]),
  past = ref(null),
  historyRead = ref(false),
  options = ref([]),
  regtest = ref(false)
const search = ref(''),
  applied = ref(''),
  loading = ref(false),
  busy = ref(false),
  message = ref(''),
  stage = ref(''),
  action = ref(''),
  draft = ref({}),
  old = ref(null),
  originalPolicy = ref(null),
  pending = ref(null),
  challenge = ref(''),
  code = ref(''),
  factorCode = ref(''),
  factorNeeded = ref(false),
  expires = ref(0),
  resend = ref(0),
  recipient = ref(''),
  now = ref(Math.floor(Date.now() / 1000))
let instance = 0,
  reads = 0,
  historyReads = 0,
  timer,
  offset = 0
const networks = computed(() => [...new Set(options.value.map((r) => r.network))])
const coinChoices = computed(() => [
  ...options.value.filter((r) => r.network === draft.value.network).map((r) => r.asset),
  '*'
])
const shownEntries = computed(() => [
  ...(old.value ? [{ title: '原地址', entry: old.value }] : []),
  ...(pending.value?.terms.entry ? [{ title: '确认地址', entry: pending.value.terms.entry }] : [])
])
const delayName = (h) => (h ? '新地址锁定 ' + h + ' 小时' : '新地址不锁定')
function clock(t) {
  if (Number.isSafeInteger(t)) {
    offset = t * 1000 - Date.now()
    now.value = t
  }
}
function reset() {
  stage.value = ''
  pending.value = null
  old.value = null
  code.value = ''
  factorCode.value = ''
  factorNeeded.value = false
  challenge.value = ''
  resend.value = 0
  expires.value = 0
  recipient.value = ''
  message.value = ''
}
function close() {
  if (!busy.value) reset()
}
async function load(more = false) {
  const seq = ++reads,
    scope = instance,
    prior = policy.value?.revision
  loading.value = true
  try {
    const f = {}
    if (more && next.value) f.before = next.value
    if (applied.value) f.search = applied.value
    if (p.picking) {
      f.network = p.network
      f.asset = p.asset
      f.pick = true
    }
    const query = Object.entries(f)
      .map(([k, v]) => k + '=' + encodeURIComponent(v))
      .join('&')
    const r = await request('/withdrawals/address-book?' + query)
    if (seq !== reads || scope !== instance) return
    if (r.owner !== p.owner || !validBookPolicy(r.policy) || !Array.isArray(r.items))
      throw Error('地址簿回报与当前账户不符')
    if (more && prior !== r.policy.revision) {
      await load(false)
      return
    }
    clock(r.serverNow)
    policy.value = r.policy
    count.value = r.listedCount
    options.value = r.options
    regtest.value = r.environment === 'btc-regtest'
    const items = p.picking && r.policy.enabled ? r.items.filter((e) => e.listed) : r.items
    rows.value = more ? [...rows.value, ...items] : items
    next.value = r.next
  } catch (e) {
    if (seq === reads && scope === instance) message.value = e.message
  } finally {
    if (seq === reads && scope === instance) loading.value = false
  }
}
function applySearch() {
  applied.value = search.value.trim()
  load(false)
}
async function history(more) {
  const v = ++historyReads,
    scope = instance
  try {
    const r = await request(
      '/withdrawals/address-book/history' + (more && past.value ? '?before=' + past.value : '')
    )
    if (v !== historyReads || scope !== instance || p.owner !== r.owner) return
    events.value = more ? [...events.value, ...r.items] : r.items
    past.value = r.next
    historyRead.value = true
  } catch (e) {
    if (v === historyReads && scope === instance) message.value = e.message
  }
}
function open(a, item) {
  reset()
  action.value = a
  old.value = item ? { ...item } : null
  originalPolicy.value = { ...policy.value }
  stage.value = 'form'
}
function configure() {
  open('settings')
  draft.value = { enabled: policy.value.enabled, lockHours: policy.value.lockHours }
}
function edit(item) {
  open(item ? 'edit' : 'add', item)
  draft.value = item ? { ...item } : { network: 'ERC20', asset: 'USDT', label: '', address: '', listed: true }
}
function chooseNetwork(n) {
  if (draft.value.network === n) return
  draft.value.network = n
  draft.value.asset = options.value.find((r) => r.network === n)?.asset
  draft.value.address = ''
}
function remove(item) {
  open('remove', item)
  draft.value = { ...item }
  review()
}
function review() {
  try {
    const terms = bookTerms(originalPolicy.value.revision, action.value, draft.value, regtest.value)
    if (
      action.value === 'settings' &&
      terms.enabled === originalPolicy.value.enabled &&
      terms.lockHours === originalPolicy.value.lockHours
    )
      throw Error('白名单设置没有变化')
    pending.value = { ...rememberCommand({ kind: 'withdrawal_address', terms }), terms }
    stage.value = 'verify'
    message.value = ''
  } catch (e) {
    message.value = e.message
  }
}
async function act(fn) {
  if (busy.value || !pending.value) return
  const v = instance,
    op = pending.value
  busy.value = true
  message.value = ''
  try {
    await fn(op, () => v === instance && pending.value === op)
  } catch (e) {
    if (v === instance && pending.value === op) {
      if (e.status === 428 && challenge.value) factorNeeded.value = true
      message.value = e.message
    }
  } finally {
    if (v === instance) busy.value = false
  }
}
async function accepted(r, op) {
  if (!matchesBookReceipt(r, p.owner, op.nonce, op.terms)) throw Error('变更回执与原操作不一致，请核对记录')
  forgetCommand(op.key, op.nonce)
  reset()
  message.value = '已保存第 ' + r.policy.revision + ' 版地址簿'
  await Promise.all([load(false), history(false)])
}
function send() {
  return act(async (op, current) => {
    const r = await request('/withdrawals/address-book/challenge', 'POST', op.terms, op.nonce)
    if (!current()) return
    if (r.item) {
      await accepted(r.item, op)
      return
    }
    if (!r.challenge || !Number.isSafeInteger(r.expires) || !Number.isSafeInteger(r.resendAt))
      throw Error('请重新获取本次地址变更邮件')
    clock(r.serverNow)
    challenge.value = r.challenge
    factorNeeded.value = r.authenticatorRequired === true
    factorCode.value = ''
    expires.value = r.expires
    resend.value = r.resendAt
    recipient.value = r.email
  })
}
function submit() {
  return act(async (op, current) => {
    const r = await request(
      '/withdrawals/address-book/confirm',
      'POST',
      { terms: op.terms, challenge: challenge.value, code: String(code.value),
        ...(factorNeeded.value ? { authenticatorCode: factorCode.value } : {}) },
      op.nonce
    )
    if (current()) await accepted(r, op)
  })
}
function lookup() {
  return act(async (op, current) => {
    const r = await request('/withdrawals/address-book/receipt', 'POST', op.terms, op.nonce)
    if (!current()) return
    if (r.owner !== p.owner || r.operation !== op.nonce) throw Error('原操作编号不匹配')
    if (r.item) await accepted(r.item, op)
    else message.value = '目前尚无已完成的原变更'
  })
}
watch(
  [() => p.owner, token, () => p.network, () => p.asset],
  () => {
    instance++
    reads++
    historyReads++
    reset()
    rows.value = []
    next.value = null
    policy.value = null
    events.value = []
    past.value = null
    historyRead.value = false
    busy.value = false
    loading.value = false
    search.value = ''
    applied.value = ''
    clearInterval(timer)
    if (!p.owner || !token.value) return
    load(false)
    timer = setInterval(() => {
      now.value = Math.floor((Date.now() + offset) / 1000)
    }, 1000)
  },
  { immediate: true }
)
onScopeDispose(() => {
  instance++
  reads++
  historyReads++
  clearInterval(timer)
})
</script>
<style scoped>
.withdrawal-book {
  gap: 12px;
}
.book-entry {
  padding: 12px 0;
  border-bottom: 1px solid var(--line);
  overflow-wrap: anywhere;
}
.book-address {
  display: block;
  word-break: break-all;
  font-family: monospace;
  font-size: 13px;
  line-height: 1.6;
}
.book-actions,
.book-search {
  display: flex;
  gap: 8px;
  align-items: center;
  flex-wrap: wrap;
  margin: 8px 0;
}
.book-search .field {
  flex: 1;
  min-width: 0;
}
.book-search input {
  min-width: 0;
  width: 100%;
}
</style>
