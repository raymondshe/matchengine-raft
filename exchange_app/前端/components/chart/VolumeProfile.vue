<template>
  <view class="volume-profile">
    <view class="row-between"><text class="strong">{{ symbol }}</text>
      <button class="text-btn" @click="emit('refresh')">刷新快照</button></view>
    <view class="options profile-periods">
      <button v-for="r in ranges" :key="r.id" class="chip" :class="{on:period===r.id}"
        :aria-pressed="period===r.id" @click="period=r.id">{{ r.label }}</button>
    </view>
    <text class="tiny muted block">{{ stamp(range.from) }} 至 {{ stamp(range.to) }} · {{ zoneName(zone) }}</text>
    <view class="row-between controls"><text class="small">最多价档</text><view class="options">
      <button v-for="n in profileRows" :key="n" class="chip" :class="{on:count===n}" @click="count=n">{{ n }}</button>
    </view></view>
    <view class="row-between controls"><text class="small">统计依据</text><view class="options">
      <button class="chip" :class="{on:metric==='base'}" @click="metric='base'">成交量</button>
      <button class="chip" :class="{on:metric==='quote'}" @click="metric='quote'">成交额</button>
    </view></view>
    <view class="row-between controls"><text class="small">价值区目标</text><view class="options">
      <button v-for="n in areaTargets" :key="n" class="chip" :class="{on:target===n}" @click="target=n">{{ n }}%</button>
    </view></view>
    <view v-if="error" role="alert" class="profile-status"><text>{{ error }}</text>
      <button class="text-btn" @click="resume">重试本页</button></view>
    <text v-else-if="!complete" class="small muted block" role="status">正在汇总站内成交 · 已读取 {{ data?.trades || 0 }} 笔</text>
    <text v-else-if="!levels" class="small muted block profile-status">所选时段没有本站成交</text>
    <template v-if="levels && complete">
      <view class="profile-totals"><text class="strong">{{ fmt(levels.total) }} {{ unit }}</text>
        <text class="small muted">{{ data.trades }} 笔 · 每档 {{ fmt(data.width) }} USDT</text></view>
      <view v-if="levels.poc" class="small profile-bounds">
        <text class="block">控制价档 POC　{{ bandText(levels.poc) }} USDT</text>
        <text class="block">价值区　{{ levels.area.low }} 至 &lt;{{ levels.area.high }} · 实占 {{ levels.area.percent }}%</text>
      </view>
      <view class="legend tiny"><text><text class="swatch buy"></text>主动买</text><text><text class="swatch sell"></text>主动卖</text><text><text class="swatch unknown"></text>方向未记录</text></view>
      <view class="row-between tiny muted"><text>价档下界 · USDT</text><text>{{ metric==='base'?'成交量':'成交额' }} · {{ unit }}</text></view>
      <view class="bands" role="group" aria-label="各价位成交分布">
        <button v-for="r in descending" :key="r.price" class="profile-band" :disabled="!r.band"
          :class="{inside:r.inArea,chosen:chosen?.price===r.price}" :aria-pressed="chosen?.price===r.price"
          @click="selected=r.price">
          <text class="price">{{ fmt(r.price) }}<text v-if="r.poc" class="poc"> POC</text></text>
          <view class="bar"><view v-for="(pct,i) in r.widths" :key="i" :class="['bar-part',sideClasses[i]]" :style="{width:pct+'%'}"/></view>
          <text class="value">{{ fmt(r.sum) }}</text>
        </button>
      </view>
      <view v-if="chosen?.band" class="profile-detail">
        <text class="strong block">{{ bandText(chosen) }} USDT · {{ chosen.band.trades }} 笔</text>
        <text v-for="(s,i) in labels" :key="s" class="small block">{{ s }}　{{ fmt(chosen.band.base[i]) }} {{ base }} · {{ fmt(chosen.band.quote[i]) }} USDT</text>
        <text class="small block">最新成交　{{ chosen.band.last.price }} USDT · #{{ chosen.band.last.seq }}</text>
        <text class="tiny muted block">{{ stamp(chosen.band.last.atMs,chosen.band.last.precision) }} · {{ zoneName(zone) }}</text>
        <button v-if="canQuote" class="btn outline wide profile-quote" :disabled="!orderOrigin" @click="useLast">{{ orderOrigin?'按此笔成交取价':'此笔成交超出当前下单范围' }}</button>
      </view>
    </template>
  </view>
</template>
<script setup>
import {ref,shallowRef,computed,watch,onBeforeUnmount} from 'vue'
import {request} from '../../services/platform.js'
import {chartClockLabel,zoneName} from '../../utils/chart.js'
import {formatTradeAmount} from '../../utils/tradeActivity.js'
import {executionOrigin} from '../../utils/orderTicket.js'
import {mergeProfile,profileLevels,areaTargets,profileRows} from '../../utils/volumeProfile.js'
const props=defineProps({source:String,symbol:String,base:String,zone:String,frame:String,ranges:Array,canQuote:Boolean})
const emit=defineEmits(['quote','refresh'])
const period=ref(props.ranges[0].id),count=ref(24),target=ref(70),metric=ref('base'),selected=ref(null)
const data=shallowRef(null),error=ref(''),busy=ref(false)
const sideClasses=['buy','sell','unknown'],labels=['主动买','主动卖','方向未记录']
const range=computed(()=>props.ranges.find(r=>r.id===period.value) || props.ranges[0])
const unit=computed(()=>metric.value==='base'?props.base:'USDT')
const complete=computed(()=>!!data.value && !data.value.next && !busy.value && !error.value)
const levels=computed(()=>data.value?profileLevels(data.value,metric.value,target.value):null)
const descending=computed(()=>levels.value?.rows.slice().reverse() || [])
const chosen=computed(()=>levels.value?.rows.find(r=>r.price===selected.value && r.band) || levels.value?.poc || descending.value.find(r=>r.band))
const orderOrigin=computed(()=>executionOrigin(chosen.value?.band?.last,props.symbol,props.source,props.frame))
const fmt=n=>formatTradeAmount(typeof n==='string'?n:n.toFixed())
const stamp=(time,precision)=>chartClockLabel(time,props.zone,precision==='ms' || time%1000?'YYYY-MM-DD HH:mm:ss.SSS':'YYYY-MM-DD HH:mm:ss')
const bandText=r=>r.price+' 至 <'+r.end
function useLast(){if(complete.value && props.canQuote && orderOrigin.value)emit('quote',chosen.value.band.last)}
let generation=0
async function read(id) {
  const q={source:props.source,symbol:props.symbol,from:range.value.from,to:range.value.to,rows:count.value}
  busy.value=true;error.value=''
  try {
    do {
      const cursor=data.value?.next
      const query=Object.entries(cursor?{...q,cursor}:q).map(([k,v])=>k+'='+encodeURIComponent(v)).join('&')
      const page=await request('/klines/volume-profile?'+query)
      if(id!==generation)return
      data.value=mergeProfile(data.value,page,q)
    } while(data.value.next)
  } catch(e) { if(id===generation)error.value=e.message || '暂时无法读取成交分布' }
  finally {if(id===generation)busy.value=false}
}
function start(){data.value=null;selected.value=null;read(++generation)}
function resume(){if(!busy.value)read(++generation)}
watch([range,count,()=>props.symbol,()=>props.source],start,{immediate:true})
onBeforeUnmount(()=>{generation++})
</script>
<style scoped>
.volume-profile{color:#1e2329}.options,.legend,.profile-totals{display:flex;align-items:center;gap:5px;flex-wrap:wrap}
.profile-periods,.controls,.profile-totals,.legend,.profile-detail{margin:9px 0}.controls .chip{min-width:36px}
.profile-totals{justify-content:space-between;border-top:1px solid #e5e8eb;padding-top:12px}
.profile-bounds{line-height:1.7}.legend{gap:12px;color:#59636f}.legend .swatch{display:inline-block;width:8px;height:8px;margin-right:3px}
.buy{background:#16997c}.sell{background:#e65e6e}.unknown{background:#9ba5b1}
.bands{max-height:270px;overflow:auto;border-block:1px solid #e5e8eb}.profile-band{width:100%;display:grid;grid-template-columns:minmax(82px,1fr) minmax(75px,1.2fr) minmax(66px,1fr);gap:5px;align-items:center;min-height:27px;padding:3px 5px;margin:0;border:0;border-radius:0;background:#fff;font-size:11px;line-height:1.3;color:#3d4651;font-variant-numeric:tabular-nums}
.profile-band::after{border:0}.profile-band.inside{background:#f4f6f8}.profile-band.chosen{box-shadow:inset 3px 0 #ba8b17;background:#fff5d7}.profile-band[disabled]{color:#78818b;opacity:1}.price{text-align:left}.value{text-align:right;overflow-wrap:anywhere}.poc{font-size:9px;font-weight:700;color:#826609}
.bar{display:flex;height:9px;align-items:stretch}.bar-part{height:100%}.profile-detail{line-height:1.65}.profile-quote{margin-top:8px}.profile-status{margin:12px 0}
</style>
