<template>
  <!-- #ifdef H5 -->
  <!-- Backgrounds survive a fast route change without an async image callback on a detached component. -->
  <view class="glyph" aria-hidden="true" :style="{ width: size + 'px', height:size + 'px', backgroundImage:'url(&quot;'+src+'&quot;)' }" />
  <!-- #endif -->
  <!-- #ifndef H5 -->
  <image
    class="glyph"
    :style="{ width: size + 'px', height: size + 'px' }"
    :src="src"
    mode="aspectFit"
    aria-hidden="true"
  />
  <!-- #endif -->
</template>
<script setup>
import { computed } from 'vue'
import { svgUrl } from '../utils/format.js'
const props = defineProps({
  name: String,
  size: { type: Number, default: 20 },
  color: { type: String, default: '#59616d' },
  filled: Boolean
})
const paths = {
  payQr: '<path d="M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h3v3h-3v4m6-7h1v3m-4 4h4v-1"/><path d="M6 6h1v1H6zm11 0h1v1h-1zM6 17h1v1H6z"/>',
  expand: '<path d="M8 3H3v5m13-5h5v5M3 16v5h5m8 0h5v-5"/>',
  collapse: '<path d="M3 8h5V3m8 0v5h5M3 16h5v5m8 0v-5h5"/>',
  calendar: '<rect x="3" y="5" width="18" height="16" rx="3"/><path d="M7 3v5m10-5v5M3 11h18"/>',
  sliders: '<path d="M3 7h6m5 0h7M3 17h10m5 0h3"/><circle cx="11.5" cy="7" r="2.5"/><circle cx="15.5" cy="17" r="2.5"/>',
  pencil: '<path d="m4 15 11-11 4 4L8 19l-5 2zM13 6l4 4"/>',
  home: '<path d="m3 10 9-7 9 7v10H15v-6H9v6H3z"/>',
  market: '<path d="M3 20h18M5 16v-5m5 5V6m5 10V9m5 7V3"/>',
  trade: '<path d="M3 7h16m-4-4 4 4-4 4M21 17H5m4-4-4 4 4 4"/>',
  futures: '<path d="M5 5h11l3 3v12H5zM9 14l3-4 2 3 3-4"/>',
  wallet: '<path d="M20 8V5H5a2 2 0 0 0 0 4h16v11H5a2 2 0 0 1-2-2V7m18 6h-5v4h5"/>',
  search: '<circle cx="10.5" cy="10.5" r="6.5"/><path d="m16 16 5 5"/>',
  heart:
    '<path d="M20.5 5.5a5 5 0 0 0-7.1 0L12 7l-1.5-1.5a5 5 0 0 0-7 7L12 21l8.5-8.5a5 5 0 0 0 0-7z"/>',
  chat: '<path d="M3 4h18v13H10l-6 4v-4H3zM7 9h10m-10 4h6"/>',
  bell: '<path d="M4 17h16l-2-3V9a6 6 0 0 0-12 0v5zm6 3a2.3 2.3 0 0 0 4 0"/>',
  people:
    '<circle cx="9" cy="8" r="3"/><path d="M2 20v-1a7 6 0 0 1 14 0v1m-1-15a3 3 0 0 1 0 6m3 2c3 1 4 3 4 6"/>',
  user: '<circle cx="12" cy="8" r="3.5"/><path d="M4 21v-1a8 7 0 0 1 16 0v1"/>',
  down: '<path d="m6 9 6 6 6-6"/>',
  right: '<path d="m9 5 7 7-7 7"/>',
  left: '<path d="m15 5-7 7 7 7"/>',
  arrow: '<path d="M3 12h17m-6-6 6 6-6 6"/>',
  northeast: '<path d="M5 19 19 5M7 5h12v12"/>',
  back: '<path d="M20 12H4m6-6-6 6 6 6"/>',
  photo: '<rect x="3" y="4" width="18" height="16" rx="3"/><circle cx="9" cy="9" r="1.7"/><path d="m4 17 4-4 3 3 5-6 5 6"/>',
  plus: '<path d="M12 4v16M4 12h16"/>',
  eye: '<path d="M2 12s3.5-6 10-6 10 6 10 6-3.5 6-10 6S2 12 2 12z"/><circle cx="12" cy="12" r="2.5"/>',
  eyeoff:
    '<path d="m3 3 18 18M5 7c-2 2-3 5-3 5s3.5 6 10 6c2 0 3.5-.5 5-1.3M9 6.4c1-.4 2-.4 3-.4 6.5 0 10 6 10 6a15 15 0 0 1-2.5 3.2"/>',
  star: '<path d="m12 2.8 2.8 5.9 6.5.9-4.7 4.6 1.1 6.5-5.7-3-5.7 3 1.1-6.5-4.7-4.6 6.5-.9z"/>',
  deposit: '<path d="M4 13v6h16v-6M12 3v11m-4-4 4 4 4-4"/>',
  withdraw: '<path d="M4 13v6h16v-6M12 14V3M8 7l4-4 4 4"/>',
  swap: '<path d="M3 7h16m-4-4 4 4-4 4M21 17H5m4-4-4 4 4 4"/>',
  convert: '<path d="M3 10a9 9 0 0 1 15-5l2 2m0-5v5h-5M21 14a9 9 0 0 1-15 5l-2-2m0 5v-5h5"/>',
  earn: '<path d="M12 21v-9m0 6c-6 0-9-3-9-8 6 0 9 3 9 8zm0-5c0-6 3-10 9-10 0 6-3 10-9 10z"/>',
  orders: '<path d="M5 3h14v18l-3-2-4 2-4-2-3 2zM8.5 8h7m-7 4h7"/>',
  grid: '<rect x="3" y="3" width="7" height="7" rx="1"/><rect x="14" y="3" width="7" height="7" rx="1"/><rect x="3" y="14" width="7" height="7" rx="1"/><rect x="14" y="14" width="7" height="7" rx="1"/>',
  book: '<path d="M2 5c4-1 7-1 10 2 3-3 6-3 10-2v14c-4-1-7-1-10 2-3-3-6-3-10-2zM12 7v14"/>',
  clock: '<circle cx="12" cy="12" r="9"/><path d="M12 6v6l4 2"/>',
  close: '<path d="m5 5 14 14M19 5 5 19"/>',
  check: '<path d="m3 12 6 6L21 6"/>',
  filter: '<path d="M3 5h18l-7 8v5l-4 2v-7z"/>',
  chart: '<path d="M3 3v18h18M7 15l4-6 4 3 5-7"/>',
  trend: '<path d="m3 16 6-6 4 4 8-9m-6 0h6v6"/>',
  pulse: '<path d="M2 13h5l3-8 4 14 3-8 2 2h3"/>',
  candle:
    '<path d="M7 2v4m0 10v5m10-18v8m0 7v4"/><rect x="4.5" y="6" width="5" height="10" rx=".6"/><rect x="14.5" y="11" width="5" height="7" rx=".6"/>',
  shield: '<path d="m12 2 8 3v6c0 5-3.5 8.5-8 11-4.5-2.5-8-6-8-11V5zM8 11l3 3 5-6"/>',
  layers: '<path d="m12 3 10 5-10 5L2 8zm-9 10 9 5 9-5M3 17l9 5 9-5"/>',
  sort: '<path d="m8 9 4-4 4 4m-8 6 4 4 4-4"/>',
  dots: '<circle cx="5" cy="12" r="1"/><circle cx="12" cy="12" r="1"/><circle cx="19" cy="12" r="1"/>',
  info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v6m0-10v.3"/>',
  sun: '<circle cx="12" cy="12" r="4"/><path d="M12 1v3m0 16v3M1 12h3m16 0h3M4 4l2 2m12 12 2 2M20 4l-2 2M6 18l-2 2"/>',
  bolt: '<path d="m14 2-10 12h7l-1 8 10-13h-7z"/>',
  tab: '<path d="M3 6h18M3 12h12M3 18h16"/>'
}
const src = computed(() =>
  svgUrl(
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="' +
      (props.filled ? props.color : 'none') +
      '" stroke="' +
      props.color +
      '" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round">' +
      (paths[props.name] || paths.grid) +
      '</svg>'
  )
)
</script>
<style scoped>
.glyph {
  display: inline-block;
  vertical-align: middle;
  flex: none;
  pointer-events: none;
  background-size: contain;
  background-repeat: no-repeat;
  background-position: center;
}
</style>
