<template>
  <view class="stack">
    <text v-if="data.environment === 'btc-regtest'" class="warning-text block">Bitcoin 回归链钱包 · 测试资产</text>
    <text v-if="data.environment === 'sol-lab'" class="warning-text block">Solana 本地验证链 · 测试资产</text>
    <text v-if="data.environment === 'tron-lab'" class="warning-text block">TRON 私链联调钱包 · 测试资产</text>
    <view v-if="summary" class="panel pad">
      <EquitySummary />
      <view class="section-head section-gap">
        <text class="h3">账户资产</text>
        <view class="row gap12">
          <button class="text-btn wallet-pay" @click="livePage('pay')">站内收付</button>
          <button class="text-btn" @click="livePage('orders', { section: 'flows' })">资金流水</button>
        </view>
      </view>
      <view class="row-between">
        <button class="text-btn" @click="livePage('pnl')">合约盈亏</button>
        <button class="text-btn earn-wallet" @click="livePage('earn')">活期赚币</button>
        <button class="text-btn small-wallet-link" @click="livePage('small')">小额兑换</button>
        <button class="text-btn xlan-wallet" @click="livePage('xlan')">星澜币权益</button>
      </view>
      <button v-if="!hidden && hasDebt" class="text-btn wide wallet-repay" @click="livePage('walletRepay')">逐仓负债 · 多账户还款 ›</button>
      <OutboundHint v-if="!hidden" :owner="data.user.id" />
      <AccountFeedStatus v-if="data.accountStream" />
      <view v-for="r in data.wallets" :key="r.wallet + r.asset" class="list-row">
        <view class="row gap8">
          <Coin :code="r.asset" />
          <view>
            <text class="strong">{{ r.asset }}</text>
            <view v-if="r.wallet==='futures'"><button class="text-btn small wallet-pnl" @click="livePage('pnl',{asset:r.asset})">合约账户 ›</button></view>
            <text v-else class="small muted block">{{ walletName(r.wallet) }}{{r.asset==='XLAN'?' · 不计估值':''}}</text>
          </view>
        </view>
        <view class="align-r wallet-amounts">
          <text class="numeric">{{ hidden?'••••••':r.free }} {{r.wallet==='earn'?'持仓':'可用'}}</text>
          <template v-if="r.asset==='XLAN'">
            <button v-if="!hidden && r.held!=='0'" class="text-btn small block open-reserves" @click="livePage('portfolio',{mode:'funding',asset:r.asset,section:'reserve'})">{{r.held}} 冻结 ›</button>
            <view class="row gap8"><button class="text-btn small" @click="livePage('launch')">奖励池</button><button class="text-btn small block" @click="livePage('drops')">持币空投</button></view>
          </template>
          <button v-else-if="r.wallet==='earn'" class="text-btn small" @click="livePage('earn')">管理持仓</button>
          <button v-else-if="!hidden && r.held!=='0'" class="text-btn small open-reserves" @click="livePage('portfolio',{mode:r.wallet,asset:r.asset,section:'reserve'})">{{ r.held }} 冻结 ›</button>
          <text v-else class="small muted block">{{hidden?'••••••':'0'}} 冻结</text>
        </view>
      </view>
      <Empty
        v-if="!data.wallets.length"
        title="账户暂无余额"
        :note="data.sandbox?'在联调钱包领取测试余额后即可划转':'链上充值或 C2C 买币成功后将在此显示'"
        icon="wallet"
      />
    </view>
    <view v-if="!summary || !hidden" class="panel pad">
      <view v-if="!summary" class="section-head">
        <text class="h3">资金账户</text><button class="text-btn small-wallet-link" @click="livePage('small')">小额兑换</button><button class="text-btn wallet-pay" @click="livePage('pay')">站内收付</button>
      </view>
      <OutboundHint v-if="!summary&&mode!=='withdraw'" :owner="data.user.id" />
      <view class="tabs">
        <button
          v-for="s in (data.sandbox ? ['deposit','transfer'] : ['deposit', 'withdraw', 'transfer'])"
          :key="s"
          :class="['tab', { on: mode === s }]"
          @click="mode = s"
        >
          {{ {deposit:data.sandbox?'联调余额':'链上充币',withdraw:'链上提币',transfer:'账户划转'}[s] }}
        </button>
      </view>
      <template v-if="data.sandbox && mode!=='transfer'">
        <FiatSandbox :data="data.sandbox" />
        <view v-if="data.sandbox.trading" class="panel pad sandbox-trading">
          <view class="row-between">
            <text class="strong">现货与杠杆测试币</text>
            <text class="muted small">{{data.sandbox.trading.claimed?'已领取 · 资金账户可用':'每个账户限领一次'}}</text>
          </view>
          <view v-for="x in data.sandbox.trading.assets" :key="x.asset" class="bundle-coin">
            <view class="row gap8"><Coin :code="x.asset" :size="22"/><text class="strong">{{x.asset}}</text></view>
            <text class="numeric">{{data.sandbox.trading.claimed?free('funding',x.asset):x.amount}}</text>
            <button v-if="data.sandbox.trading.claimed" class="text-btn small bundle-move" :disabled="free('funding',x.asset)==='0'" @click="tradeFunds(x.asset)">划入现货</button>
          </view>
          <button v-if="!data.sandbox.trading.claimed" :disabled="busy||data.user.frozen" class="btn outline wide bundle-grant" @click="claimAssets">领取四种测试币</button>
          <button v-else class="btn outline wide bundle-margin" @click="livePage('margin')">进入杠杆交易</button>
        </view>
        <text class="small muted block">隔离账户仅使用测试余额，链上充提关闭。合约需要其他账户提交可撮合的对手单。</text>
        <view v-if="data.sandbox.claimed" class="section-gap">
          <view class="row-between small"><text>资金账户可用</text><text class="numeric">{{ free('funding','USDT') }} USDT</text></view>
          <view class="row-between small"><text>合约账户可用</text><text class="numeric">{{ free('futures','USDT') }} USDT</text></view>
          <button v-if="free('funding','USDT')!=='0'" class="btn primary wide section-gap sandbox-transfer" @click="toFutures">划入合约账户</button>
          <button v-if="free('futures','USDT')!=='0'" class="btn outline wide section-gap open-futures" @click="main('futures')">查看永续合约</button>
        </view>
      </template>
      <template v-else-if="mode === 'deposit'">
        <view class="form-row">
          <text class="label">充值币种</text>
          <view class="deposit-coins"
            ><button
              v-for="code in Object.keys(coinNetworks)"
              :key="code"
              :class="['chip', { on: depositCoin === code }]"
              :disabled="busy"
              :aria-pressed="depositCoin === code"
              @click="chooseCoin(code)"
            >
              {{ code }}
            </button></view
          >
        </view>
        <view class="form-row">
          <text class="label">充值网络</text>
          <SelectBox
            v-if="coinNetworks[depositCoin].length > 1"
            v-model="network"
            :options="coinNetworks[depositCoin]"
            :names="networkNames"
          />
          <text v-else class="pick">{{ networkNames[network] }}</text>
        </view>
        <text class="form-tip block">
          {{ data.environment === 'sol-lab' && network === 'SOL' ? '接收本地验证链 SOL，按最终确认的槽位到账。' : data.environment === 'btc-regtest' && network === 'BTC' ? '接收回归链 BTC，达到 6 次确认后到账。' : data.environment === 'tron-lab' && network === 'TRC20' ? '仅接收本私链测试合约的 USDT，按固化区块回执到账。' : depositNetworks[network].note }}
        </text>
        <text v-if="held" class="warning-text block">已入账区块正在复核，充值暂缓。</text>
        <text v-if="native && data.networks[network]" class="form-tip block"
          >请使用本页所选网络的收款地址。到账保留八位小数，更小的余额会累计到后续充值。</text
        >
        <view v-if="address" class="summary-box section-gap">
          <text class="label">专属收款地址</text>
          <text selectable class="address">{{ address }}</text>
          <view class="address-tools">
            <button class="chip" :disabled="held" @click="copy">复制地址</button>
            <button class="chip open-address-code" :disabled="held || !data.networks[network]" @click="showCode=true">收款二维码</button>
          </view>
          <DepositQr v-if="showCode && !held" :owner="data.user.id" :address="address" :asset="depositCoin" :network="network" @close="showCode=false" />
        </view>
        <button
          v-else
          class="btn primary section-gap"
          :disabled="busy || held || !data.networks[network]"
          @click="allocate"
        >
          {{ data.networks[network] ? '领取专属地址' : '核验节点尚未配置' }}
        </button>
        <view v-if="address" class="form-row deposit-tx">
          <text class="label">交易哈希查询</text>
          <view class="field">
            <input
              v-model="txid"
              placeholder="输入交易哈希或 Solana 签名"
              maxlength="160" :disabled="busy"
            />
          </view>
          <text v-if="verifyError" class="block small warning-text verify-error">{{verifyError}}</text>
          <text class="block tiny muted hash-note">只填公开交易哈希，切勿输入私钥或助记词。</text>
          <view class="verify-tools">
            <button class="btn outline" :disabled="busy || held || !txid.trim() || !data.networks[network]" @click="verify">核验到账</button>
            <button class="btn outline deposit-check-open" :disabled="busy || !txid.trim()" @click="inquiry">未到账查询</button>
          </view>
        </view>
        <button
          v-if="!held && free('funding', depositCoin) !== '0'"
          class="btn outline section-gap to-spot"
          :disabled="busy"
          @click="toSpot"
        >
          划入现货账户
        </button>
        <NativeDepositHistory
          v-if="address"
          :asset="depositCoin"
          :owner="data.user.id"
          :network="network"
          :revision="historyRevision"
          @balance-changed="refresh(false)"
        />
      </template>
      <WithdrawalView v-else-if="mode==='withdraw'" :reference="withdrawalId" :owner="data.user.id" :frozen="!!data.user.frozen" :initial-asset="depositCoin" :initial-network="network" />
      <template v-else>
        <view v-if="payment && !lastTransfer && from===(p.smallId?'spot':'funding') && asset===payment.asset" class="summary-box source-pay">
          <view class="row-between">
            <text class="small strong">{{p.smallId?'小额兑换到账':p.vipId?'VIP 返费':p.inviteId?(payment.direction==='friend'?'好友返费':'邀请返佣'):payment.refund?'退款到账':payment.returned?'退款后净收款':'站内收款'}} {{payment.netAmount || payment.amount}} {{payment.asset}}</text>
            <button class="text-btn small fill-payment" :disabled="busy" @click="qty=payment.netAmount || payment.amount">填入数量</button>
          </view>
          <text class="tiny muted block">{{(p.vipId||p.inviteId)?'到账流水 #'+payment.movement:'单号尾号 '+payment.id.slice(-6)}} · 从当前可用余额划转</text>
        </view>
        <view class="row-between section-gap">
          <text class="h3">账户间划转</text>
          <button class="text-btn batch-open" @click="livePage('transferBatch',{from,to,asset})">批量划转与记录 ›</button>
        </view>
        <text v-if="paymentError" class="small warning-text block">{{paymentError}}</text>
        <view class="form-row">
          <text class="label">从</text>
          <SelectBox v-model="from" :options="wallets" :names="names" />
        </view>
        <view class="form-row">
          <text class="label">到</text>
          <SelectBox v-model="to" :options="dest" :names="names" />
        </view>
        <view class="form-row">
          <text class="label">资产</text>
          <SelectBox v-model="asset" :options="assets" />
        </view>
        <view class="form-row">
          <text class="label">数量</text>
          <view class="field">
            <input v-model="qty" type="digit" placeholder="输入划转数量" />
            <button class="field-action" @click="qty = free(from, asset)">全部</button>
          </view>
        </view>
        <text class="small muted">可用 {{ free(from, asset) }} {{ asset }}</text>
        <button class="btn primary wide section-gap" @click="preview = true">预览划转</button>
        <button v-if="to==='futures' && free('futures','USDT')!=='0'" class="btn outline wide section-gap open-futures" @click="main('futures')">查看永续合约</button>
        <button v-if="lastTransfer && to==='spot' && asset==='USDT'" class="btn outline wide section-gap open-spot-buy" @click="main('trade',{side:'buy'})">去现货买入</button>
        <button v-if="lastTransfer && to.startsWith('margin:')" class="btn outline wide section-gap" @click="livePage('margin',{symbol:to.slice(7)})">去逐仓借还</button>
        <button v-if="lastTransfer && lastTransfer.owner===data.user.id" class="text-btn fund-support" @click="contactReceipt({type:'transfer',id:lastTransfer.id})">咨询刚完成的划转</button>
        <button
          v-if="to === 'spot' && venueSymbols.spot.includes(asset) && free('spot', asset) !== '0'"
          class="text-btn section-gap open-spot"
          @click="main('trade', { symbol: asset + 'USDT', side: 'sell' })"
        >
          去 {{ asset }}/USDT 交易
        </button>
      </template>
    </view>
    <view v-if="(!summary || !hidden) && mode === 'deposit' && data.deposits.length" class="panel pad">
      <button class="text-btn" :aria-expanded="showRecent" @click="showRecent=!showRecent">{{showRecent?'收起':'查看'}}全部币种的最近充值</button>
      <template v-if="showRecent">
      <view v-for="r in data.deposits" :key="r.txid + r.idx" class="list-row">
        <view>
          <text>{{ r.network }}</text>
          <text class="tiny muted block">{{ when(r.created) }}</text>
          <button class="text-btn fund-support" @click="contactReceipt({type:'deposit',id:r.txid,network:r.network,index:r.idx})">咨询这笔充值</button>
        </view>
        <text class="up">{{ r.amount }} {{ r.asset }}</text>
      </view>
      </template>
    </view>
    <Sheet v-if="preview" title="确认账户划转" @close="preview = false">
      <text class="h2">{{ qty || '0' }} {{ asset }}</text>
      <text class="form-tip block section-gap">{{ walletName(from) }} → {{ walletName(to) }}</text>
      <button class="btn primary wide section-gap" :disabled="busy" @click="transfer">确认划转</button>
    </Sheet>
  </view>
</template>
<script setup>
import EquitySummary from './EquitySummary.vue'
import {balancesHidden as hidden} from '../../services/portfolio.js'
import FiatSandbox from './FiatSandbox.vue'
import DepositQr from './DepositQr.vue'
import { ref, computed, watch, onMounted } from 'vue'
import {inviteTransferSource} from '../../utils/invite.js'
import {vipTransferSource} from '../../utils/vip.js'
import {smallSource} from '../../utils/smallExchange.js'
import {unreturned,validPayment} from '../../utils/walletPay.js'
import Coin from '../Coin.vue'
import Empty from '../Empty.vue'
import Sheet from '../Sheet.vue'
import OutboundHint from './OutboundHint.vue'
import WithdrawalView from './WithdrawalView.vue'
import AccountFeedStatus from './AccountFeedStatus.vue'
import NativeDepositHistory from './NativeDepositHistory.vue'
import { coinNetworks, depositNetworks, transferAssets, venueSymbols } from '../../utils/venueMarkets.js'
import { main } from '../../utils/navigation.js'
import SelectBox from './SelectBox.vue'
import {
  command,
  request,
  refresh,
  free,
  walletName,
  when,
  livePage,
  contactReceipt,
  runBusy
} from '../../services/platform.js'
import {depositCheckKey,checkParts} from '../../../shared/security/deposit-check.js'
import { toast } from '../../utils/format.js'
const p = defineProps({ data: Object, initial: String, summary: Boolean, toWallet: String, fromWallet: String, initialAsset: String, withdrawalId:String, paymentId:String, vipId:String, inviteId:String, smallId:String })
const payment=ref(null),paymentError=ref('')
onMounted(async()=>{
  if((!p.paymentId && !p.vipId && !p.inviteId && !p.smallId) || p.initial!=='transfer')return
  const owner=p.data.user.id
  try{
    if(p.smallId){
      const page=await request('/convert/small/history?scope=mine&reference='+encodeURIComponent(p.smallId))
      const item=smallSource(page,owner,p.smallId,p.initialAsset)
      if(owner!==p.data.user.id||!item)throw Error('未核对到本人的小额兑换记录')
      payment.value=item
      return
    }
    if(p.inviteId){
      const r=await request('/invites?view=credits&limit=1&id='+encodeURIComponent(p.inviteId))
      const item=inviteTransferSource(r,owner,p.inviteId,p.initialAsset)
      if(owner!==p.data.user.id || !item)throw Error('未核对到本人的邀请到账凭证')
      payment.value=item
      return
    }
    if(p.vipId){
      const r=await request('/fees/vip?scope=mine&reference='+encodeURIComponent(p.vipId))
      const item=vipTransferSource(r,owner,p.vipId,p.initialAsset)
      if(owner!==p.data.user.id || !item)throw Error('未核对到本人的 VIP 返费记录')
      payment.value=item
      return
    }
    const r=await request('/wallets/pay?id='+encodeURIComponent(p.paymentId))
    const item=r?.items?.[0]
    if(owner!==p.data.user.id || !validPayment(item,owner) || item.id!==p.paymentId ||
      item.state!=='received' || item.asset!==p.initialAsset)throw Error('未核对到本人的收款记录')
    const netAmount=item.refund?item.amount:unreturned(item)
    if(netAmount==='0')throw Error('该收款已全额退回，不能按原单填入划转数量')
    payment.value={...item,netAmount}
  }catch(e){paymentError.value=e.message}
})
const hasDebt=computed(()=>Object.values(p.data.marginAccounts||{}).some(m=>Object.values(m.assets||{}).some(x=>x.owed && x.owed!=='0')))
const mode = ref((p.data.sandbox ? ['transfer'] : ['transfer','withdraw']).includes(p.initial) ? p.initial : 'deposit'),
  network = ref('TRC20'),
  depositCoin = ref('USDT'),
  showCode = ref(false), showRecent = ref(false),
  txid = ref(''), verifyError=ref(''),
  busy = ref(false),
  preview = ref(false),
  from = ref((['spot','funding','futures',...venueSymbols.margin.map(s=>'margin:'+s)].includes(p.fromWallet) && p.toWallet!==p.fromWallet) ? p.fromWallet : p.toWallet==='funding'?'spot':'funding'),
  to = ref(p.toWallet || 'spot'),
  asset = ref(transferAssets(from.value, to.value).includes(p.initialAsset) ? p.initialAsset : 'USDT'),
  qty = ref('')
const networkNames = Object.fromEntries(
  Object.entries(depositNetworks).map(([code, item]) => [code, item.name])
)
const native = computed(() => depositCoin.value !== 'USDT'),
  held = computed(() => p.data.networkHolds?.[network.value] != null),
  historyRevision = ref(0)
watch(txid,()=>{verifyError.value=''})
watch([network, depositCoin, () => p.data.user.id, held], () => {
  txid.value = ''; showCode.value=false
})
const wallets = ['funding', 'spot', 'futures', ...venueSymbols.margin.map(s=>'margin:'+s)],
  names = Object.fromEntries(wallets.map((w) => [w, walletName(w)]))
const dest = computed(() => wallets.filter((w) => w !== from.value)),
  assets = computed(() => transferAssets(from.value, to.value))
watch(from, () => {
  if (!dest.value.includes(to.value)) to.value = dest.value[0]
})
watch(assets, (a) => {
  if (!a.includes(asset.value)) asset.value = a[0]
})
const address = computed(() => p.data.addresses.find((a) => a.network === network.value)?.address)
function chooseCoin(code) {
  if (depositCoin.value === code || busy.value) return
  depositCoin.value = code
  if (!coinNetworks[code].includes(network.value)) network.value = coinNetworks[code][0]
  txid.value = ''
}
function tradeFunds(code) {
  depositCoin.value=code
  toSpot()
}
const claimAssets=()=>runBusy(busy,async()=>{
  const expected=p.data.sandbox.trading
  const result=await command({kind:'sandbox_trade_assets'})
  await refresh()
  if(!result?.claimed || !result.id || !Array.isArray(result.assets) ||
      expected.assets.length!==result.assets.length || !result.assets.every((x,i)=>x.asset===expected.assets[i].asset&&x.amount===expected.assets[i].amount))
    throw Error('请刷新钱包核对测试币到账记录')
  toast('四种测试币已转入资金账户')
})
function toFutures() {
  from.value='funding'
  to.value='futures'
  asset.value='USDT'
  qty.value=''
  mode.value='transfer'
}
function toSpot() {
  from.value = 'funding'
  to.value = 'spot'
  asset.value = depositCoin.value
  qty.value = ''
  mode.value = 'transfer'
}
function copy() {
  uni.setClipboardData({ data: address.value })
}
const allocate = () =>
  runBusy(busy, async () => {
    await command({ kind: 'address', network: network.value })
    await refresh()
  })
function inquiryKey(){
  const key=depositCheckKey(network.value,depositCoin.value,txid.value)
  if(!key)verifyError.value=network.value==='SOL'?'请核对完整的 Solana 交易签名':'请输入完整的 64 位十六进制交易哈希'
  return key
}
function inquiry(){
  const key=inquiryKey()
  if(key)contactReceipt(key)
}
const verify = () =>
  runBusy(busy, async () => {
    const owner=p.data.user.id
    const lookup=checkParts(inquiryKey())
    if(!lookup)return
    const hash=txid.value
    const current=()=>owner===p.data?.user.id && lookup.asset===depositCoin.value && lookup.network===network.value && txid.value===hash
    verifyError.value=''
    let r
    try{
      r=await request('/deposits/verify','POST',lookup)
    }catch(e){
      if(current())verifyError.value=e.message || '暂未完成核验，可以查询入账记录'
      return
    }
    if(!current())return
    historyRevision.value++
    toast(
      r.recorded
        ? r.new
          ? '已入账 ' + r.amount + ' ' + r.asset
          : '原币尾数已累计'
        : r.new
          ? '充值核验通过，已到账'
          : '此笔转账已经核验'
    )
    await refresh()
  })
const lastTransfer=ref(null)
watch([asset,from],()=>{if(payment.value)qty.value=''})
const transfer = () =>
  runBusy(busy, async () => {
    const owner=p.data.user.id
    const receipt=await command({
      kind: 'transfer',
      from: from.value,
      to: to.value,
      asset: asset.value,
      quantity: qty.value
    })
    await refresh()
    preview.value = false
    qty.value = ''
    lastTransfer.value={owner,id:receipt.id}
    toast('划转已完成')
  })
</script>
<style scoped>
.verify-tools{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:8px;margin-top:9px}
.verify-tools .btn{width:100%;margin:0;padding-inline:6px}
.hash-note,.verify-error{margin-top:6px;line-height:1.5;overflow-wrap:anywhere}
.wallet-amounts {display:flex;flex-direction:column;align-items:flex-end;gap:4px;min-width:0;overflow-wrap:anywhere}
.wallet-amounts .text-btn {margin:0;padding:0;line-height:1.4;max-width:100%;text-align:right}
.wallet-amounts .open-reserves {color:#966300;font-size:12px}
.address-tools {display:flex; align-items:center; gap:6px; flex-wrap:wrap;}
.address-tools .chip {margin:0;}
.sandbox-trading {margin:10px 0;display:grid;gap:9px;font-size:13px}
.bundle-coin {display:grid;grid-template-columns:1fr 1.3fr auto;gap:10px;align-items:center;border-top:1px solid #eef0f3;padding-top:8px}
.bundle-coin .numeric {text-align:right;overflow-wrap:anywhere;min-width:0}
.bundle-coin .numeric:last-child {grid-column:2/-1}
.bundle-coin .text-btn {padding:4px 0}
.deposit-coins {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.address {
  display: block;
  overflow-wrap: anywhere;
  font-family: monospace;
  font-size: 15px;
  margin: 7px 0 10px;
}
</style>
