<template>
  <view v-if="options.length>1" class="clock-occurrence">
    <text>{{ label }}{{ differentDays ? '日期' : '重复出现' }}</text>
    <button v-for="item in options" :key="item.at" :class="{active: modelValue===item.fold}"
      :aria-pressed="modelValue===item.fold" @click="$emit('update:modelValue',item.fold)">
      {{ differentDays ? (item.day===startDay?'当日':'次日')+' '+clock : item.fold==='later'?'第二次':'第一次' }} {{ zoneOffsetLabel(item.at,zone) }}
    </button>
  </view>
  <text v-else-if="!options.length && validWallClock(day,clock)" class="clock-gap" role="status">
    {{ label }}在{{ zoneName(zone) }}的这一天被跳过，请选择其他时刻。
  </text>
</template>
<script setup>
import {computed} from 'vue'
import {clockInstants,validWallClock,zoneName,zoneOffsetLabel} from '../../utils/chartTime.js'
const p=defineProps({modelValue:String,day:String,clock:String,zone:String,label:String,choices:Array,startDay:String})
defineEmits(['update:modelValue'])
const options=computed(()=>p.choices ?? clockInstants(p.day,p.zone,p.clock).map((at,i)=>({at,day:p.day,fold:i?'later':'earlier'})))
const differentDays=computed(()=>options.value.some(item=>item.day!==options.value[0].day))
</script>
<style scoped>
.clock-occurrence{display:flex;flex-wrap:wrap;align-items:center;gap:5px;padding:5px 0;color:#52616d;font-size:12px}
.clock-occurrence button{margin:0;padding:3px 7px;border:1px solid #dfe4e7;border-radius:5px;background:#fff;font-size:12px;line-height:1.6;color:#46535f}
.clock-occurrence button::after{border:0}
.clock-occurrence .active{border-color:#b8973d;color:#795a13}
.clock-gap{display:block;margin:5px 0;color:#a13c3f;font-size:12px}
</style>
