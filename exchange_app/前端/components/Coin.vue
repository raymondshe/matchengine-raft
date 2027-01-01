<template>
  <view
    class="coin"
    :style="{
      width: size + 'px',
      height: size + 'px',
      background: info.color,
      fontSize: Math.round(size * 0.5) + 'px'
    }"
  >
    <text v-if="code==='XLAN'" class="xlan-symbol">✦</text>
    <!-- #ifdef H5 -->
    <view v-else class="coin-pic" :style="{backgroundImage:'url(&quot;/static/coins/'+encodeURIComponent(code.toLowerCase())+'.png&quot;)'}" />
    <!-- #endif -->
    <!-- #ifndef H5 -->
    <image v-else :src="'/static/coins/' + code.toLowerCase() + '.png'" mode="aspectFit" />
    <!-- #endif -->
  </view>
</template>
<script setup>
import { computed } from 'vue'
import { coins } from '../data/coins.js'
const props = defineProps({
  code: { type: String, default: 'BTC' },
  size: { type: Number, default: 32 }
})
const info = computed(() => coins[props.code] || { color: props.code==='XLAN'?'#173e69':'#64748b' })
</script>
<style scoped>
.coin {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border-radius: 50%;
  color: white;
  font-weight: 750;
  overflow: hidden;
  flex: none;
}
.xlan-symbol { color:#ffdb75; font-size:1.4em; line-height:1 }
.coin-pic {background-position:center;background-size:contain;background-repeat:no-repeat}
.coin-pic, .coin image {
  display: block;
  width: 100%;
  height: 100%;
}
</style>
