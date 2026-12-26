<template>
  <view class="withdraw-form">
    <OutboundHint :owner="owner" :asset="asset" />
    <view class="section-head">
      <text class="small">{{ addressPolicy?.enabled ? '仅限提币白名单地址' : '提币地址' }}</text>
      <button class="text-btn manage-withdraw-addresses" @click="livePage('withdrawalBook')">管理地址簿</button>
    </view>
    <text v-if="addressPolicy?.holdUntil > now" class="warning-text small block">关闭白名单后的提币保护至 {{ when(addressPolicy.holdUntil) }}</text>
    <Sheet v-if="picking && route" title="从地址簿选取" @close="picking=false">
      <WithdrawalAddressBook picking :owner="owner" :asset="asset" :network="route.network" @pick="selectAddress" />
    </Sheet>
    <view v-if="!routes.length" class="small muted">正在读取提币通道</view>
    <template v-else>
      <view class="form-row"
        ><text class="label">提币币种</text>
        <view class="instrument-list"
          ><button
            v-for="symbol in assets"
            :key="symbol"
            :class="['chip', { on: asset === symbol }]"
            :disabled="busy"
            @click="selectAsset(symbol)"
          >
            {{ symbol }}
          </button></view
        >
      </view>
      <view class="form-row">
        <text class="label">提币网络</text>
        <view class="instrument-list">
          <button v-for="r in networks" :key="r.network" :class="['chip', { on: route.network === r.network }]"
            :disabled="busy" @click="network = r.network">{{ payoutNetwork[r.network] }}</button>
        </view>
      </view>
      <text v-if="!route.enabled" class="form-tip block">此通道等待平台配置托管出款钱包。</text>
      <template v-else>
        <view class="form-row"
          ><view class="section-head"><text class="label">收款地址</text>
            <button class="text-btn pick-withdraw-address" @click="picking=true">从地址簿选取</button>
          </view>
          <view class="field"
            ><input
              v-model="address"
              class="withdraw-address"
              :disabled="!!addressPolicy?.enabled"
              :maxlength="route.network === 'BTC' ? 90 : route.network === 'SOL' ? 44 : route.network === 'TRC20' ? 34 : 42"
              :placeholder="addressPolicy?.enabled ? '请从白名单选取收款地址' : route.network === 'SOL' ? '输入完整的 Solana 收款地址' : route.network === 'BTC' ? '输入完整的 Bitcoin 收款地址' : route.network === 'TRC20' ? '输入 T 开头的 TRON 收款地址' : '输入完整的 0x 收款地址'" /></view
        ></view>
        <view class="form-row"
          ><text class="label">到账数量 · {{ asset }}</text>
          <view class="field"
            ><input
              v-model="amount"
              class="withdraw-amount"
              type="digit"
              placeholder="对方实际收到的数量"
            />
            <button class="field-action" @click="amount = withdrawalMaximum(route, available)">
              全部
            </button></view
          ></view
        >
        <view class="list-row"
          ><text class="small muted">资金账户可用</text><text>{{ available }} {{ asset }}</text></view
        >
        <view class="list-row"
          ><text class="small muted">提币手续费</text><text>{{ route.fee }} {{ asset }}</text></view
        >
        <text v-if="cooldown > now" class="warning-text block"
          >设备安全保护中，可在 {{ when(cooldown) }} 后提币。</text
        >
        <button
          class="btn primary wide section-gap preview-withdraw"
          :disabled="busy || blocked"
          @click="preview"
        >
          核对提币
        </button>
      </template>
    </template>
    <text v-if="error && !sheet" class="down small block section-gap" role="alert">{{ error }}</text>
    <view class="section-gap">
      <view class="list-row"
        ><text class="h3">提币记录</text
        ><button class="text-btn" @click="reload(false)">刷新</button></view
      >
      <text v-if="loaded && !rows.length" class="small muted">暂无已提交的提币申请</text>
      <button v-for="r in rows" :key="r.id" class="list-row payout-row" @click="openReceipt(r)">
        <view
          ><text class="strong">{{ r.amount }} {{ r.asset }}</text
          ><text class="tiny muted block"
            >{{ payoutNetwork[r.network] }} · {{ when(r.created) }}</text
          ></view
        >
        <text class="small">{{ withdrawalStates[r.state] }}</text>
      </button>
      <button v-if="next" class="text-btn" :disabled="busy" @click="older">更早的提币</button>
    </view>
    <Sheet v-if="sheet" :title="sheet === 'verify' ? '核对链上提币' : '提币回执'" @close="close">
      <template v-if="shown">
        <text class="h2 block">{{ shown.amount }} {{ shown.asset }}</text>
        <text class="tiny muted">收款方到账数量</text>
        <view class="list-row"
          ><text>网络</text><text>{{ payoutNetwork[shown.network] }}</text></view
        >
        <view class="form-row"
          ><text class="label">完整收款地址</text
          ><text selectable class="mono-address">{{ shown.address }}</text></view
        >
        <view class="list-row"
          ><text>手续费</text><text>{{ shown.fee }} {{ shown.asset }}</text></view
        >
        <view class="list-row"
          ><text>资金账户扣款</text><text class="strong">{{ shown.total }} {{ shown.asset }}</text></view
        >
        <view v-if="shown.addressAuthorization" class="list-row book-authorization">
          <text>申请时地址校验</text><text>{{shown.addressAuthorization.enabled ? '白名单 · '+shown.addressAuthorization.label : '白名单未开启'}} · 第 {{shown.addressAuthorization.revision}} 版</text>
        </view>
        <template v-if="sheet === 'verify'">
          <view class="form-row"
            ><text class="label">本次提币的邮箱验证码</text>
            <view class="field"
              ><input
                v-model="code"
                class="payout-code"
                type="number"
                maxlength="8"
                placeholder="8 位验证码"
              />
              <button class="text-btn" :disabled="busy || wait > 0" @click="send">
                {{ wait > 0 ? wait + ' 秒后重发' : '发送验证码' }}
              </button></view
            >
            <text v-if="challenge" class="tiny muted block">验证码已发出，10 分钟内有效。</text></view
          >
          <view v-if="factorRequired" class="form-row"><text class="label">验证器动态码</text><view class="field"><input class="authenticator-code" v-model="otp" type="text" inputmode="numeric" maxlength="6" placeholder="6 位动态码" /></view></view>
          <button
            class="btn primary wide section-gap"
            :disabled="busy || !challenge || !/^\d{8}$/.test(code) || expires <= now || (factorRequired && !validAuthenticatorCode(otp))"
            @click="submit"
          >
            验证并提交提币
          </button>
        </template>
        <template v-else>
          <view class="list-row"
            ><text>状态</text><text class="strong">{{ withdrawalStates[shown.state] }}</text></view
          >
          <text selectable class="small mono-address">编号 {{ shown.id }}</text>
          <text v-if="shown.reason" class="small block">{{ shown.reason }}</text>
          <view v-if="shown.txHash" class="form-row"
            ><text class="label">交易哈希</text
            ><text selectable class="mono-address">{{ shown.txHash }}</text></view
          >
          <template v-if="shown.network==='SOL' && shown.revision">
            <text v-if="shown.revision===2" class="small block">已签发付款和撤销两个版本，两者共用同一个 nonce。</text>
            <text v-if="shown.block != null" class="small block">最终确认槽位 {{ shown.block }} · 结算版本 {{ shown.finalRevision }}</text>
            <text v-if="shown.blockHash" selectable class="tiny muted block mono-address">区块 {{ shown.blockHash }}</text>
            <text v-if="shown.networkFee != null" class="tiny muted block">实付网络费 {{ shown.networkFee }} lamports</text>
            <text v-if="shown.chainHold" class="small down block">该槽位正在链上复核</text>
          </template>
          <text v-if="shown.network === 'BTC' && shown.revision" class="small block">
            {{ shown.chainHold ? '已结区块正在复核' : '链上确认 ' + shown.confirmations + ' / ' + shown.requiredConfirmations }}
          </text>
          <text v-if="shown.network === 'BTC' && shown.networkFee != null" class="tiny muted block">矿工费 {{ shown.networkFee }} sat · 结算版本 {{ shown.finalRevision }}</text>
          <text v-if="shown.expiresMs" class="tiny muted block">签名到期 {{ when(Math.floor(shown.expiresMs / 1000)) }}</text>
          <text v-if="shown.broadcastStopped && ['sign', 'broadcast'].includes(shown.state)" class="small block">已停止平台广播，资金将保留至链上核验完成。</text>
          <text v-if="shown.verifiedThrough != null && shown.block == null" class="tiny muted block">已核验至固化区块 {{ shown.verifiedThrough }}</text>
          <text v-if="shown.block != null && shown.network!=='SOL'" class="tiny muted block">{{ shown.tronStage === 'expired' ? '到期核验区块' : '最终确认区块' }} {{ shown.block }}</text>
          <button
            v-if="shown.state === 'review'"
            class="btn outline wide section-gap"
            :disabled="busy"
            @click="cancel"
          >
            撤销提币并退回资金
          </button>
        </template>
        <button v-if="shown.id" class="text-btn fund-support" @click="contactReceipt({type:'withdrawal',id:shown.id})">咨询这笔提币</button>
        <text v-if="error" class="down small block section-gap" role="alert">{{ error }}</text>
      </template>
    </Sheet>
  </view>
</template>
<script setup>
import { validAuthenticatorCode } from '../../../shared/security/authenticator.js'

import { ref, computed, watch, onScopeDispose } from 'vue'
import Sheet from '../Sheet.vue'
import OutboundHint from './OutboundHint.vue'
import WithdrawalAddressBook from './WithdrawalAddressBook.vue'
import { useChartVisibility } from '../chart/navigation.js'
import {
  request,
  token,
  contactReceipt,
  livePage,
  rememberCommand,
  forgetCommand,
  free,
  refresh,
  when
} from '../../services/platform.js'
import {
  initialWithdrawalRoute,
  matchesWithdrawalReceipt,
  withdrawalQuote,
  withdrawalMaximum,
  withdrawalStates,
  payoutAddress,
  payoutNetwork
} from '../../utils/withdrawal.js'
const p = defineProps({ owner: String, frozen: Boolean, initialAsset: String, initialNetwork: String, reference:String })
const routes = ref([]),
  rows = ref([]),
  next = ref(null),
  loaded = ref(false),
  btcRegtest = ref(false),
  asset = ref('USDT'),
  network = ref(''),
  address = ref(''),
  amount = ref(''),
  error = ref(''),
  busy = ref(false)
const addressPolicy=ref(null),picking=ref(false),visible=useChartVisibility()
function selectAddress(r) {
  if (r.network!==route.value?.network || (r.asset!=='*' && r.asset!==asset.value)) return
  address.value=r.address
  picking.value=false
}
watch(visible, active=>{if(active && loaded.value)reload(true)})
const sheet = ref(''),
  shown = ref(null),
  challenge = ref(''),
  code = ref(''), otp=ref(''), factorRequired=ref(false),
  expires = ref(0),
  resend = ref(0),
  cooldown = ref(0),
  now = ref(Math.floor(Date.now() / 1000))
const assets = computed(() => [...new Set(routes.value.map((r) => r.asset))]),
  networks = computed(() => routes.value.filter((r) => r.asset === asset.value)),
  route = computed(() => networks.value.find((r) => r.network === network.value) ||
    networks.value.find((r) => r.enabled) || networks.value[0]),
  available = computed(() => free('funding', asset.value))
const blocked = computed(() => p.frozen || cooldown.value > now.value || addressPolicy.value?.holdUntil > now.value),
  wait = computed(() => Math.max(0, resend.value - now.value))
let scope = 0,
  read = 0,
  sheetId = 0,
  op = null,
  timer,
  clockOffset = 0,
  polling = false
function close() {
  if (busy.value) return
  sheetId++
  sheet.value = ''
  error.value = ''
  challenge.value = '';factorRequired.value=false
  code.value = '';otp.value=''
  shown.value = null
}
async function run(action) {
  if (busy.value) return
  const current = scope
  busy.value = true
  error.value = ''
  try {
    await action(current)
  } catch (e) {
    if (scope === current) error.value = e.message
  } finally {
    if (scope === current) busy.value = false
  }
}
async function reload(preserve = false) {
  const current = scope,
    seq = ++read
  try {
    const r = await request('/withdrawals')
    if (current !== scope || seq !== read || r.owner !== p.owner) return
    btcRegtest.value = r.environment === 'btc-regtest'
    const firstLoad = !routes.value.length
    routes.value = r.options
    if (firstLoad) {
      const first = initialWithdrawalRoute(r.options, p.initialAsset, p.initialNetwork)
      if (first) {
        asset.value = first.asset
        network.value = first.network
      }
    } else if (!assets.value.includes(asset.value)) selectAsset(assets.value[0])
    cooldown.value = r.cooldownUntil
    const beforePolicy=addressPolicy.value
    addressPolicy.value=r.addressPolicy || null
    if(addressPolicy.value?.enabled && beforePolicy?.revision!==addressPolicy.value.revision)address.value=''
    if(Number.isSafeInteger(r.serverNow)){clockOffset=r.serverNow*1000-Date.now();now.value=r.serverNow}
    const ids = new Set(r.items.map((item) => item.id))
    const overlap = rows.value.some((item) => ids.has(item.id))
    if (preserve && overlap && rows.value.length > 30) {
      rows.value = [...r.items, ...rows.value.filter((item) => !ids.has(item.id))]
    } else {
      rows.value = r.items
      next.value = r.next
    }
    const pin=!loaded.value && p.reference
    loaded.value = true
    if (pin && /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(pin) && !sheet.value) {
      const old=r.items.find(i=>i.id===pin) || (await request('/withdrawals/'+pin)).item
      if (current!==scope || seq!==read || sheet.value) return
      if (old?.id!==pin || !matchesWithdrawalReceipt(old,p.owner,old)) throw Error('提币回执不匹配')
      await openReceipt(old)
      return
    }
    if (sheet.value === 'receipt') {
      const latest = r.items.find((x) => x.id === shown.value?.id)
      if (latest) {
        if (!matchesWithdrawalReceipt(latest,p.owner,shown.value)) throw Error('提币回执与原申请不同，请重新核对')
        shown.value = latest
      }
    }
  } catch (e) {
    if (current === scope && seq === read) error.value = e.message
  }
}
async function older() {
  await run(async (current) => {
    const before = next.value
    if (!before) return
    const r = await request('/withdrawals?before=' + before)
    if (current === scope && before === next.value && p.owner === r.owner) {
      rows.value.push(...r.items)
      next.value = r.next
    }
  })
}
watch(
  [() => p.owner, token],
  () => {
    scope++
    read++
    sheetId++
    busy.value = false
    rows.value = []
    routes.value = []
    network.value = ''
    addressPolicy.value=null
    picking.value=false
    sheet.value = ''
    shown.value = null
    op = null
    amount.value = ''
    address.value = ''
    code.value = '';otp.value=''
    error.value = ''
    loaded.value = false
    next.value = null
    cooldown.value = 0
    clearInterval(timer)
    if (!p.owner || !token.value) return
    reload()
    timer = setInterval(async () => {
      now.value = Math.floor((Date.now() + clockOffset) / 1000)
      if (
        !polling &&
        sheet.value !== 'verify' &&
        now.value % 6 === 0 &&
        rows.value.some((r) => ['review', 'sign', 'broadcast'].includes(r.state))
      ) {
        polling = true
        try {
          await reload(true)
        } finally {
          polling = false
        }
      }
    }, 1000)
  },
  { immediate: true, flush: 'sync' }
)
onScopeDispose(() => {
  scope++
  clearInterval(timer)
})
function selectAsset(symbol) {
  if (symbol === asset.value) return
  asset.value = symbol
  network.value = ''
}
watch([asset, () => route.value?.network], () => {
  address.value = ''
  amount.value = ''
  error.value = ''
})
function preview() {
  try {
    error.value = ''
    if (blocked.value) throw Error('账户当前处于资金保护期')
    const quote = withdrawalQuote(amount.value, route.value, available.value),
      to = payoutAddress(address.value, route.value.network, btcRegtest.value)
    shown.value = { ...quote, network: route.value.network, asset: asset.value, address: to }
    op = null
    sheetId++
    sheet.value = 'verify'
    code.value = '';otp.value=''
    challenge.value = '';factorRequired.value=false
    resend.value = 0
    expires.value = 0
  } catch (e) {
    error.value = e.message
  }
}
async function send() {
  await run(async (current) => {
    const original = shown.value
    op ??= rememberCommand({ kind: 'withdrawal', ...original })
    const r = await request(
      '/withdrawals/challenge',
      'POST',
      {
        network: original.network,
        asset: original.asset,
        address: original.address,
        amount: original.amount,
        fee: original.fee
      },
      op.nonce
    )
    if (scope !== current) return
    const i = r.item
    if (!matchesWithdrawalReceipt(i,p.owner,original))
      throw Error('提币回执与当前条款不同')
    if (i.state !== 'verify') {
      await received(i)
      return
    }
    shown.value = i
    factorRequired.value = r.authenticatorRequired===true
    challenge.value = r.challenge
    resend.value = r.resendAt
    expires.value = r.expires
    code.value = '';otp.value=''
    clockOffset = r.serverNow * 1000 - Date.now()
    now.value = r.serverNow
  })
}
async function received(item) {
  if (op) forgetCommand(op.key, op.nonce)
  op = null
  shown.value = item
  sheet.value = 'receipt'
  code.value = '';otp.value=''
  challenge.value = '';factorRequired.value=false
  amount.value = ''
  address.value = ''
  await Promise.all([reload(), refresh(false)])
}
async function submit() {
  await run(async (current) => {
    const i = shown.value
    const r = await request('/withdrawals/' + i.id + '/confirm', 'POST', {
      challenge: challenge.value,
      code: String(code.value), ...(factorRequired.value ? {authenticatorCode:otp.value} : {})
    })
    if (scope !== current) return
    if (!matchesWithdrawalReceipt(r,p.owner,i) || r.state === 'verify') throw Error('请刷新并核对提币回执')
    await received(r)
  })
}
async function openReceipt(item) {
  sheet.value = 'receipt'
  shown.value = item
  error.value = ''
  const v = ++sheetId,
    current = scope
  try {
    const r = await request('/withdrawals/' + item.id)
    if (current !== scope || sheetId !== v) return
    if (!matchesWithdrawalReceipt(r.item,p.owner,item)) throw Error('提币回执与原申请不同，请重新核对')
    shown.value = r.item
  } catch (e) {
    if (current === scope && sheetId === v) error.value = e.message
  }
}
async function cancel() {
  await run(async (current) => {
    const original = shown.value
    const r = await request('/withdrawals/' + original.id + '/decision', 'POST', { action: 'cancel' })
    if (scope !== current) return
    if (!matchesWithdrawalReceipt(r,p.owner,original)) throw Error('撤销回执与原申请不同，请重新核对')
    await received(r)
  })
}
</script>
<style scoped>
.instrument-list {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}
.payout-row {
  width: 100%;
  text-align: left;
}
.mono-address {
  display: block;
  font-family: monospace;
  overflow-wrap: anywhere;
  word-break: break-all;
  font-size: 13px;
  line-height: 1.6;
}
.withdraw-form .field input {
  min-width: 0;
  flex: 1;
}
.withdraw-form .field .text-btn {
  flex: none;
}
</style>
