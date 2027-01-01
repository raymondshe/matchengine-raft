<template>
  <view class="exit-editor">
    <view class="editor-head"
      ><text class="strong">{{ symbol }}/USDT · {{ lot.side === 'long' ? '多仓' : '空仓' }}</text
      ><text>当前可平 {{ fmt(lot.closeable) }} {{ symbol }}</text></view
    >
    <view v-if="pending" class="exit-review">
      <text class="strong">正在核对原条件单</text>
      <text>操作编号 {{ pending.nonce }}</text>
      <button class="chip exit-lookup" :disabled="busy" @click="lookup">查询提交结果</button>
      <button v-if="unseen" class="chip" :disabled="busy" @click="retry">用原编号重试</button>
    </view>
    <template v-else-if="!review">
      <text class="field-label">触发依据</text>
      <view class="options"
        ><button
          v-for="source in ['mark', 'contract']"
          :key="source"
          :class="{ picked: draft.workingType === source }"
          @click="draft.workingType = source"
        >
          {{ source === 'mark' ? '标记价' : '最新成交价' }}
        </button></view
      >
      <text class="quote">{{ exitSource(draft.workingType) }} {{ fmt(reference?.price) }} USDT</text>
      <view v-if="!isTrailing && validProtectionRule(info.exitPriceProtection)" class="spread-choice">
        <button class="chip spread-toggle" :aria-pressed="draft.priceProtect" @click="draft.priceProtect=!draft.priceProtect">{{draft.priceProtect?'☑':'□'}}　价差保护 · {{percentLimit(info.exitPriceProtection)}}</button>
        <text v-if="draft.priceProtect" class="quote">标记价与成交价的价差超限时继续等待。价格仍满足止盈或止损且价差回到阈值内时提交平仓。</text>
      </view>
      <view v-if="isTrailing" class="exit-leg">
        <view class="leg-head"><text class="strong">激活价</text><button class="chip pick-exit-price" @click="$emit('pick', 'activation')">图上取价</button></view>
        <view class="price-field"><text>{{ lot.side === 'long' ? '上涨至' : '下跌至' }}</text>
          <input v-model="draft.activationPrice" class="trail-activation" type="digit" aria-label="跟踪激活价" placeholder="留空立即激活" /><text>USDT</text></view>
        <text class="field-label">回调率</text>
        <view class="price-field"><text>{{ lot.side === 'long' ? '从高点回落' : '从低点反弹' }}</text>
          <input v-model="draft.callbackRate" class="trail-rate" type="digit" aria-label="回调率" placeholder="0.1 至 20" /><text>%</text></view>
        <view class="options"><button v-for="rate in ['0.5','1','2','5']" :key="rate" :class="{picked:draft.callbackRate===rate}" @click="draft.callbackRate=rate">{{ rate }}%</button></view>
      </view>
      <template v-else><view v-for="[key, label] in exitLegs" :key="key" class="exit-leg" :data-leg="key">
        <view class="leg-head"
          ><text class="strong" :class="key === 'takeProfit' ? 'up' : 'down'">{{ label }}</text
          ><view class="target-actions">
            <button class="chip target-toggle" :class="{active:editing===key}" @click="editing=editing===key?'':key">{{editing===key?'收起试算':(draft[key].estimate||draft[key].priorTarget)?'重新试算':'按盈亏'}}</button>
            <button v-if="draft[key].priorTarget" class="chip keep-target-price" @click="keepPrice(key)">沿用价格</button>
            <button v-else-if="!draft[key].estimate" class="chip pick-exit-price" @click="$emit('pick', key)">图上取价</button>
            <button v-else class="chip target-manual" @click="removeTarget(key)">手动改价</button>
          </view></view>
        <ExitTarget v-if="editing===key" :leg="key" :label="label" :draft="draft" :info="info" :owner="owner" :symbol="symbol" :fresh="fresh" @cancel="editing=''" @apply="applyTarget(key,$event)"/>
        <view v-else-if="draft[key].priorTarget" class="applied-target prior-target">
          <text>原{{targetText(draft[key].priorTarget)}} · 触发价 {{draft[key].trigger}} USDT</text>
          <text>重新试算会按当前持仓定价。沿用价格后按手动触发价修改。</text>
        </view>
        <view v-else-if="draft[key].estimate" class="applied-target">
          <view class="leg-head"><text>触发价 {{aboveReference(lot.side,key)?'≥':'≤'}}</text><text class="strong">{{draft[key].trigger}} USDT</text></view>
          <text>{{targetText(draft[key].estimate.terms)}} · 保护市价</text>
          <text v-if="targetIssue(draft[key].estimate,draft,info,key)" class="down">{{targetIssue(draft[key].estimate,draft,info,key)}}</text>
          <text v-else>预估净盈亏 {{draft[key].estimate.terms.net}} USDT · {{remaining(draft[key].estimate.terms)}} 秒内确认</text>
        </view>
        <view v-else class="price-field"
          ><text>触发价 {{ aboveReference(lot.side, key) ? '≥' : '≤' }}</text
          ><input
            class="trigger-input"
            v-model="draft[key].trigger"
            type="digit"
            :aria-label="label + '触发价'"
            placeholder="选填"
          /><text>USDT</text></view
        >
        <view v-if="editing!==key && !draft[key].priorTarget && !draft[key].estimate && (draft[key].trigger || draft[key].price)" class="leg-order">
          <view class="options"
            ><button
              :class="{ picked: draft[key].execution === 'market' }"
              @click="draft[key].execution = 'market'"
            >
              保护市价</button
            ><button
              :class="{ picked: draft[key].execution === 'limit' }"
              @click="draft[key].execution = 'limit'"
            >
              限价
            </button></view
          >
          <PriceMatchPicker v-if="draft[key].execution==='limit'" v-model="draft[key].priceMatch"/>
          <text v-if="draft[key].execution==='limit' && draft[key].priceMatch" class="quote">触发时取本站盘口。指定档位不足时，此条件失效，仓位保留。</text>
          <view v-if="draft[key].execution === 'limit' && !draft[key].priceMatch" class="price-field"
            ><text>委托价</text
            ><input
              class="exit-limit"
              v-model="draft[key].price"
              type="digit"
              :aria-label="label + '委托价'"
              placeholder="0.01"
            /><text>USDT</text></view
          >
          <view v-if="draft[key].execution === 'limit'" class="options" :aria-label="label + '委托有效方式'">
            <button v-for="(name,policy) in exitPolicies" :key="policy" :class="{picked:draft[key].timeInForce===policy}" @click="draft[key].timeInForce=policy">{{ policy }}</button>
          </view>
          <text v-if="draft[key].execution === 'limit'" class="quote">{{ exitPolicies[draft[key].timeInForce] }}</text>
        </view>
      </view>
      </template>
      <text class="field-label">平仓数量</text>
      <view class="options"
        ><button :class="{ picked: draft.sizeMode === 'all' }" @click="draft.sizeMode = 'all'">
          全部可平</button
        ><button :class="{ picked: draft.sizeMode === 'fixed' }" @click="draft.sizeMode = 'fixed'">
          固定数量
        </button></view
      >
      <view v-if="draft.sizeMode === 'fixed'" class="price-field"
        ><text>最多</text
        ><input
          v-model="draft.quantity"
          class="exit-quantity"
          type="digit"
          aria-label="固定平仓数量"
          placeholder="0.0001"
        /><text>{{ symbol }}</text></view
      >
      <view v-if="draft.sizeMode === 'fixed'" class="options">
        <button v-for="n in [25,50,75,100]" :key="n" :disabled="!closeFraction(lot.closeable,n)" @click="draft.quantity=closeFraction(lot.closeable,n)">{{ n }}%</button>
      </view>
      <view v-if="info.exitCoverage" class="follow-position">
        <text class="label">对手换手后的保护范围</text>
        <view class="options">
          <button class="follow-exposure" :aria-pressed="draft.followPosition" :class="{picked:draft.followPosition}" @click="draft.followPosition=true">继续保护持仓</button>
          <button :aria-pressed="!draft.followPosition" :class="{picked:!draft.followPosition}" @click="draft.followPosition=false">仅此仓位编号</button>
        </view>
        <text class="quote">{{draft.followPosition?'固定数量先留在原仓，超出原仓余量的部分随持仓换手。':'对手换手产生新仓位编号后，该部分需重新设置保护。'}}</text>
      </view>
      <PreventionChoice v-model="draft.selfTradePreventionMode" venue="perp"/>
    </template>
    <view v-else class="exit-review">
      <text class="small">{{ feeRatesText(info.feeSchedule) }} · 平仓成交后以 USDT 扣费</text>
      <text class="small">自成交保护 · {{ preventionNames[review.selfTradePreventionMode] }}</text>
      <text class="strong">核对{{ draft.replace ? '修改后的' : '所选' }}触发条件</text>
      <text
        >{{ exitSource(review.workingType) }} ·
        {{
          review.quantity ? '最多 ' + fmt(review.quantity) + ' ' + symbol : '触发时全部可平数量'
        }}</text
      >
      <text v-if="review.priceProtect" class="small spread-review">触发价差上限 {{percentLimit(info.exitPriceProtection)}} · 规则版本 {{review.ruleRevision}}</text>
      <text v-else-if="review.previousProtectionRevision" class="small">确认后关闭原委托的价差保护。</text>
      <text v-if="info.exitCoverage" class="small follow-review">{{review.followPosition?'对手换手后继续保护，多次接续合计受本次授权数量限制。':'仅保护此仓位编号。'}}</text>
      <text v-if="draft.replace && draft.expectedDelegated && draft.expectedDelegated!=='0'" class="small">本次仅修改当前仓位，已接续的其他仓位保留原授权。</text>
      <template v-if="isTrailing">
        <text>{{ review.activationPrice ? '激活价 '+fmt(review.activationPrice)+' USDT' : '立即激活' }}</text>
        <text>{{ lot.side === 'long' ? '从跟踪高点回落' : '从跟踪低点反弹' }} {{ review.callbackRate }}% 后按保护市价平仓</text>
        <text v-if="review.replace" class="small">确认后从新条件的激活时点重新跟踪。</text>
      </template>
      <view v-for="[key, label] in (isTrailing ? [] : exitLegs)" :key="key"
        ><text v-if="review[key]"
          >{{ label }} {{ aboveReference(lot.side, key) ? '≥' : '≤' }} {{ fmt(review[key].trigger) }} ·
          {{ exitExecutionLabel(review[key]) }}</text>
        <view v-if="review.triggerEstimates?.[key]" class="target-review">
          <text>{{targetText(review.triggerEstimates[key].terms)}} · {{review.triggerEstimates[key].terms.quantity}} {{symbol}}</text>
          <text>预估净盈亏 {{review.triggerEstimates[key].terms.net}} USDT，已扣吃单费 {{review.triggerEstimates[key].terms.exitFee}} USDT</text>
          <text class="down" v-if="targetIssue(review.triggerEstimates[key],draft,info,key)">{{targetIssue(review.triggerEstimates[key],draft,info,key)}}</text>
          <text v-else>请在 {{remaining(review.triggerEstimates[key].terms)}} 秒内确认</text>
        </view>
      </view>
      <text v-if="review.triggerEstimates" class="small">按触发价一次成交试算，不含开仓费、资金费及折扣。确认后触发价固定，实际可平量与成交价可能变化。</text>
      <text class="tiny muted">仓位 {{ lot.id }}</text>
    </view>
    <text class="exit-help"
      >{{ isTrailing ? '激活后，服务器按所选行情持续跟踪。' : '同一仓位的止盈或止损先触发时，另一侧同时失效。' }}系统按当时的可平量提交只减仓单，已有平仓挂单优先占量。保护市价在本站标记价上下
      10% 内撮合，未成交余量撤回。</text
    >
    <text v-if="!fresh" class="down block small">标记价待更新</text>
    <text v-if="error || requestError" class="down block small exit-error">{{ error || requestError }}</text>
    <view v-if="!pending" class="footer"
      ><button
        v-if="review"
        class="chip"
        :disabled="busy"
        @click="edit"
      >
        返回修改</button
      ><button class="btn primary exit-submit" :disabled="busy || !fresh || info.frozen || !!editing" @click="submit">
        {{ busy ? '正在提交' : editing ? '请先填价或取消试算' : review ? '确认设置' : '核对条件' }}
      </button></view
    >
  </view>
</template>
<script setup>
import ExitTarget from './ExitTarget.vue'
import { targetIssue, targetReceipt, targetText } from '../../utils/exitTargets.js'
import { validProtectionRule,percentLimit } from '../../utils/exitProtection.js'
import PreventionChoice from '../platform/PreventionChoice.vue'
import PriceMatchPicker from './PriceMatchPicker.vue'
import { exitExecutionLabel } from '../../utils/positionExits.js'
import {validFeeRates,feeRatesText} from '../../utils/tradeFees.js'
import {preventionNames} from '../../utils/selfTrade.js'
import { computed, ref } from 'vue'
import { closeFraction, exitPolicies, exitLegs, exitSource, aboveReference, exitCommand } from '../../utils/positionExits.js'
import { formatTradeAmount as fmt } from '../../utils/tradeActivity.js'
import { positionExitReceipt } from '../../services/platform.js'
import { useConditionCommand } from '../../services/conditionCommand.js'
const p = defineProps({
    draft: { type: Object, required: true },
    info: { type: Object, required: true },
    symbol: String,
    owner: String,
    fresh: Boolean
  }),
  emit = defineEmits(['pick', 'saved', 'refresh'])
const lot = computed(() => p.info.selected),
  isTrailing = computed(() => p.draft.strategy === 'trailing'),
  reference = computed(() => (p.draft.workingType === 'mark' ? p.info.mark : p.info.lastTrade))
const editing = ref('')
const remaining = t => Math.max(0,Math.min(120,Math.ceil((t.expiresMs-p.info.serverTime)/1000)))
function keepPrice(key) {
  delete p.draft[key].priorTarget
  error.value=''
  editing.value=''
}
function removeTarget(key) {
  delete p.draft[key].estimate
  p.draft[key].trigger=''
  error.value=''
  editing.value=''
}
function applyTarget(key, estimate) {
  if (editing.value !== key || targetIssue(estimate,p.draft,p.info,key)) return
  delete p.draft[key].priorTarget
  Object.assign(p.draft[key],{ trigger:estimate.terms.trigger, execution:'market', price:'', priceMatch:'', timeInForce:'GTC', estimate })
  error.value=''
  editing.value=''
}
const error = ref(''),
  review = ref(null)
const { pending, busy, unseen, error:requestError, submit:send, lookup, retry } = useConditionCommand(
  computed(() => p.owner), computed(() => ['position-exit', p.draft.contract, p.draft.strategy]),
  item => { if (item.contract === p.draft.contract && item.strategy === p.draft.strategy) emit('saved', item.contract) },
  positionExitReceipt,
  (item,body)=>targetReceipt(item,body) && item.contract===body.contract && item.strategy===(body.strategy==='trailing'?'trailing':'fixed') &&
    (body.priceProtect ? item.exitProtection?.revision===body.ruleRevision : !item.exitProtection) &&
    (!body.followPosition || (item.followPosition===true && /^[a-f0-9]{64}$/.test(item.coverageTerms)))
)
function edit() {
  review.value = null
  error.value = ''
}
async function submit() {
  if (busy.value || !p.fresh || editing.value) return
  try {
    const body = exitCommand(p.draft, p.info, p.symbol)
    if(!validFeeRates(p.info.feeSchedule))throw Error('交易费率尚未同步，请刷新持仓')
    body.feeRevision=p.info.feeSchedule.revision
    if (!review.value || JSON.stringify(body) !== JSON.stringify(review.value)) {
      error.value = ''
      review.value = body
      return
    }
    await send(body)
    if (requestError.value && !pending.value) {
      review.value = null
      emit('refresh')
    }
  } catch (e) {
    error.value = e.message
    review.value = null
    emit('refresh')
  }
}
</script>
<style scoped>
.target-actions {display:flex; gap:5px; align-items:center}
.target-actions button {font-size:12px; margin:0; min-height:29px; padding:4px 8px; border-radius:5px}
.target-actions .target-toggle {background:#fff5cd; color:#795805}
.target-actions .active {box-shadow:inset 0 0 0 1px #e8c556}
.applied-target,.target-review {font-size:12px; color:#556571; line-height:1.6; overflow-wrap:anywhere; margin-top:5px; padding:7px 8px; background:#f6f8fa; border-radius:5px}
.applied-target>text,.target-review>text {display:block}
.applied-target .strong {color:#1d2b35; font-size:14px}
.target-review {background:white}
.exit-editor {
  font-size: 13px;
  color: #26353f;
  font-variant-numeric: tabular-nums;
}
.editor-head,
.leg-head,
.price-field,
.footer {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
}
.editor-head > :last-child,
.quote,
.exit-help {
  font-size: 11px;
  color: #667780;
}
.quote,
.exit-help,
.field-label {
  display: block;
}
.field-label {
  font-weight: 600;
  margin: 13px 0 5px;
}
.options {
  display: flex;
  gap: 5px;
}
.options button {
  font-size: 12px;
  min-height: 30px;
  border-radius: 5px;
  background: #f3f5f6;
  padding: 4px 10px;
  color: #52616b;
}
.options .picked {
  background: #fff3c9;
  color: #735714;
  box-shadow: inset 0 0 0 1px #ead38e;
}
.quote {
  padding: 5px 0;
}
.exit-leg {
  border-top: 1px solid #e6eaed;
  padding: 8px 0;
}
.price-field {
  border: 1px solid #dbe1e4;
  border-radius: 5px;
  min-height: 33px;
  padding: 3px 8px;
  margin: 5px 0;
  font-size: 12px;
}
.price-field input {
  flex: 1;
  min-width: 0;
  text-align: right;
  font-size: 14px;
}
.price-field > text {
  color: #596b76;
}
.leg-order {
  padding: 3px 0;
}
.exit-help {
  line-height: 1.55;
  margin: 9px 0;
}
.footer {
  margin-top: 10px;
}
.exit-submit {
  flex: 1;
}
.exit-review {
  display: grid;
  gap: 5px;
  background: #f5f7f8;
  padding: 13px;
  border-radius: 7px;
  margin-top: 11px;
}
.exit-review .tiny {
  overflow-wrap: anywhere;
}
</style>
