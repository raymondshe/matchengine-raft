<template>
  <view class="condition-legs">
    <view class="choices section-gap">
      <button
        v-for="(label, k) in conditionModes"
        :key="k"
        :class="['chip', { on: draft.mode === k }]"
        @click="setMode(k)"
      >
        {{ label }}
      </button>
    </view>
    <view v-for="key in conditionKeys(draft.mode)" :key="key" class="condition-leg">
      <view class="section-head"
        ><text class="strong">{{ legNames[key] }}</text
        ><text class="tiny muted">{{ draft[key].trailing ? (side==='buy'?'从最低成交价反弹':'从最高成交价回撤') : (above(key)?'高于':'低于')+referenceLabel }}</text></view
      >
      <view class="choices">
        <button
          v-for="kind in executions(key)"
          :key="kind"
          :class="['chip', { on: draft[key].execution === kind }]"
          @click="setExecution(key,kind)"
        >
          {{ executionNames[kind] }}
        </button>
      </view>
      <view v-if="draft[key].execution!=='maker' && trailRange(trailingFilter,side,key)" class="trailing-method">
        <view class="choices">
          <button class="chip" :class="{on:!draft[key].trailing}" :aria-pressed="!draft[key].trailing" @click="draft[key].trailing=false">固定触发</button>
          <button class="chip" :class="{on:draft[key].trailing}" :aria-pressed="draft[key].trailing" @click="draft[key].trailing=true">跟踪触发</button>
        </view>
        <label v-if="draft[key].trailing" class="form-row"><text class="label">回调幅度</text>
          <view class="field"><input v-model="draft[key].callbackRate" class="trailing-rate" type="digit" :placeholder="rateRange(key)"/><text class="field-unit">%</text></view>
          <text class="tiny muted">可选 {{rateRange(key)}}。留空激活价时，从下一笔本站成交开始跟踪。</text>
        </label>
      </view>
      <template v-if="pegEnabled && draft[key].execution!=='market'">
        <SpotPegPicker :mode="draft[key].pegMode" v-model:rank="draft[key].pegRank" :policy="draft[key].execution==='maker'?'POST_ONLY':undefined" @update:mode="mode=>setPeg(key,mode)"/>
        <template v-if="draft[key].pegMode">
          <text class="tiny muted block">{{ draft[key].execution==='maker'?'只挂单入簿时按同侧盘口取价。':'达到条件时读取所选盘口档位。' }}</text>
          <label class="form-row"><text class="label">指定报价（选填）</text><view class="field"><input v-model="draft[key].nominal" type="digit" placeholder="USDT"/><text class="field-unit">USDT</text></view></label>
          <text class="tiny muted block">指定报价用于价格校验。实际委托价取自所选盘口档位。</text>
        </template>
      </template>
      <view v-for="field in conditionFields(draft[key])" :key="field" class="form-row">
        <view class="row-between"
          ><text class="label">{{ fieldLabel(key, field) }}</text
          ><button
            class="text-btn"
            :disabled="!canPick"
            @click="$emit('pick', { key, field, label: fieldLabel(key, field) })"
          >
            图上取价
          </button></view
        >
        <view class="field"
          ><input
            v-model="draft[key][field]"
            :class="'input-' + key + '-' + field"
            type="digit"
            :placeholder="fieldLabel(key, field)"
          /><text class="field-unit">USDT</text></view
        >
      </view>
      <view v-if="draft[key].execution === 'limit'" class="choices">
        <button
          v-for="v in policies(draft[key])"
          :key="v"
          :class="['chip', { on: draft[key].timeInForce === v }]"
          @click="draft[key].timeInForce = v"
        >
          {{ v }}
        </button>
      </view>
    </view>
  </view>
</template>
<script setup>
import SpotPegPicker from '../chart/SpotPegPicker.vue'
import {trailRange,trailPercent} from '../../utils/spotTrailing.js'
import {pegPolicyAllowed} from '../../utils/spotPeg.js'
import {
  legNames,
  executionNames,
  conditionKeys,
  conditionFields,
  conditionModes
} from '../../utils/spotConditions.js'
const p = defineProps({ draft: Object, side: String, referenceLabel: String, canPick: Boolean, pegEnabled:Boolean, trailingFilter:Object })
defineEmits(['pick'])
const above = (k) => (p.side === 'sell') === (k === 'takeProfit')
function rateRange(key){
  const r=trailRange(p.trailingFilter,p.side,key)
  return r?trailPercent(r.min)+'% 至 '+trailPercent(r.max)+'%':''
}
const executions = (k) =>
  k === 'takeProfit' && p.draft.mode === 'oco' ? ['maker', 'limit', 'market'] : ['limit', 'market']
const policies=leg=>['GTC','IOC','FOK'].filter(key=>!leg.pegMode || pegPolicyAllowed(leg.pegMode,key))
function setPeg(key,mode){
  const leg=p.draft[key];leg.pegMode=mode
  if(mode && !pegPolicyAllowed(mode,leg.timeInForce))leg.timeInForce='GTC'
}
function setExecution(key,kind){
  const leg=p.draft[key];leg.execution=kind
  if(kind==='maker')leg.trailing=false
  if(kind==='market' || (kind==='maker' && leg.pegMode==='MARKET_PEG'))setPeg(key,'')
}
function setMode(k) {
  p.draft.mode = k
  if (k === 'takeProfit' && p.draft.takeProfit.execution === 'maker') p.draft.takeProfit.execution = 'limit'
}
function fieldLabel(k, f) {
  return (
    legNames[k] +
    (f === 'trigger' ? (p.draft[k].trailing?'激活价（选填）':'触发价') : { maker: '挂单价', limit: '限价', market: '保护价' }[p.draft[k].execution])
  )
}
</script>
<style scoped>
.choices {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
  align-items: center;
}
.condition-leg {
  padding: 12px 0;
  border-bottom: 1px solid #e7eaf0;
}
.condition-leg .section-head {
  margin-bottom: 8px;
}
.condition-leg .form-row {
  margin: 8px 0;
}
</style>
