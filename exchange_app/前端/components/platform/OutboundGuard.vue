<template>
  <view class="guard stack">
    <view v-if="pending" class="panel pad pile resume" role="status">
      <text class="h3">上一次变更待核对</text>
      <text class="small muted">查询原回执。若变更尚未提交，服务器会关闭原请求，防止迟到的确认生效。</text>
      <button class="btn outline resume-btn" :disabled="busy" @click="recover">核对上次变更</button>
    </view>
    <view v-if="!review && (error || notice)" class="panel pad pile" role="status">
      <text :class="error ? 'warning-text' : 'strong'">{{ error || notice }}</text>
      <button v-if="error" class="text-btn" @click="reload">重新读取</button>
    </view>
    <template v-if="summary">
      <view class="panel pad pile lock-box">
        <view class="line">
          <view class="row gap8"
            ><view class="shield"><Icon name="shield" :size="20" /></view>
            <view
              ><text class="strong block">{{ locked ? '已锁定全部转出' : '全币种锁定' }}</text>
              <text class="small muted">{{
                locked ? '北京 ' + time(summary.lockedUntil) + ' 自动解除' : '可选 1 至 7 天'
              }}</text></view
            >
          </view>
          <button v-if="!locked" class="chip lock-open" :disabled="!ready" @click="edit('lock')">
            锁定转出
          </button>
          <Icon v-else name="clock" :size="18" />
        </view>
        <text class="small muted"
          >覆盖提币及手续费、站内付款和新建 C2C
          卖单。已托管订单可继续履约，已发往链上的交易可能完成。收款和本人划转不受此设置影响。</text
        >
      </view>
      <view class="panel pad pile quota-box">
        <view class="line"
          ><text class="h3">24 小时转出限额</text
          ><button class="text-btn read-limit" :disabled="loading || busy" @click="reload">刷新</button></view
        >
        <view class="coin-list">
          <button
            v-for="a in coins"
            :key="a"
            :class="['chip', 'asset-' + a, { on: asset === a }]"
            :disabled="busy"
            @click="choose(a)"
          >
            {{ a }}
          </button>
        </view>
        <view class="line">
          <view
            ><text class="small muted block"
              >{{ locked ? '锁定期间可转出' : '剩余个人额度' }} · {{ asset }}</text
            >
            <text class="quota-value">{{ locked ? '0' : (selected.remaining ?? '未设限额') }}</text></view
          >
          <Coin :size="30" :code="asset" />
        </view>
        <view v-if="selected.limit !== null" class="track"
          ><view :style="{ width: usageRate(selected) + '%' }"
        /></view>
        <view class="numbers">
          <view
            ><text class="small muted block">个人限额</text
            ><text class="strong">{{ value(selected.limit) }}</text></view
          >
          <view
            ><text class="small muted block">已转出</text
            ><text class="strong">{{ selected.settled }}</text></view
          >
          <view
            ><text class="small muted block">待结算</text
            ><text class="strong">{{ selected.held }}</text></view
          >
        </view>
        <text v-if="selected.nextExpiry" class="small muted"
          >最早一笔将于北京 {{ time(selected.nextExpiry) }} 移出统计</text
        >
        <text v-if="selected.limit === '0'" class="small warning-text"
          >个人限额为 0，暂停此币种的新转出。</text
        >
        <view v-if="selected.pending" class="pending-change pile">
          <text class="strong">{{
            selected.pending.limit === null
              ? '将取消个人限额'
              : '将调高至 ' + selected.pending.limit + ' ' + asset
          }}</text>
          <text class="small">北京 {{ time(selected.pending.starts) }} 生效。当前限额继续有效。</text>
          <button class="text-btn cancel-open" :disabled="!ready" @click="edit('cancel')">撤回变更</button>
        </view>
        <view v-else class="line adjustable">
          <button class="btn primary limit-open" :disabled="!ready" @click="edit('limit')">
            {{ selected.limit === null ? '设置个人限额' : '修改限额' }}
          </button>
          <button
            v-if="selected.limit !== null"
            class="btn outline remove-open"
            :disabled="!ready"
            @click="edit('remove')"
          >
            取消限额
          </button>
        </view>
        <view class="line">
          <text class="small muted">额度不代表可用余额</text>
          <button class="text-btn rules-toggle" @click="more = !more">
            {{ more ? '收起说明' : '如何计算额度' }}
          </button>
        </view>
        <view v-if="more" class="small muted pile">
          <text>按币种滚动统计，同一币种的所有网络共用额度。每笔已转出金额计入 24 小时，不在零点重置。</text>
          <text
            >提币确认和 C2C 托管先占用额度。结算后改为已转出，取消或退款后释放。C2C
            卖出广告按剩余额度展示。</text
          >
          <text
            >首次设置和调低立即生效。调高或取消限额需等待 24
            小时。全币种锁定优先，锁定期间已安排的变更仍按时生效。此处不能解除白名单、冻结或换机保护。</text
          >
        </view>
      </view>
      <view class="panel pad">
        <view class="tabs"
          ><button
            v-for="(label, k) in { usage: '用量明细', rules: '变更记录' }"
            :key="k"
            :class="['tab', 'tab-' + k, { on: view === k }]"
            @click="switchTab(k)"
          >
            {{ label }}
          </button></view
        >
        <view class="line small muted context"
          ><text>{{
            view === 'usage' ? asset + ' · 北京时间' : pin ? '指定变更' : '全部币种 · 北京时间'
          }}</text>
          <button v-if="pin" class="text-btn show-all" @click="pin = ''">查看全部</button
          ><text v-else>第 {{ trail.length + 1 }} 页</text></view
        >
        <view v-if="readError" class="line"
          ><text class="warning-text small">{{ readError }}</text
          ><button class="text-btn" @click="read">重试</button></view
        >
        <text v-else-if="!items.length" class="small muted block no-entries">{{
          reading ? '正在读取' : view === 'usage' ? '暂无此币种的转出记录' : '尚未修改转出保护'
        }}</text>
        <view v-for="r in items" :key="view + r.seq" class="entry pile">
          <template v-if="view === 'usage'">
            <view class="line"
              ><text class="strong">{{ kindLabel[r.kind] }}</text
              ><text class="strong numeric">{{ r.quantity }} {{ r.asset }}</text></view
            >
            <view class="line small muted"
              ><text>{{ time(r.at) }}</text
              ><text :class="r.active ? 'counted' : ''"
                >{{ phaseLabel[r.phase] }} · {{ r.active ? '计入中' : '未计入' }}</text
              ></view
            >
            <view class="line small"
              ><button class="text-btn open-ref" @click="detail(r)">查看业务记录 ›</button
              ><button class="text-btn muted" @click="copy(r.id)">复制单号</button></view
            >
          </template>
          <template v-else>
            <view class="line"
              ><text class="strong">{{ coinLabel(r.asset) }} · {{ title(r) }}</text
              ><text class="muted small">第 {{ r.revision }} 次</text></view
            >
            <view v-if="r.action === 'limit'" class="limit-pair numeric"
              >{{ value(r.prior) }} → {{ value(r.amount) }} {{ r.asset }}</view
            >
            <text v-else-if="r.action === 'cancel'">保留 {{ r.amount }} {{ r.asset }} 限额</text>
            <view class="small muted"
              ><text class="block"
                >确认于 {{ time(r.created) }} · 邮箱{{ r.authenticator ? '与验证器' : '' }}</text
              >
              <text v-if="r.ends" class="block">锁定至 {{ time(r.ends) }}</text>
              <text v-else-if="r.starts > r.created" class="block">原定生效 {{ time(r.starts) }}</text></view
            >
            <view class="line"
              ><button class="text-btn guard-support" @click="contactReceipt({ type: 'outbound', id: r.id })">
                咨询此变更
              </button>
              <button class="text-btn muted" @click="copy(r.id)">复制编号</button></view
            >
          </template>
        </view>
        <view v-if="trail.length || next" class="line pager"
          ><button class="chip" :disabled="!trail.length || reading" @click="back">上一页</button
          ><button class="chip" :disabled="!next || reading" @click="forward">下一页</button></view
        >
      </view>
    </template>
    <text v-else-if="!error" class="small muted">正在读取转出保护</text>
    <Sheet v-if="review" :title="headings[review]" @close="close">
      <view class="pile edit-form">
        <template v-if="review === 'lock'">
          <text class="label">锁定所有币种 · 天数</text>
          <view class="days"
            ><button
              v-for="d in [1, 2, 3, 4, 5, 6, 7]"
              :key="d"
              :disabled="busy || !!challenge"
              :class="['chip', 'day-' + d, { on: days === d }]"
              @click="days = d"
            >
              {{ d }}
            </button></view
          >
          <text class="small"
            >暂停提币审核、站内付款与新增 C2C
            卖单。已托管的订单仍可履约，已广播的提币可能到账。到期自动解除。</text
          >
        </template>
        <template v-else>
          <view class="line"
            ><text class="muted">当前限额 · {{ asset }}</text
            ><text class="strong">{{ value(selected.limit) }}</text></view
          >
          <template v-if="review === 'limit'">
            <view class="field"
              ><input
                v-model="amount"
                class="limit-input"
                type="digit"
                maxlength="19"
                :disabled="busy || !!challenge"
                placeholder="输入 24 小时限额"
              /><text class="strong">{{ asset }}</text></view
            >
            <text class="small muted">最多 8 位小数，设为 0 将暂停该币种的新转出。</text>
            <text v-if="amount && !draft" class="small warning-text">{{
              normalize(amount) === selected.limit ? '与当前限额相同' : '请输入 0 到 10 亿之间的有效金额'
            }}</text>
          </template>
          <text v-else-if="review === 'cancel'" class="small"
            >放弃 {{ time(selected.pending?.starts) }} 待生效的{{
              selected.pending?.limit === null ? '限额取消申请' : '调高申请'
            }}，保留当前限额。</text
          >
          <text v-else class="small">生效后，该币种不再受个人额度约束，其他安全措施仍有效。</text>
        </template>
        <text v-if="draft" class="effect strong">{{ effective(draft, selected.limit) }}</text>
        <text v-if="challenge" class="small guard-description">{{ challenge.description }}</text>
        <view class="field"
          ><input
            class="guard-mail"
            v-model="code"
            type="number"
            maxlength="8"
            autocomplete="one-time-code"
            :disabled="busy || !challenge"
            placeholder="8 位邮箱验证码"
          /><button class="text-btn send-guard" :disabled="busy || !draft || resend > 0" @click="send">
            {{ resend > 0 ? resend + ' 秒' : challenge ? '重新发送' : '发送验证码' }}
          </button></view
        >
        <text v-if="challenge" class="small muted delivery">{{ delivery }}</text>
        <view class="field" v-if="challenge?.authenticatorRequired"
          ><input
            v-model="otp"
            type="number"
            maxlength="6"
            :disabled="busy"
            class="guard-otp"
            placeholder="验证器 6 位动态码"
        /></view>
        <text v-if="error" role="alert" class="small warning-text">{{ error }}</text>
        <button class="btn primary confirm-guard" :disabled="!allowed" @click="confirm">
          {{ busy ? '正在处理' : review === 'lock' ? '确认锁定 ' + days + ' 天' : '确认变更' }}
        </button>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import { ref, computed, watch, onMounted, onBeforeUnmount } from 'vue'
import Sheet from '../Sheet.vue'
import Icon from '../Icon.vue'
import Coin from '../Coin.vue'
import { registerChartBack, useChartVisibility } from '../chart/navigation.js'
import { useExitPages } from '../../services/exitPages.js'
import {
  request,
  livePage,
  contactReceipt,
  profile,
  newKey,
  platformApiOrigin,
  token
} from '../../services/platform.js'
import {
  root,
  coins,
  normalize,
  intent,
  validItem,
  validSummary,
  validChallenge,
  validEvent,
  usageRate,
  coinLabel,
  kindLabel,
  phaseLabel,
  time,
  title,
  value,
  effective
} from '../../utils/outbound.js'
const props = defineProps({ owner: String, initial: String, reference: String })
const owner = props.owner,
  session = token.value,
  slot = 'exchange.outbound.v1.' + platformApiOrigin + '.' + owner
const visible = useChartVisibility(),
  headings = { limit: '设置个人限额', remove: '取消个人限额', lock: '锁定转出', cancel: '撤回待生效变更' }
const asset = ref(coins.includes(props.initial) ? props.initial : 'USDT'),
  pin = ref(props.reference || ''),
  view = ref(pin.value ? 'rules' : 'usage')
const summary = ref(null),
  more = ref(false),
  loading = ref(false),
  pending = ref(null),
  busy = ref(false),
  notice = ref(''),
  error = ref('')
const review = ref(''),
  amount = ref(''),
  days = ref(2),
  challenge = ref(null),
  code = ref(''),
  otp = ref(''),
  now = ref(0)
let alive = true,
  offset = 0,
  timer,
  version = 0,
  nonce = '',
  last = 0
const current = () => alive && token.value === session && profile.value?.user?.id === owner
const locked = computed(() => summary.value?.lockedUntil > 0)
const selected = computed(() => summary.value?.assets.find((a) => a.asset === asset.value))
const ready = computed(
  () => summary.value && !loading.value && !busy.value && !pending.value && !profile.value?.user?.frozen
)
const scope = computed(() =>
  !visible.value || !current()
    ? ''
    : view.value === 'usage'
      ? root + '/usage?asset=' + asset.value
      : root + (pin.value ? '?id=' + encodeURIComponent(pin.value) : '')
)
const {
  items,
  trail,
  next,
  forward,
  back,
  error: readError,
  busy: reading,
  read
} = useExitPages(scope, {
  token,
  request,
  validate: (r) =>
    r.owner === owner &&
    r.scope === 'mine' &&
    r.items.every((i) =>
      view.value === 'usage'
        ? validEvent(i, owner, asset.value)
        : validItem(i, owner) && (!pin.value || i.id === pin.value)
    )
})
const copy = (data) => uni.setClipboardData({ data })
function detail(r) {
  if (r.kind === 'pay') livePage('pay', { order: r.id })
  else if (r.kind === 'c2c') livePage('p2p', { mode: 'orders', order: r.id })
  else livePage('funds', { mode: 'withdraw', asset: r.asset, order: r.id })
}
function choose(a) {
  asset.value = a
  pin.value = ''
  view.value = 'usage'
}
function switchTab(k) {
  if (view.value === k) return
  pin.value = ''
  view.value = k
}
function sync(t) {
  offset = t * 1000 - Date.now()
  now.value = t
}
async function load() {
  const v = ++version
  loading.value = true
  try {
    const r = await request(root + '?limit=1')
    if (!current() || v !== version) return
    if (r.owner !== owner || !validSummary(r.summary, owner, r.serverNow)) throw Error('账户或限额信息不匹配')
    if (review.value && summary.value?.revision !== r.summary.revision) {
      reset()
      notice.value = '转出保护已变化，请重新核对'
    }
    summary.value = r.summary
    sync(r.serverNow)
    last = Date.now()
  } catch (e) {
    if (current() && v === version) {
      error.value = e.message
      summary.value = null
      reset()
    }
  } finally {
    if (current() && v === version) loading.value = false
  }
}
function reload() {
  if (!busy.value) {
    notice.value = error.value = ''
    load()
    read()
  }
}
function edit(kind) {
  if (!ready.value) return
  error.value = notice.value = ''
  nonce = newKey()
  amount.value = ''
  days.value = 2
  review.value = kind
}
function reset() {
  review.value = ''
  challenge.value = null
  nonce = ''
  code.value = otp.value = amount.value = ''
}
function close() {
  if (!busy.value) {
    reset()
    error.value = ''
    load()
  }
}
const draft = computed(() => {
  if (!review.value || !summary.value) return null
  const n = review.value === 'limit' ? normalize(amount.value) : review.value === 'remove' ? 'none' : ''
  if (review.value === 'limit' && (!n || n === selected.value.limit)) return null
  return {
    revision: summary.value.revision,
    action: review.value === 'remove' ? 'limit' : review.value,
    asset: review.value === 'lock' ? 'ALL' : asset.value,
    amount: n,
    days: review.value === 'lock' ? days.value : 0
  }
})
const resend = computed(() => Math.max(0, (challenge.value?.resendAt || 0) - now.value))
const allowed = computed(
  () =>
    !busy.value &&
    draft.value &&
    challenge.value?.expires > now.value &&
    /^\d{8}$/.test(code.value) &&
    (!challenge.value.authenticatorRequired || /^\d{6}$/.test(otp.value))
)
const delivery = computed(() => {
  const r = challenge.value
  if (r.expires <= now.value) return '验证码已过期，请重新发送'
  return r.delivery === 'local-mailbox'
    ? '开发信箱 · 查找以 ' + r.challenge.slice(0, 8) + ' 开头的邮件'
    : '验证邮件已发送至 ' + r.email
})
async function execute(fn) {
  if (busy.value || !current()) return
  busy.value = true
  error.value = notice.value = ''
  try {
    await fn()
  } catch (e) {
    if (current()) error.value = e.message
  } finally {
    if (current()) busy.value = false
  }
}
function forget(op) {
  if (uni.getStorageSync(slot)?.nonce === op.nonce) uni.removeStorageSync(slot)
  pending.value = null
}
async function finish(r, op) {
  if (!current()) return
  if (r.owner !== owner || !validItem(r.item, owner, op.terms))
    throw Error('保护回执未能核实，请核对变更记录')
  forget(op)
  reset()
  const row = r.item
  notice.value =
    title(row) + ' · ' + (row.starts > row.created ? '预计北京 ' + time(row.starts) + ' 生效' : '已确认')
  pin.value = row.id
  view.value = 'rules'
  await load()
}
function send() {
  if (!draft.value || resend.value > 0) return
  execute(async () => {
    code.value = otp.value = ''
    const op = intent(owner, nonce, draft.value)
    if (!op) throw Error('请重新核对设置')
    const r = await request(root + '/challenge', 'POST', op.terms, op.nonce)
    if (!current()) return
    if (r.item) return finish(r, op)
    if (!validChallenge(r, op)) throw Error('邮箱验证请求不匹配')
    challenge.value = r
    sync(r.serverNow)
  })
}
function saved() {
  const s = uni.getStorageSync(slot)
  return s?.owner === owner ? intent(owner, s.nonce, s.terms) : null
}
function confirm() {
  if (!allowed.value) return
  execute(async () => {
    const op = intent(owner, nonce, draft.value),
      other = saved()
    if (!op || !validChallenge(challenge.value, op)) throw Error('设置已变化，请重新核对')
    if (other && other.nonce !== nonce) {
      pending.value = other
      reset()
      throw Error('请先核对上次变更')
    }
    uni.setStorageSync(slot, op)
    if (saved()?.nonce !== op.nonce) throw Error('无法保留核对编号，请检查本机存储')
    pending.value = op
    try {
      const r = await request(
        root + '/confirm',
        'POST',
        {
          terms: op.terms,
          challenge: challenge.value.challenge,
          code: code.value,
          authenticatorCode: otp.value
        },
        op.nonce
      )
      await finish(r, op)
    } catch (e) {
      if (current()) {
        if ([400, 403, 409, 422, 428, 429].includes(e.status)) forget(op)
        else reset()
      }
      throw e
    } finally {
      code.value = otp.value = ''
    }
  })
}
function recover() {
  execute(async () => {
    const op = pending.value
    const r = await request(root + '/resolve', 'POST', op.terms, op.nonce)
    if (!current()) return
    if (r.item) return finish(r, op)
    if (r.owner !== owner || r.item !== null || !r.closed) throw Error('尚未取得可靠回执，请稍后重试')
    forget(op)
    reset()
    await load()
    notice.value = '原请求未生效，现已关闭。'
  })
}
registerChartBack(() => {
  if (!review.value) return false
  close()
  return true
})
watch(visible, (v) => {
  if (v && current() && !busy.value && !review.value) load()
})
onMounted(() => {
  pending.value = saved()
  load()
  timer = setInterval(() => {
    if (!visible.value || !current() || busy.value || loading.value) return
    now.value = Math.floor((Date.now() + offset) / 1000)
    if (!review.value && summary.value) {
      const due = [
        summary.value.lockedUntil,
        ...summary.value.assets.flatMap((a) => [a.nextExpiry, a.pending?.starts])
      ].some((t) => t && t <= now.value)
      if (due || Date.now() - last >= 30000) {
        load()
        read()
      }
    }
  }, 1000)
})
onBeforeUnmount(() => {
  alive = false
  clearInterval(timer)
  reset()
})
</script>
<style scoped>
.guard {
  overflow-wrap: anywhere;
  font-variant-numeric: tabular-nums;
  color: #181a20;
}
.guard .panel {
  border-radius: 9px;
}
.guard .pad {
  padding: 14px;
}
.pile {
  display: flex;
  flex-direction: column;
  gap: 12px;
  min-width: 0;
}
.line {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 9px;
  min-width: 0;
}
.line > view {
  min-width: 0;
}
.line .text-btn,
.lock-open {
  flex: none;
}
.shield {
  background: #fff4ce;
  border-radius: 8px;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 34px;
  height: 34px;
  flex: none;
}
.guard .chip {
  border-radius: 6px;
  background: #f3f4f6;
  color: #414852;
  line-height: 18px;
  padding: 8px 10px;
}
.guard .chip.on {
  background: #fff5d6;
  color: #624600;
  box-shadow: inset 0 0 0 1px #f5c231;
  font-weight: 650;
}
.coin-list,
.days,
.numbers {
  display: grid;
  gap: 6px;
  grid-template-columns: repeat(5, minmax(0, 1fr));
}
.days {
  grid-template-columns: repeat(7, minmax(0, 1fr));
  gap: 4px;
}
.days .chip,
.coin-list .chip {
  padding: 7px 0;
  justify-content: center;
  font-size: 12px;
}
.quota-value {
  display: block;
  margin-top: 5px;
  font-size: 25px;
  line-height: 1.2;
  font-weight: 680;
  letter-spacing: -0.4px;
}
.track,
.track > view {
  height: 5px;
  border-radius: 3px;
  background: #eceef1;
}
.track > view {
  background: #f0b90b;
}
.numbers {
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 10px;
}
.numbers > view:nth-child(2) {
  text-align: center;
}
.numbers > view:last-child {
  text-align: right;
}
.numbers .strong {
  display: block;
  margin-top: 5px;
}
.guard .btn {
  border-radius: 7px;
  margin: 0;
}
.adjustable .btn {
  flex: 1;
}
.pending-change,
.effect {
  background: #fff8e4;
  color: #745000;
  border-radius: 6px;
  padding: 11px 12px;
  font-size: 13px;
}
.pending-change {
  gap: 5px;
  align-items: flex-start;
}
.guard .small {
  line-height: 1.55;
}
.context {
  margin: 10px 0 3px;
}
.entry {
  gap: 5px;
  padding: 13px 0;
  border-bottom: 1px solid #eff0f3;
}
.entry:last-child {
  border-bottom: 0;
  padding-bottom: 1px;
}
.entry .numeric {
  word-break: break-all;
  text-align: right;
  max-width: 63%;
}
.entry .line > text:first-child {
  flex-shrink: 0;
}
.entry .limit-pair {
  font-size: 15px;
  line-height: 1.5;
  text-align: left;
  max-width: none;
}
.counted {
  color: #9a6b00;
}
.no-entries {
  padding: 26px 0;
  text-align: center;
}
.edit-form .field input {
  min-width: 0;
  width: 0;
  flex: 1;
}
.edit-form .field button {
  flex: none;
}
.pager {
  margin-top: 8px;
}
@media (max-width: 355px) {
  .guard .pad {
    padding: 12px 10px;
  }
  .guard .line {
    gap: 6px;
  }
  .guard .chip {
    font-size: 12px;
  }
  .entry .line > text:first-child {
    flex-shrink: 1;
  }
  .guard .strong {
    font-size: 13px;
  }
  .numbers {
    gap: 4px;
  }
}
</style>
