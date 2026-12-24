<template>
  <view class="zone-picker">
    <input v-model="query" class="zone-search" aria-label="搜索时区" placeholder="城市、国家、时区名或 UTC 偏移" maxlength="90" />
    <view class="zone-filters">
      <button v-for="tab in ['常用','全部']" :key="tab" :class="{chosen: !needle && tab===group}"
        :aria-pressed="!needle && tab===group" @click="changeGroup(tab)">{{ tab }}</button>
      <button v-if="quickZone && quickZone!==modelValue" class="zone-quick" @click="$emit('choose',quickZone)">切换至 {{ zoneName(quickZone) }}</button>
      <text>{{ chartDate(at, 'UTC', 'YYYY-MM-DD HH:mm') }} UTC</text>
    </view>
    <button v-for="z in rows" :key="z" class="zone-option" :aria-pressed="z===modelValue" @click="$emit('choose',z)">
      <view class="zone-city"><text>{{ zoneName(z) }}</text><text class="zone-id">{{ z }}</text></view>
      <text class="zone-offset">{{ zoneOffsetLabel(at,z) }}</text>
      <view class="zone-check"><Icon v-if="z===modelValue" name="check" :size="16" /></view>
    </button>
    <text v-if="!rows.length" class="zone-empty" role="status">没有找到匹配的时区</text>
    <view v-if="pages>1" class="zone-pages">
      <button :disabled="page===1" @click="page--">上一页</button>
      <text>{{ page }} / {{ pages }}</text>
      <button :disabled="page===pages" @click="page++">下一页</button>
    </view>
  </view>
</template>
<script setup>
import {computed,ref,watch} from 'vue'
import Icon from '../Icon.vue'
import {chartDate,chartZones,commonChartZones,searchChartZones,zoneName,zoneOffsetLabel} from '../../utils/chartTime.js'
const props=defineProps({modelValue:String,quickZone:String,at:{type:Number,required:true}})
defineEmits(['choose'])
const group=ref(commonChartZones.includes(props.modelValue)?'常用':'全部'), query=ref(''), page=ref(1)
const needle=computed(()=>query.value.trim())
const matches=computed(()=>{
  if(needle.value) return searchChartZones(needle.value,props.at)
  const list=group.value==='常用'?commonChartZones:chartZones
  return list.includes(props.modelValue)?[props.modelValue,...list.filter(z=>z!==props.modelValue)]:list
})
const pages=computed(()=>Math.ceil(matches.value.length/6))
const rows=computed(()=>matches.value.slice((page.value-1)*6,page.value*6))
watch([needle,group],()=>{page.value=1},{flush:'sync'})
function changeGroup(tab){query.value='';group.value=tab;page.value=1}
</script>
<style scoped>
.zone-picker{min-width:0;color:#25313c}
.zone-search{display:block;box-sizing:border-box;width:100%;height:38px;padding:0 10px;font-size:13px;border:1px solid #dfe4e7;border-radius:6px}
.zone-filters,.zone-pages,.zone-option{display:flex;align-items:center}
.zone-filters{gap:5px;margin:9px 0 4px;flex-wrap:wrap}
.zone-filters text,.zone-pages text{color:#687681;font-size:11px;font-variant-numeric:tabular-nums}
.zone-filters text{margin-left:auto}
.zone-picker button{background:white;margin:0;color:inherit}
.zone-picker button::after{border:0}
.zone-filters button,.zone-pages button{border:1px solid #dfe4e7;border-radius:5px;padding:3px 9px;font-size:12px;line-height:1.6}
.zone-filters .chosen{border-color:#b8973d;color:#795a13}
.zone-option{box-sizing:border-box;gap:7px;border:0;border-radius:0;border-bottom:1px solid #edf0f2;width:100%;min-height:43px;padding:5px 2px;text-align:left;font-size:13px;line-height:1.3}
.zone-city{flex:1;min-width:0;overflow-wrap:anywhere}
.zone-id{display:block;font-size:10px;color:#727d88}
.zone-offset{white-space:nowrap;font-size:12px;font-variant-numeric:tabular-nums}
.zone-check{width:16px;color:#8a6919}
.zone-pages{justify-content:space-between;padding-top:9px}
.zone-pages button[disabled]{color:#8b939a;opacity:.65}
.zone-empty{display:block;padding:18px 0;text-align:center;color:#687681;font-size:13px}
</style>
