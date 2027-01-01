<template>
  <view class="xlan-page">
    <view class="panel pad">
      <view class="section-head">
        <view class="row gap8"><Coin code="XLAN" :size="28"/><text class="h2">星澜币 XLAN</text></view>
        <button class="text-btn xlan-rules" @click="rules=true">使用规则</button>
      </view>
      <text class="small muted">资金账户可用</text>
      <text class="numeric block xlan-balance">{{info?.available ?? '—'}}</text>
      <view v-if="info?.locked && info.locked!=='0'" class="line small"><text>奖励池冻结 {{info.locked}}</text><text>持有合计 {{info.total}}</text></view>
      <view class="totals">
        <view><text class="small muted">累计获得</text><text class="numeric block">{{info?.earned ?? '—'}}</text></view>
        <view><text class="small muted">累计抵扣销毁</text><text class="numeric block">{{info?.spent ?? '—'}}</text></view>
      </view>
      <text class="small muted block">可抵扣手续费、参与奖励池和持币空投。不可交易、转出或充提，不计入估值。</text>
      <button class="btn wide xlan-launch section-gap" @click="livePage('launch')">XLAN 奖励池 · 投入与赎回 ›</button>
      <button class="text-btn small xlan-invite" @click="livePage('invite')">邀请好友 · 持币提升返佣比例 ›</button>
      <view class="line rate-hint">
        <button class="text-btn small xlan-vip" @click="livePage('vip')">VIP 等级与返费 ›</button>
        <button class="text-btn small xlan-drops" @click="livePage('drops')">持币空投 ›</button>
      </view>
    </view>
    <view v-if="info" class="panel pad">
      <view class="section-head"><text class="h3">手续费设置</text><button class="text-btn small open-fee-costs" @click="livePage('feeCosts')">手续费账单 ›</button></view>
      <view v-if="uniform(info)" class="modes">
        <button v-for="(label,key) in xlanModes" :key="key" :aria-pressed="key===info.mode"
          :class="['mode','xlan-'+key,{selected:key===info.mode}]" :disabled="busy || profile.user.frozen" @click="choose(key)">{{label}}</button>
      </view>
      <text v-if="uniform(info)" class="small block">{{xlanNotes[info.mode]}}</text>
      <XlanLimits v-if="info.budget" :info="info" :busy="busy" :frozen="profile.user.frozen" :bnb="bnbScope" @submit="commit"/>
      <text v-if="notice" class="up block small limits-success">{{notice}}</text>
      <view class="line rate-hint">
        <text class="small muted">{{hasFees?'挂单、吃单按各市场费率结算':'当前新委托均免手续费，不产生权益'}}</text>
        <button class="text-btn small xlan-rates" @click="rates=true">查看费率</button>
      </view>
      <view v-if="info.bnb?.enabled || info.bnb?.futures?.enabled" class="notice">
        <text class="small">已启用{{bnbScope}} BNB 抵扣。该市场优先按 BNB 规则处理，即使 BNB 不足也不叠加 XLAN。</text>
        <button class="text-btn small" @click="livePage('bnbFees')">管理 BNB</button>
      </view>
    </view>
    <view class="panel pad">
      <view class="section-head"><text class="h3">{{filter?'指定凭证':'权益明细'}}</text>
        <view class="row gap12">
          <button v-if="filter" class="text-btn" :disabled="busy" @click="clear">显示全部</button>
          <button class="text-btn" :disabled="busy" @click="load()">刷新</button>
        </view>
      </view>
      <text v-if="error" class="small down block">{{error}}</text>
      <text v-else-if="!rows.length" class="small muted block">{{busy?'正在核对…':filter?'没有匹配的凭证':'开启后，有实收手续费的成交会在这里显示。'}}</text>
      <view v-for="r in rows" :key="r.id" class="xlan-entry">
        <view class="line"><text class="strong">{{r.symbol}}/USDT · {{accountSide(r.side,r.intent,r.wallet)}}</text>
          <text v-if="r.delta!=='0'" class="strong numeric" :class="{up:r.state==='earned'}">{{r.state==='earned'?'+':''}}{{r.delta}} XLAN</text>
          <text v-else class="small muted">{{xlanStates[r.state]}}</text>
        </view>
        <text class="tiny muted block">{{stamp(r.created*1000)}} · {{walletName(r.wallet)}} · 成交 #{{r.fill}}</text>
        <view class="line small"><text class="muted">原币扣费</text><text class="numeric">{{r.paid}} {{r.feeAsset}}</text></view>
        <view v-if="r.state==='spent'" class="line small"><text class="muted">资金账户返还</text><text class="numeric up">+{{r.refund}} {{r.feeAsset}}</text></view>
        <view v-if="expanded===r.id" class="proof small">
          <text class="block">成交时设置 · {{xlanModes[r.mode]}}</text>
          <view v-if="r.budget" class="limit-proof">
            <view class="line"><text class="muted">规则 #{{r.rulesRevision}}</text><text>{{r.limitedBy?limits[r.limitedBy]:xlanStates[r.state]}}</text></view>
            <view class="line"><text>成交前可用 / 保留</text><text class="numeric">{{r.budget.freeBefore}} / {{r.budget.reserve}}</text></view>
            <view v-if="r.budget.holding" class="holding-proof">
              <view class="line"><text>持币保护</text><text>{{holdingName(r.budget.holding.rule)}}</text></view>
              <view class="line"><text>当笔门槛 / 锁仓</text><text>{{r.budget.holding.floor}} / {{r.budget.holding.locked}} XLAN</text></view>
              <view class="line"><text>实际保留</text><text>{{r.budget.holding.keepFree}} XLAN</text></view>
            </view>
            <view class="line"><text>抵扣前可用额度</text><text class="numeric">{{r.budget.spendable}} XLAN</text></view>
            <view class="line"><text>当日已用 / 上限</text><text class="numeric">{{r.budget.usedAfter}} / {{r.budget.dailyLimit??'不限'}}</text></view>
            <text v-if="r.limitedBy && r.state==='earned'" class="muted block">额度不足以返还原币，本次改为累积。</text>
          </view>
          <text v-if="r.rate!=='0' && r.feeAsset!=='USDT'" class="block">每 {{r.feeAsset}} 按 {{r.rate}} USDT 折算</text>
          <text class="block">持有合计 {{r.balanceAfter}} XLAN</text>
          <text class="block muted">凭证编号</text><text class="block" selectable>{{r.id}}</text>
        </view>
        <view class="line">
          <button class="text-btn small xlan-detail" @click="expanded=expanded===r.id?'':r.id">{{expanded===r.id?'收起':'查看凭证'}}</button>
          <button class="text-btn small xlan-trade" @click="livePage('orders',{section:'executions',order:r.order})">原成交</button>
          <button class="text-btn small xlan-help" @click="contactReceipt({type:'xlan',id:r.id})">咨询客服</button>
        </view>
      </view>
      <button v-if="next" class="text-btn" :disabled="busy" @click="load(next)">更早明细</button>
    </view>
    <Sheet v-if="pending" title="确认手续费设置" @close="pending=null">
      <text class="h3 block">{{xlanModes[info.mode]}} → {{xlanModes[pending.mode]}}</text>
      <text class="block section-gap">{{xlanNotes[pending.mode]}}</text>
      <text class="small muted block section-gap">按下一笔成交时的设置生效，包括已挂出的委托。已启用 BNB 抵扣的市场优先使用 BNB 规则。</text>
      <button class="btn primary section-gap xlan-confirm" :disabled="busy" @click="save">确认{{xlanModes[pending.mode]}}</button>
    </Sheet>
    <Sheet v-if="rates && info" title="新委托成交费率" @close="rates=false">
      <view class="rule-text">
        <view v-for="venue in ['spot','perp']" :key="venue">
          <view class="market-rate small muted">
            <text>{{venue==='spot'?'现货和逐仓':'U 本位永续'}}</text><text>挂单</text><text>吃单</text>
          </view>
          <view v-for="m in markets[venue]" :key="m.symbol" class="market-rate numeric">
            <text>{{m.symbol}}/USDT</text><text>{{feePercent(m.makerPpm)}}</text><text>{{feePercent(m.takerPpm)}}</text>
          </view>
        </view>
        <text class="small muted">仅显示新委托的当前费率。历史委托按下单或改单时确认的版本结算，请在原成交查看实收金额。</text>
      </view>
    </Sheet>
    <Sheet v-if="rules" title="星澜币使用规则" @close="rules=false">
      <view class="rule-text">
        <text>奖励池里的 XLAN 仍计入 VIP、返佣等级和持币空投，投入期间不用于手续费抵扣。可随时赎回，到期自动解锁。</text>
        <text>按每笔实收手续费计算。1 XLAN 可抵扣折合 1 USDT 的手续费。持币空投按各期规则分配奖励，不消耗 XLAN。</text>
        <text>只累积模式按 5% 发放。自动抵扣最多返还 20%，余额不够时部分抵扣。无法抵扣时转为累积。同一笔成交只享受一种权益。</text>
        <text>例如实收 1 USDT，累积可得 0.05 XLAN。自动抵扣时若有 0.2 XLAN，可消耗这些余额，返还 0.2 USDT 到资金账户。</text>
        <text>非 USDT 手续费按成交前 90 秒内最近 12 个有效现货报价的均价折算。缺少行情时不结算权益。发放与返还向下取整，抵扣消耗向上取整至 8 位小数。</text>
        <text>三个市场可以分别设置。仅用资金账户可用余额中超出保留值的部分抵扣，保留值不会锁定资金。每日上限按北京时间跨市场合计，调整上限不会清零已用量。</text>
        <text v-if="info?.holdingLevels">持币保护只限制自动抵扣。自动跟随以每笔成交前总持有量已达到的最高档为准，档位为 {{info.holdingLevels.join('、')}} XLAN。选择固定门槛可提前保留。锁仓也计入，手动保留值和门槛取更严格的限制。VIP 等级还取决于近 30 天交易量及活动状态。</text>
        <text>BNB 设置优先。零手续费、资金费、借款利息、C2C 和链上费用不参与。达到累计发行上限后只可抵扣，销毁不恢复额度。</text>
        <view v-if="info" class="proof">
          <view v-for="(label,k) in supplyNames" :key="k" class="line small"><text>{{label}}</text><text class="numeric">{{info.supply[k]}} XLAN</text></view>
        </view>
      </view>
    </Sheet>
  </view>
</template>
<script setup>
import {computed, onBeforeUnmount, ref, watch} from 'vue'
import {command, profile, refresh, request, token, livePage, walletName, contactReceipt} from '../../services/platform.js'
import {xlanStates, xlanModes, xlanNotes, validXlanPage} from '../../utils/xlan.js'
import {accountSide} from '../../utils/accountChart.js'
import {useChartVisibility} from '../chart/navigation.js'
import {feePercent,validFeeRates} from '../../utils/tradeFees.js'
import {stamp} from '../../utils/format.js'
import Coin from '../Coin.vue'
import {holdingName} from '../../../shared/security/xlan-holding.js'
import XlanLimits from './XlanLimits.vue'
import {sameRules,uniform,limits} from '../../utils/xlanRules.js'
import Sheet from '../Sheet.vue'

const p=defineProps({reference:{type:String,default:''}})
const supplyNames={cap:'累计发行上限',issued:'累计发放',burned:'累计销毁',circulating:'当前流通'}
const info=ref(null),rows=ref([]),next=ref(null),filter=ref(p.reference),expanded=ref('')
const busy=ref(false),error=ref(''),pending=ref(null),rules=ref(false)
const rates=ref(false),notice=ref('')
const visible=useChartVisibility()
const wallet=computed(()=>profile.value?.wallets?.find(w=>w.wallet==='funding' && w.asset==='XLAN'))
const markets=computed(()=>({spot:info.value.markets.filter(m=>m.venue==='spot'),perp:info.value.markets.filter(m=>m.venue==='perp')}))
const hasFees=computed(()=>info.value?.markets.some(m=>m.makerPpm || m.takerPpm))
const bnbScope=computed(()=>[info.value?.bnb?.enabled?'现货和逐仓':'',info.value?.bnb?.futures?.enabled?'合约':''].filter(Boolean).join('、'))
let epoch=0
onBeforeUnmount(()=>{epoch++})
async function load(before) {
  const turn=++epoch,owner=profile.value?.user?.id,reference=filter.value
  busy.value=true
  error.value='';notice.value=''
  try {
    const parts=[]
    if(before)parts.push('before='+encodeURIComponent(before))
    if(reference)parts.push('reference='+encodeURIComponent(reference))
    const r=await request('/fees/xlan'+(parts.length?'?'+parts.join('&'):''))
    if(turn!==epoch || owner!==profile.value?.user?.id)return
    if(!validXlanPage(r,owner,reference) || !validMarkets(r.markets))throw Error('星澜币账本核对失败，请刷新')
    info.value=r
    rows.value=before?[...rows.value,...r.items]:r.items
    next.value=r.next
    if(!before) expanded.value=reference && r.items.length===1?r.items[0].id:''
  }catch(e){if(turn===epoch)error.value=e.message}
  finally{if(turn===epoch)busy.value=false}
}
function validMarkets(markets) {
  return Array.isArray(markets) && markets.length===8 && markets.every(m=>validFeeRates(m) &&
    ['spot','perp'].includes(m.venue) && ['BTC','ETH','SOL','BNB'].includes(m.symbol)) &&
    new Set(markets.map(m=>m.venue+'/'+m.symbol)).size===8
}
function clear(){filter.value='';rows.value=[];next.value=null;load()}
function choose(mode) {
  if(!busy.value && uniform(info.value) && mode!==info.value.mode)pending.value={mode,owner:info.value.owner,version:info.value.revision}
}
function save() {return commit(pending.value)}
async function commit(change) {
  if(!change || busy.value || change.owner!==profile.value?.user?.id || profile.value.user.frozen)return
  if(change.version!==info.value?.revision){pending.value=null;error.value='设置已变化，请重新核对';return}
  pending.value=null
  const turn=++epoch
  busy.value=true
  let message=''
  try {
    await command(change.body??{kind:'set_xlan_mode',mode:change.mode,expected:change.version})
  }catch(e){message=e.message}
  if(turn!==epoch || change.owner!==profile.value?.user?.id)return
  await load()
  if(change.owner!==profile.value?.user?.id)return
  const applied=change.rule?sameRules(info.value,change.rule):uniform(info.value)&&info.value?.mode===change.mode
  if(!error.value && applied)notice.value=message?'已从设置记录核实，规则生效中。':'设置已保存，从下一笔成交生效。'
  else if(!error.value)error.value=message||'未确认新设置，请刷新后核对'
  await refresh(false)
}
watch([token,()=>profile.value?.user?.id,visible],()=>{
  ++epoch
  info.value=null;rows.value=[];pending.value=null;next.value=null;expanded.value=''
  notice.value='';rates.value=false;busy.value=false
  if(visible.value && token.value && profile.value?.user?.id)load()
},{immediate:true})
watch(()=>info.value?.budget,(b,_,cleanup)=>{
  if(!b)return
  const reset=()=>{if(busy.value){timer=setTimeout(reset,1200);return}if(visible.value && token.value)load()}
  let timer=setTimeout(reset,Math.max(800,b.resetMs-b.serverMs+300))
  cleanup(()=>clearTimeout(timer))
})
// A background settlement or a trade can move XLAN while this page stays open.
watch([()=>wallet.value?.free,()=>wallet.value?.held],([free,held])=>{
  if(!visible.value || !info.value || busy.value || !wallet.value)return
  if(free!==info.value.available || held!==(info.value.locked??'0'))load()
})
</script>
<style scoped>
.xlan-page,.rule-text{display:grid;gap:10px;min-width:0;grid-template-columns:minmax(0,1fr)}
.xlan-page{line-height:1.55;overflow-wrap:anywhere}
.xlan-balance{font-weight:650;font-size:28px;line-height:1.35;margin:3px 0 12px}
.totals,.modes{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:8px;margin-bottom:10px}
.totals .numeric{font-size:16px;font-weight:600}
.totals>view+view{border-left:1px solid #ededee;padding-left:14px}
.modes{grid-template-columns:repeat(3,minmax(0,1fr));gap:4px;padding:3px;background:#f5f6f8;border-radius:6px}
.mode{display:flex;align-items:center;justify-content:center;text-align:center;border:1px solid transparent;line-height:32px;font-size:13px;margin:0;padding:0;border-radius:5px;color:#505965;background:transparent}
.mode:after{border:none}.mode.selected{color:#181a20;font-weight:650;background:white;border-color:#e9bc39}
.notice,.proof{background:#f7f8fa;padding:8px 10px;border-radius:6px;margin-top:8px}
.xlan-entry{padding:11px 0 6px;border-top:1px solid #eaecf0}.xlan-entry:last-child{padding-bottom:0}
.line{display:flex;justify-content:space-between;align-items:center;gap:8px;flex-wrap:wrap}
.line .text-btn,.notice .text-btn{margin:0;min-height:32px;padding:0}
.line.small{margin-top:4px}.rule-text{font-size:14px;line-height:1.65}
.rate-hint{margin-top:5px;gap:3px}
.market-rate{display:grid;grid-template-columns:1.35fr 1fr 1fr;align-items:center;min-height:32px;border-bottom:1px solid #f1f2f4}
.market-rate>text+text{text-align:right}
.limit-proof{border-block:1px solid #e7eaef;margin:5px 0;padding:5px 0;line-height:1.85}
</style>
